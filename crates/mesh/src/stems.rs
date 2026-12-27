//! Mesh vocal-separation offload worker (`nikgob-mesh`): takes
//! [`StemOffloadJob`]s from `nikgob-runtime` (on Android / devices without
//! local ONNX), asks a paired online PC/Server peer to separate the track over
//! the encrypted QUIC Mesh tunnel (`/v1/stems/...`), polls live progress,
//! downloads `inst.opus` + `vocals.opus` with BLAKE3 integrity verification,
//! and reports [`StemOffloadReport`] back to the runtime.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use axum::body::Body;
use futures_util::StreamExt as _;
use nikgob_api::HASH_HEADER;
use nikgob_runtime::RuntimeHandle;
use nikgob_view::{
    Command, StemFallbackReason, StemModelPref, StemModelUsed, StemOffloadJob, StemOffloadReport,
};
use serde::Deserialize;
use tokio::io::AsyncWriteExt as _;
use tokio::sync::mpsc;

use crate::MeshClient;

const JOBS: usize = 32;
const REQ_WAIT: Duration = Duration::from_secs(15);
const UPLOAD_WAIT: Duration = Duration::from_secs(60);
const DL_HEAD_WAIT: Duration = Duration::from_secs(15);
const DL_STALL: Duration = Duration::from_secs(20);
const POLL_EVERY: Duration = Duration::from_millis(400);
const PREPARE_DEADLINE: Duration = Duration::from_secs(180);
const MAX_UPLOAD_BYTES: u64 = 64 * 1024 * 1024;
const MAX_STEM_BYTES: u64 = 64 * 1024 * 1024;
const JSON_MAX: usize = 256 * 1024;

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
    let (tx, rx) = mpsc::channel::<StemOffloadJob>(JOBS);
    let fg_gen = Arc::new(AtomicU64::new(0));
    let bg_gen = Arc::new(AtomicU64::new(0));
    let fg_for_link = Arc::clone(&fg_gen);
    let bg_for_link = Arc::clone(&bg_gen);
    runtime.link_stems(move |job| {
        if job.background {
            bg_for_link.store(job.gen_id, Ordering::Release);
        } else {
            fg_for_link.store(job.gen_id, Ordering::Release);
        }
        tx.try_send(job).is_ok()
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

    async fn call_json(
        &self,
        peer: &str,
        method: http::Method,
        path: &str,
        body: Body,
        content_type: Option<&str>,
        wait: Duration,
    ) -> Result<StemStatusResp, String> {
        let mut b = http::Request::builder().method(method).uri(path);
        if let Some(ct) = content_type {
            b = b.header(http::header::CONTENT_TYPE, ct);
        }
        let req = b.body(body).map_err(|e| e.to_string())?;
        let resp = tokio::time::timeout(wait, self.client.request(peer, req))
            .await
            .map_err(|_| "Request timed out".to_owned())?
            .map_err(|e| e.to_string())?;
        let status = resp.status();
        let bytes = tokio::time::timeout(
            wait,
            axum::body::to_bytes(resp.into_body(), JSON_MAX),
        )
        .await
        .map_err(|_| "Response timed out".to_owned())?
        .map_err(|e| e.to_string())?;
        if !status.is_success() {
            return Err(format!("Peer returned HTTP {}", status.as_u16()));
        }
        serde_json::from_slice(&bytes).map_err(|e| format!("Invalid stem status JSON: {e}"))
    }

    async fn download_stem(
        &self,
        job: &StemOffloadJob,
        uri: &str,
        dst: &Path,
    ) -> Result<u64, String> {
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
        let part = PathBuf::from(format!("{}.part", dst.display()));
        let mut file = tokio::fs::File::create(&part)
            .await
            .map_err(|e| e.to_string())?;
        let mut hasher = blake3::Hasher::new();
        let mut stream = resp.into_body().into_data_stream();
        let mut total = 0u64;

        loop {
            if self.cancelled(job) {
                drop(file);
                let _ = tokio::fs::remove_file(&part).await;
                return Err("cancelled".to_owned());
            }
            let next = tokio::time::timeout(DL_STALL, stream.next()).await;
            match next {
                Ok(Some(Ok(chunk))) => {
                    total = total.saturating_add(chunk.len() as u64);
                    if total > MAX_STEM_BYTES {
                        drop(file);
                        let _ = tokio::fs::remove_file(&part).await;
                        return Err("Stem file exceeds size limit".to_owned());
                    }
                    hasher.update(&chunk);
                    file.write_all(&chunk).await.map_err(|e| e.to_string())?;
                }
                Ok(Some(Err(e))) => {
                    drop(file);
                    let _ = tokio::fs::remove_file(&part).await;
                    return Err(format!("Stem stream error: {e}"));
                }
                Ok(None) => break,
                Err(_) => {
                    drop(file);
                    let _ = tokio::fs::remove_file(&part).await;
                    return Err("Stem download stalled".to_owned());
                }
            }
        }
        file.flush().await.map_err(|e| e.to_string())?;
        drop(file);

        if total == 0 {
            let _ = tokio::fs::remove_file(&part).await;
            return Err("Empty stem download".to_owned());
        }
        if let Some(exp) = expected_hash {
            let got = hasher.finalize().to_hex().to_string();
            if !got.eq_ignore_ascii_case(&exp) {
                let _ = tokio::fs::remove_file(&part).await;
                return Err("Stem integrity check failed".to_owned());
            }
        }
        #[cfg(windows)]
        if dst.exists() {
            let _ = tokio::fs::remove_file(dst).await;
        }
        tokio::fs::rename(&part, dst)
            .await
            .map_err(|e| e.to_string())?;
        Ok(total)
    }
}

async fn dispatch(ctx: Ctx, mut jobs: mpsc::Receiver<StemOffloadJob>) {
    let mut active_fg: Option<tokio::task::JoinHandle<()>> = None;
    let mut active_bg: Option<tokio::task::JoinHandle<()>> = None;
    while let Some(job) = jobs.recv().await {
        if ctx.cancelled(&job) {
            continue;
        }
        let c = ctx.clone();
        if job.background {
            if let Some(h) = active_bg.take() {
                h.abort();
            }
            active_bg = Some(tokio::spawn(async move {
                run_job(c, job).await;
            }));
        } else {
            if let Some(h) = active_fg.take() {
                h.abort();
            }
            active_fg = Some(tokio::spawn(async move {
                run_job(c, job).await;
            }));
        }
    }
    if let Some(h) = active_fg {
        h.abort();
    }
    if let Some(h) = active_bg {
        h.abort();
    }
}

async fn run_job(ctx: Ctx, job: StemOffloadJob) {
    let pref = pref_query(job.pref);
    let prepare_uri = format!("/v1/stems/{}/prepare?pref={pref}", job.track);
    let status_uri = format!("/v1/stems/{}/status?pref={pref}", job.track);
    let inst_uri = format!("/v1/stems/{}/inst.opus?pref={pref}", job.track);
    let vocals_uri = format!("/v1/stems/{}/vocals.opus?pref={pref}", job.track);

    let init_body = serde_json::json!({ "pref": job.pref }).to_string();
    let mut state = match ctx
        .call_json(
            &job.peer_id,
            http::Method::POST,
            &prepare_uri,
            Body::from(init_body),
            Some("application/json"),
            REQ_WAIT,
        )
        .await
    {
        Ok(s) => s,
        Err(message) => {
            if !ctx.cancelled(&job) {
                ctx.report(StemOffloadReport::Failed {
                    gen_id: job.gen_id,
                    entry_id: job.entry_id,
                    track: job.track,
                    message,
                    background: job.background,
                });
            }
            return;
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
                Err(message) => {
                    if !ctx.cancelled(&job) {
                        ctx.report(StemOffloadReport::Failed {
                            gen_id: job.gen_id,
                            entry_id: job.entry_id,
                            track: job.track,
                            message,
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

    let deadline = Instant::now() + PREPARE_DEADLINE;
    while state.status == "preparing" {
        if ctx.cancelled(&job) {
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
        if Instant::now() >= deadline {
            ctx.report(StemOffloadReport::Failed {
                gen_id: job.gen_id,
                entry_id: job.entry_id,
                track: job.track,
                message: "Separation timed out on peer".to_owned(),
                background: job.background,
            });
            return;
        }
        tokio::time::sleep(POLL_EVERY).await;
        if ctx.cancelled(&job) {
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
            Ok(s) => state = s,
            Err(message) => {
                if !ctx.cancelled(&job) {
                    ctx.report(StemOffloadReport::Failed {
                        gen_id: job.gen_id,
                        entry_id: job.entry_id,
                        track: job.track,
                        message,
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

    // Download both Opus stems in parallel into `<dest_dir>/`.
    let inst_dst = job.dest_dir.join("inst.opus");
    let vocals_dst = job.dest_dir.join("vocals.opus");
    let (r_inst, r_voc) = tokio::join!(
        ctx.download_stem(&job, &inst_uri, &inst_dst),
        ctx.download_stem(&job, &vocals_uri, &vocals_dst),
    );
    if ctx.cancelled(&job) {
        return;
    }
    match (r_inst, r_voc) {
        (Ok(sz_i), Ok(sz_v)) => {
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
