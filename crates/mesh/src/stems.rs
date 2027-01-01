//! Mesh vocal-separation offload worker (`nikgob-mesh`): takes
//! [`StemOffloadJob`]s from `nikgob-runtime` (on Android / devices without
//! local ONNX), asks a paired online PC/Server peer to separate the track over
//! the encrypted QUIC Mesh tunnel (`/v1/stems/...`), polls live progress,
//! downloads `inst.opus` + `vocals.opus` with BLAKE3 integrity verification,
//! and reports [`StemOffloadReport`] back to the runtime.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use axum::body::Body;
use futures_util::StreamExt as _;
use nikgob_api::HASH_HEADER;
use nikgob_runtime::{RuntimeHandle, StemOffloadAction};
use nikgob_view::{
    Command, StemFallbackReason, StemModelPref, StemModelUsed, StemOffloadJob, StemOffloadReport,
};
use serde::Deserialize;
use tokio::io::AsyncWriteExt as _;
use tokio::sync::mpsc;

use crate::MeshClient;

const JOBS: usize = 32;
const REQ_WAIT: Duration = Duration::from_secs(25);
const UPLOAD_WAIT: Duration = Duration::from_secs(60);
const CANCEL_WAIT: Duration = Duration::from_secs(3);
const DL_HEAD_WAIT: Duration = Duration::from_secs(20);
const DL_STALL: Duration = Duration::from_secs(20);
const POLL_EVERY: Duration = Duration::from_millis(500);
/// Abort only when peer progress stalls for this long (CPU peers can legitimately
/// take 4–7 minutes on a track and may briefly queue behind local karaoke or
/// download an ONNX model on first use).
const STALL_TIMEOUT: Duration = Duration::from_secs(180);
/// Absolute safety cap even if progress creeps very slowly.
const MAX_PREPARE_DEADLINE: Duration = Duration::from_secs(12 * 60);
const MAX_PREPARE_RETRIES: u32 = 2;
const MAX_STATUS_TRANSIENT: u32 = 4;
const MAX_UPLOAD_BYTES: u64 = 64 * 1024 * 1024;
const MAX_STEM_BYTES: u64 = 64 * 1024 * 1024;
const JSON_MAX: usize = 256 * 1024;

static PART_SEQ: AtomicU64 = AtomicU64::new(0);

fn part_path_for(dst: &Path, gen_id: u64, background: bool, seq: u64) -> PathBuf {
    let lane = if background { "bg" } else { "fg" };
    PathBuf::from(format!("{}.{gen_id}.{lane}.{seq}.part", dst.display()))
}

/// RAII guard for a staged `.part`/backup file that removes it synchronously on
/// `Drop` unless disarmed via [`Self::disarm`], so `JoinHandle::abort()` mid-`.await`
/// never leaks orphan `.part` files.
struct PartGuard {
    path: Option<PathBuf>,
}

impl PartGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn path(&self) -> &Path {
        self.path.as_deref().expect("PartGuard already disarmed")
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for PartGuard {
    fn drop(&mut self) {
        if let Some(p) = self.path.take() {
            let _ = std::fs::remove_file(p);
        }
    }
}

async fn rename_replacing(src: &Path, dst: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    if dst.exists() {
        let _ = tokio::fs::remove_file(dst).await;
    }
    tokio::fs::rename(src, dst).await
}

/// Atomically installs staged `(p_inst, p_voc)` over `(inst_dst, vocals_dst)`:
/// backs up any prior `inst.opus` before replacing it and restores it (or removes
/// `meta.json` if rollback fails) if renaming `vocals.opus` fails, preventing
/// mismatched `inst.opus`/`vocals.opus` pairs.
async fn commit_stem_pair(
    mut p_inst: PartGuard,
    inst_dst: &Path,
    mut p_voc: PartGuard,
    vocals_dst: &Path,
    dest_dir: &Path,
    gen_id: u64,
    background: bool,
) -> Result<(), String> {
    let mut inst_backup: Option<PartGuard> = None;
    if inst_dst.is_file() {
        let bak_seq = PART_SEQ.fetch_add(1, Ordering::Relaxed);
        let bak_path = part_path_for(inst_dst, gen_id, background, bak_seq);
        tokio::fs::rename(inst_dst, &bak_path)
            .await
            .map_err(|e| e.to_string())?;
        inst_backup = Some(PartGuard::new(bak_path));
    }

    if let Err(e) = rename_replacing(p_inst.path(), inst_dst).await {
        if let Some(mut bak) = inst_backup
            && rename_replacing(bak.path(), inst_dst).await.is_ok()
        {
            bak.disarm();
        }
        return Err(e.to_string());
    }
    p_inst.disarm();

    if let Err(e) = rename_replacing(p_voc.path(), vocals_dst).await {
        let mut restored = false;
        if let Some(mut bak) = inst_backup
            && rename_replacing(bak.path(), inst_dst).await.is_ok()
        {
            bak.disarm();
            restored = true;
        }
        if !restored {
            let _ = tokio::fs::remove_file(inst_dst).await;
            let _ = tokio::fs::remove_file(dest_dir.join("meta.json")).await;
        }
        return Err(e.to_string());
    }
    p_voc.disarm();
    // `inst_backup` drops here and removes the superseded backup file cleanly.
    Ok(())
}

#[derive(Debug)]
enum CallErr {
    /// Transient timeout / gateway error (502/503/504) worth retrying with backoff.
    Transient(String),
    /// Non-retryable client or protocol error.
    Fatal(String),
}

impl CallErr {
    fn into_user_code(self) -> String {
        match self {
            Self::Transient(_) => "peer_timeout".to_owned(),
            Self::Fatal(msg) => msg,
        }
    }
}

fn transient_backoff(attempt: u32) -> Duration {
    match attempt {
        0 | 1 => Duration::from_millis(1200),
        2 => Duration::from_secs(2),
        3 => Duration::from_secs(4),
        _ => Duration::from_secs(6),
    }
}

#[derive(Clone)]
struct Ctx {
    client: MeshClient,
    runtime: RuntimeHandle,
    fg_gen: Arc<AtomicU64>,
    bg_gen: Arc<AtomicU64>,
}

#[derive(Debug, Deserialize)]
struct StemStatusResp {
    status: String,
    #[serde(default)]
    progress: f32,
    #[serde(default)]
    model: Option<StemModelUsed>,
    #[serde(default)]
    fallback: Option<StemFallbackReason>,
    #[serde(default)]
    message: Option<String>,
}

pub(crate) fn start(
    rt: &tokio::runtime::Handle,
    client: MeshClient,
    runtime: RuntimeHandle,
) {
    let (tx, rx) = mpsc::channel::<StemOffloadAction>(JOBS);
    let fg_gen = Arc::new(AtomicU64::new(0));
    let bg_gen = Arc::new(AtomicU64::new(0));
    let fg_for_link = Arc::clone(&fg_gen);
    let bg_for_link = Arc::clone(&bg_gen);
    runtime.link_stems(move |action| {
        match &action {
            StemOffloadAction::Run(job) => {
                if job.background {
                    bg_for_link.store(job.gen_id, Ordering::Release);
                } else {
                    fg_for_link.store(job.gen_id, Ordering::Release);
                }
            }
            StemOffloadAction::Cancel { background } => {
                if *background {
                    bg_for_link.fetch_add(1, Ordering::AcqRel);
                } else {
                    fg_for_link.fetch_add(1, Ordering::AcqRel);
                }
            }
        }
        tx.try_send(action).is_ok()
    });
    let ctx = Ctx {
        client,
        runtime,
        fg_gen,
        bg_gen,
    };
    rt.spawn(dispatch(ctx, rx));
}

fn pref_query(pref: StemModelPref) -> &'static str {
    match pref {
        StemModelPref::Auto => "auto",
        StemModelPref::RoFormerOnly => "ro_former_only",
        StemModelPref::KimOnly => "kim_only",
    }
}

impl Ctx {
    fn cancelled(&self, job: &StemOffloadJob) -> bool {
        if job.background {
            self.bg_gen.load(Ordering::Acquire) != job.gen_id
        } else {
            self.fg_gen.load(Ordering::Acquire) != job.gen_id
        }
    }

    fn report(&self, r: StemOffloadReport) {
        self.runtime.send(Command::StemOffloadReport(Box::new(r)));
    }

    async fn cancel_peer(&self, peer: &str, track: nikgob_core::model::TrackId) {
        let uri = format!("/v1/stems/{track}");
        let Ok(req) = http::Request::builder()
            .method(http::Method::DELETE)
            .uri(uri)
            .body(Body::empty())
        else {
            return;
        };
        let _ = tokio::time::timeout(CANCEL_WAIT, self.client.request(peer, req)).await;
    }

    async fn call_json(
        &self,
        peer: &str,
        method: http::Method,
        path: &str,
        body: Body,
        content_type: Option<&str>,
        wait: Duration,
    ) -> Result<StemStatusResp, CallErr> {
        let mut b = http::Request::builder().method(method).uri(path);
        if let Some(ct) = content_type {
            b = b.header(http::header::CONTENT_TYPE, ct);
        }
        let req = b.body(body).map_err(|e| CallErr::Fatal(e.to_string()))?;
        let resp = tokio::time::timeout(wait, self.client.request(peer, req))
            .await
            .map_err(|_| CallErr::Transient("Request timed out".to_owned()))?
            .map_err(|e| CallErr::Transient(e.to_string()))?;
        let status = resp.status();
        let bytes = tokio::time::timeout(
            wait,
            axum::body::to_bytes(resp.into_body(), JSON_MAX),
        )
        .await
        .map_err(|_| CallErr::Transient("Response timed out".to_owned()))?
        .map_err(|e| CallErr::Transient(e.to_string()))?;
        if !status.is_success() {
            let code = status.as_u16();
            if matches!(code, 408 | 429 | 502 | 503 | 504) {
                return Err(CallErr::Transient(format!("Peer returned HTTP {code}")));
            }
            return Err(CallErr::Fatal(format!("Peer returned HTTP {code}")));
        }
        serde_json::from_slice(&bytes)
            .map_err(|e| CallErr::Fatal(format!("Invalid stem status JSON: {e}")))
    }

    async fn download_stem_part(
        &self,
        job: &StemOffloadJob,
        uri: &str,
        dst: &Path,
    ) -> Result<(PartGuard, u64), String> {
        let req = http::Request::builder()
            .method(http::Method::GET)
            .uri(uri)
            .body(Body::empty())
            .map_err(|e| e.to_string())?;
        let resp = tokio::time::timeout(DL_HEAD_WAIT, self.client.request(&job.peer_id, req))
            .await
            .map_err(|_| "Stem download timed out".to_owned())?
            .map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            return Err(format!("Stem download HTTP {}", resp.status().as_u16()));
        }
        let expected_hash = resp
            .headers()
            .get(HASH_HEADER)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);

        let parent = dst.parent().ok_or_else(|| "Invalid stem path".to_owned())?;
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| e.to_string())?;
        let seq = PART_SEQ.fetch_add(1, Ordering::Relaxed);
        // Declare `part` BEFORE `file` so on abort/early return Rust drops
        // `file` first (closing the OS handle on Windows) before `PartGuard`
        // unlinks the `.part` file.
        let part = PartGuard::new(part_path_for(dst, job.gen_id, job.background, seq));
        let mut file = tokio::fs::File::create(part.path())
            .await
            .map_err(|e| e.to_string())?;
        let mut hasher = blake3::Hasher::new();
        let mut stream = resp.into_body().into_data_stream();
        let mut total = 0u64;

        loop {
            if self.cancelled(job) {
                return Err("cancelled".to_owned());
            }
            let next = tokio::time::timeout(DL_STALL, stream.next()).await;
            match next {
                Ok(Some(Ok(chunk))) => {
                    total = total.saturating_add(chunk.len() as u64);
                    if total > MAX_STEM_BYTES {
                        return Err("Stem file exceeds size limit".to_owned());
                    }
                    hasher.update(&chunk);
                    file.write_all(&chunk).await.map_err(|e| e.to_string())?;
                }
                Ok(Some(Err(e))) => {
                    return Err(format!("Stem stream error: {e}"));
                }
                Ok(None) => break,
                Err(_) => {
                    return Err("Stem download stalled".to_owned());
                }
            }
        }
        file.flush().await.map_err(|e| e.to_string())?;
        drop(file);

        if total == 0 {
            return Err("Empty stem download".to_owned());
        }
        if let Some(exp) = expected_hash {
            let got = hasher.finalize().to_hex().to_string();
            if !got.eq_ignore_ascii_case(&exp) {
                return Err("Stem integrity check failed".to_owned());
            }
        }
        if self.cancelled(job) {
            return Err("cancelled".to_owned());
        }
        Ok((part, total))
    }
}

async fn dispatch(ctx: Ctx, mut actions: mpsc::Receiver<StemOffloadAction>) {
    let mut active_fg: Option<(tokio::task::JoinHandle<()>, String, nikgob_core::model::TrackId)> =
        None;
    let mut active_bg: Option<(tokio::task::JoinHandle<()>, String, nikgob_core::model::TrackId)> =
        None;
    let mut pending_cancels: HashMap<(String, nikgob_core::model::TrackId), tokio::task::JoinHandle<()>> =
        HashMap::new();
    let spawn_cancel = |pending: &mut HashMap<(String, nikgob_core::model::TrackId), tokio::task::JoinHandle<()>>,
                        ctx: &Ctx,
                        peer: String,
                        track: nikgob_core::model::TrackId| {
        let cancel_ctx = ctx.clone();
        let peer_for_req = peer.clone();
        let h = tokio::spawn(async move {
            cancel_ctx.cancel_peer(&peer_for_req, track).await;
        });
        pending.insert((peer, track), h);
    };

    let slot_holds = |slot: &Option<(tokio::task::JoinHandle<()>, String, nikgob_core::model::TrackId)>,
                      peer: &str,
                      track: nikgob_core::model::TrackId| {
        slot.as_ref()
            .is_some_and(|(h, p, t)| !h.is_finished() && *t == track && p == peer)
    };

    while let Some(action) = actions.recv().await {
        pending_cancels.retain(|_, h| !h.is_finished());
        match action {
            StemOffloadAction::Cancel { background } => {
                let (slot, other) = if background {
                    (active_bg.take(), &active_fg)
                } else {
                    (active_fg.take(), &active_bg)
                };
                if let Some((h, old_peer, old_track)) = slot {
                    let was_running = !h.is_finished();
                    h.abort();
                    if was_running && !slot_holds(other, &old_peer, old_track) {
                        spawn_cancel(&mut pending_cancels, &ctx, old_peer, old_track);
                    }
                }
            }
            StemOffloadAction::Run(job) => {
                let job = *job;
                if ctx.cancelled(&job) {
                    continue;
                }
                let c = ctx.clone();
                let peer = job.peer_id.clone();
                let track = job.track;
                if job.background {
                    if let Some((h, old_peer, old_track)) = active_bg.take() {
                        let was_running = !h.is_finished();
                        h.abort();
                        if was_running
                            && (old_track != track || old_peer != peer)
                            && !slot_holds(&active_fg, &old_peer, old_track)
                        {
                            spawn_cancel(&mut pending_cancels, &ctx, old_peer, old_track);
                        }
                    }
                    let wait_cancel = pending_cancels.remove(&(peer.clone(), track));
                    let h = tokio::spawn(async move {
                        run_job(c, job, wait_cancel).await;
                    });
                    active_bg = Some((h, peer, track));
                } else {
                    if let Some((h, old_peer, old_track)) = active_fg.take() {
                        let was_running = !h.is_finished();
                        h.abort();
                        if was_running
                            && (old_track != track || old_peer != peer)
                            && !slot_holds(&active_bg, &old_peer, old_track)
                        {
                            spawn_cancel(&mut pending_cancels, &ctx, old_peer, old_track);
                        }
                    }
                    // If a background prefetch/prepare is already downloading
                    // the exact same track, abort it so both tasks cannot race
                    // on the same destination directory; keep the peer job alive
                    // when `fg` targets the same peer.
                    if active_bg.as_ref().is_some_and(|(_, _, t)| *t == track)
                        && let Some((h, old_peer, old_track)) = active_bg.take()
                    {
                        let was_running = !h.is_finished();
                        h.abort();
                        if was_running && old_peer != peer {
                            spawn_cancel(&mut pending_cancels, &ctx, old_peer, old_track);
                        }
                    }
                    let wait_cancel = pending_cancels.remove(&(peer.clone(), track));
                    let h = tokio::spawn(async move {
                        run_job(c, job, wait_cancel).await;
                    });
                    active_fg = Some((h, peer, track));
                }
            }
        }
    }
    if let Some((h, _, _)) = active_fg {
        h.abort();
    }
    if let Some((h, _, _)) = active_bg {
        h.abort();
    }
}

async fn run_job(
    ctx: Ctx,
    job: StemOffloadJob,
    wait_cancel: Option<tokio::task::JoinHandle<()>>,
) {
    // Wait for any in-flight `DELETE /v1/stems/{track}` on the exact same
    // `(peer, track)` so it cannot overtake our new `POST /prepare` over QUIC.
    if let Some(prev_cancel) = wait_cancel {
        let _ = prev_cancel.await;
        if ctx.cancelled(&job) {
            return;
        }
    }
    let pref = pref_query(job.pref);
    let prepare_uri = format!("/v1/stems/{}/prepare?pref={pref}", job.track);
    let status_uri = format!("/v1/stems/{}/status?pref={pref}", job.track);
    let inst_uri = format!("/v1/stems/{}/inst.opus?pref={pref}", job.track);
    let vocals_uri = format!("/v1/stems/{}/vocals.opus?pref={pref}", job.track);

    let init_body = serde_json::json!({ "pref": job.pref }).to_string();
    let mut state = {
        let mut attempt = 0u32;
        loop {
            match ctx
                .call_json(
                    &job.peer_id,
                    http::Method::POST,
                    &prepare_uri,
                    Body::from(init_body.clone()),
                    Some("application/json"),
                    REQ_WAIT,
                )
                .await
            {
                Ok(s) => break s,
                Err(CallErr::Transient(_)) if attempt < MAX_PREPARE_RETRIES => {
                    if ctx.cancelled(&job) {
                        ctx.cancel_peer(&job.peer_id, job.track).await;
                        return;
                    }
                    attempt += 1;
                    tokio::time::sleep(transient_backoff(attempt)).await;
                }
                Err(err) => {
                    if !ctx.cancelled(&job) {
                        ctx.report(StemOffloadReport::Failed {
                            gen_id: job.gen_id,
                            entry_id: job.entry_id,
                            track: job.track,
                            message: err.into_user_code(),
                            background: job.background,
                        });
                    }
                    return;
                }
            }
        }
    };

    // If the peer doesn't have the audio file locally (e.g. a phone-cached
    // stream), upload this phone's cached copy once so PC GPU can separate it.
    if state.status == "need_audio" {
        if let Some(path) = job.audio_path.as_ref()
            && let Ok(meta) = tokio::fs::metadata(path).await
            && meta.is_file()
            && meta.len() > 0
            && meta.len() <= MAX_UPLOAD_BYTES
            && let Ok(bytes) = tokio::fs::read(path).await
        {
            match ctx
                .call_json(
                    &job.peer_id,
                    http::Method::POST,
                    &prepare_uri,
                    Body::from(bytes),
                    Some("application/octet-stream"),
                    UPLOAD_WAIT,
                )
                .await
            {
                Ok(s) => state = s,
                Err(err) => {
                    if !ctx.cancelled(&job) {
                        ctx.report(StemOffloadReport::Failed {
                            gen_id: job.gen_id,
                            entry_id: job.entry_id,
                            track: job.track,
                            message: err.into_user_code(),
                            background: job.background,
                        });
                    }
                    return;
                }
            }
        } else {
            if !ctx.cancelled(&job) {
                ctx.report(StemOffloadReport::Unavailable {
                    gen_id: job.gen_id,
                    entry_id: job.entry_id,
                    track: job.track,
                    background: job.background,
                });
            }
            return;
        }
    }

    let started = Instant::now();
    let mut last_progress = state.progress;
    let mut last_progress_at = Instant::now();
    let mut transient_streak = 0u32;
    while state.status == "preparing" {
        if ctx.cancelled(&job) {
            ctx.cancel_peer(&job.peer_id, job.track).await;
            return;
        }
        if !job.background {
            ctx.report(StemOffloadReport::Progress {
                gen_id: job.gen_id,
                entry_id: job.entry_id,
                track: job.track,
                peer_name: job.peer_name.clone(),
                progress: state.progress.clamp(0.0, 0.99),
                model: state.model.unwrap_or(StemModelUsed::RoFormer),
            });
        }
        if last_progress_at.elapsed() >= STALL_TIMEOUT || started.elapsed() >= MAX_PREPARE_DEADLINE {
            ctx.cancel_peer(&job.peer_id, job.track).await;
            ctx.report(StemOffloadReport::Failed {
                gen_id: job.gen_id,
                entry_id: job.entry_id,
                track: job.track,
                message: "peer_stalled".to_owned(),
                background: job.background,
            });
            return;
        }
        tokio::time::sleep(POLL_EVERY).await;
        if ctx.cancelled(&job) {
            ctx.cancel_peer(&job.peer_id, job.track).await;
            return;
        }
        match ctx
            .call_json(
                &job.peer_id,
                http::Method::GET,
                &status_uri,
                Body::empty(),
                None,
                REQ_WAIT,
            )
            .await
        {
            Ok(s) => {
                transient_streak = 0;
                if s.progress > last_progress + 0.001 || s.status != "preparing" {
                    last_progress = s.progress;
                    last_progress_at = Instant::now();
                }
                state = s;
            }
            Err(CallErr::Transient(why)) if transient_streak < MAX_STATUS_TRANSIENT => {
                transient_streak += 1;
                log::debug!(
                    "mesh stems: transient status error #{transient_streak} for {}: {why}",
                    job.track
                );
                tokio::time::sleep(transient_backoff(transient_streak)).await;
            }
            Err(err) => {
                // Finish cancelling the stale job on the peer BEFORE reporting
                // Failed so an immediate user Retry cannot race ahead of DELETE.
                ctx.cancel_peer(&job.peer_id, job.track).await;
                if !ctx.cancelled(&job) {
                    ctx.report(StemOffloadReport::Failed {
                        gen_id: job.gen_id,
                        entry_id: job.entry_id,
                        track: job.track,
                        message: err.into_user_code(),
                        background: job.background,
                    });
                }
                return;
            }
        }
    }

    if ctx.cancelled(&job) {
        return;
    }
    if state.status == "unavailable" {
        ctx.report(StemOffloadReport::Unavailable {
            gen_id: job.gen_id,
            entry_id: job.entry_id,
            track: job.track,
            background: job.background,
        });
        return;
    }
    if state.status != "ready" {
        ctx.report(StemOffloadReport::Failed {
            gen_id: job.gen_id,
            entry_id: job.entry_id,
            track: job.track,
            message: state
                .message
                .unwrap_or_else(|| "Peer could not separate vocals".to_owned()),
            background: job.background,
        });
        return;
    }

    // Download both Opus stems in parallel into unique staged `.part` files
    // wrapped in `PartGuard`s, then commit both renames atomically (with backup
    // rollback on failure) only after both succeed and job is still live.
    let inst_dst = job.dest_dir.join("inst.opus");
    let vocals_dst = job.dest_dir.join("vocals.opus");
    let (r_inst, r_voc) = tokio::join!(
        ctx.download_stem_part(&job, &inst_uri, &inst_dst),
        ctx.download_stem_part(&job, &vocals_uri, &vocals_dst),
    );
    if ctx.cancelled(&job) {
        return;
    }
    match (r_inst, r_voc) {
        (Ok((p_inst, sz_i)), Ok((p_voc, sz_v))) => {
            if ctx.cancelled(&job) {
                return;
            }
            if let Err(e) = commit_stem_pair(
                p_inst,
                &inst_dst,
                p_voc,
                &vocals_dst,
                &job.dest_dir,
                job.gen_id,
                job.background,
            )
            .await
            {
                if !ctx.cancelled(&job) {
                    ctx.report(StemOffloadReport::Failed {
                        gen_id: job.gen_id,
                        entry_id: job.entry_id,
                        track: job.track,
                        message: e,
                        background: job.background,
                    });
                }
                return;
            }
            ctx.report(StemOffloadReport::Ready {
                gen_id: job.gen_id,
                entry_id: job.entry_id,
                track: job.track,
                peer_name: job.peer_name,
                model: state.model.unwrap_or(StemModelUsed::RoFormer),
                fallback: state.fallback,
                inst_path: inst_dst,
                vocals_path: vocals_dst,
                size_bytes: sz_i.saturating_add(sz_v),
                save_after: job.save_after,
                background: job.background,
            });
        }
        (Err(e), _) | (_, Err(e)) => {
            if e != "cancelled" && !ctx.cancelled(&job) {
                ctx.report(StemOffloadReport::Failed {
                    gen_id: job.gen_id,
                    entry_id: job.entry_id,
                    track: job.track,
                    message: e,
                    background: job.background,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transient_errors_map_to_localized_timeout_code_and_backoff_grows() {
        assert_eq!(
            CallErr::Transient("Peer returned HTTP 504".into()).into_user_code(),
            "peer_timeout"
        );
        assert_eq!(
            CallErr::Fatal("Peer returned HTTP 400".into()).into_user_code(),
            "Peer returned HTTP 400"
        );
        assert!(transient_backoff(1) < transient_backoff(2));
        assert!(transient_backoff(2) < transient_backoff(3));
        assert!(transient_backoff(3) < transient_backoff(4));
        assert_eq!(transient_backoff(4), transient_backoff(9));
    }

    #[test]
    fn part_path_for_is_unique_across_lanes_gens_and_attempts() {
        let dst = Path::new("/tmp/stems/42/inst.opus");
        let fg1 = part_path_for(dst, 1, false, 10);
        let bg1 = part_path_for(dst, 1, true, 10);
        let fg2 = part_path_for(dst, 1, false, 11);
        let fg_next = part_path_for(dst, 2, false, 10);
        assert_ne!(fg1, bg1);
        assert_ne!(fg1, fg2);
        assert_ne!(fg1, fg_next);
        assert_eq!(fg1.extension().and_then(|e| e.to_str()), Some("part"));
    }

    #[test]
    fn part_guard_removes_file_on_drop_unless_disarmed() {
        let dir = tempfile::tempdir().unwrap();
        let leaked = dir.path().join("aborted.part");
        std::fs::write(&leaked, b"partial").unwrap();
        {
            let _g = PartGuard::new(leaked.clone());
        }
        assert!(!leaked.exists(), "PartGuard drop must remove aborted .part file");

        let kept = dir.path().join("committed.part");
        std::fs::write(&kept, b"done").unwrap();
        {
            let mut g = PartGuard::new(kept.clone());
            g.disarm();
        }
        assert!(kept.exists(), "disarmed PartGuard must not remove file");
    }

    #[tokio::test]
    async fn commit_stem_pair_restores_prior_inst_if_vocals_rename_fails() {
        let dir = tempfile::tempdir().unwrap();
        let inst_dst = dir.path().join("inst.opus");
        let vocals_dst = dir.path().join("vocals.opus");
        let meta_dst = dir.path().join("meta.json");
        std::fs::write(&inst_dst, b"old-inst").unwrap();
        std::fs::write(&meta_dst, b"{\"version\":1}").unwrap();
        // Make `vocals.opus` a non-empty directory so renaming over it fails on all OSes.
        std::fs::create_dir_all(&vocals_dst).unwrap();
        std::fs::write(vocals_dst.join("blocker"), b"x").unwrap();

        let p_inst_path = dir.path().join("inst.new.part");
        let p_voc_path = dir.path().join("vocals.new.part");
        std::fs::write(&p_inst_path, b"new-inst").unwrap();
        std::fs::write(&p_voc_path, b"new-vocals").unwrap();

        let err = commit_stem_pair(
            PartGuard::new(p_inst_path.clone()),
            &inst_dst,
            PartGuard::new(p_voc_path.clone()),
            &vocals_dst,
            dir.path(),
            1,
            false,
        )
        .await
        .unwrap_err();
        assert!(!err.is_empty());
        assert_eq!(
            std::fs::read(&inst_dst).unwrap(),
            b"old-inst",
            "prior inst.opus must be restored when vocals rename fails"
        );
        assert!(meta_dst.is_file());
        assert!(!p_inst_path.exists());
        assert!(!p_voc_path.exists());
    }
}
