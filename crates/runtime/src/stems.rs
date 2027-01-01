//! Karaoke («Караоке») runtime orchestration: session-only playback control,
//! 2-second progressive chunk-streaming vocal separation, warm ONNX model reuse
//! with 25-second idle auto-unload, background next-track pre-separation,
//! permanent «Сохранить караоке» pinning, and bounded LRU stem caching
//! (`<data_dir>/cache/stems/`).
//!
//! Active karaoke state (`active`, `vocal_level`, `solo_vocal`, `scope`,
//! `phase`, `next`, `streaming_progress`) is strictly session-only and never
//! persisted to `prefs.json` or `session.json`. Restarting the player always
//! starts with karaoke off, `vocal_level = 1.0`, `solo_vocal = false`, and
//! `scope = KaraokeScope::Session`.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender};
use nikgob_align::catalog::{Catalog, DOWNLOAD_DISK_RESERVE_BYTES, ModelId, RUNTIME_AVAILABLE};
use nikgob_align::engine::{Device, GpuArbiter, GpuOwner, card_free, gpu_arbiter};
use nikgob_align::stems::{
    self as astems, CachedStems, FallbackReason, PinGuard, ProgressiveChunk, ProgressiveHooks,
    SeparationOptions, StemCache, StemCacheStats, StemModelPref, StemModelUsed, StemSeparator,
};
use nikgob_align::Error as AlignError;
use nikgob_audio::ProgressiveStems;
use nikgob_core::i18n::{KaraokeStrings, Locale, karaoke_in};
use nikgob_core::model::{Source, SourceKind, TrackId};
use nikgob_core::streaming::Service as StreamKind;
use nikgob_view as v;

use crate::import::Internal;
use crate::queue::Entry;
use crate::{PlayStems, QualityLabel, Worker};

/// CPU thread count for ONNX neural separation sessions (capped at 2 so
/// normal-priority intra-op threads leave headroom for UI & audio).
const THREADS: usize = 2;
/// Poll cadence while waiting for a playing stream to finish caching on disk.
const BUFFER_POLL_EVERY: Duration = Duration::from_millis(1500);
/// Maximum polls (~2 min) before reporting a stream track unavailable.
const BUFFER_POLL_MAX_TRIES: u32 = 80;
/// Minimum interval between pre-first-chunk progress updates sent to the worker loop.
const PROGRESS_EVERY: Duration = Duration::from_millis(120);
/// Idle duration after the last separation job before the warm ONNX model is
/// automatically unloaded from GPU VRAM / CPU RAM.
const MODEL_IDLE_UNLOAD: Duration = Duration::from_secs(25);
/// Maximum cached file fingerprints kept in memory on the `nikgob-stems` thread.
const FINGERPRINT_CACHE_CAP: usize = 128;
/// Maximum verified cached stem entries indexed in memory on the runtime thread.
const KNOWN_STEMS_CAP: usize = 128;
/// Maximum idle time without a `/status` poll before an in-flight Mesh API
/// separation job is automatically cancelled as abandoned by the remote peer.
const API_POLL_STALE_MS: u64 = 90_000;
/// Maximum progressive chunks kept resident in RAM when a long track (>6 min)
/// spills chunks to disk.
const SPILLED_MAX_RESIDENT_CHUNKS: usize = 4;

static PROG_SPILL_SEQ: AtomicU64 = AtomicU64::new(1);

/// Messages from the background `nikgob-stems` separation thread back to [`Worker`].
pub(crate) enum Msg {
    /// Model download progress (`0.0..=1.0`) prior to neural separation.
    DownloadProgress {
        gen_id: u64,
        entry_id: u64,
        progress: f32,
    },
    /// Pre-first-chunk separation progress (`0.0..=1.0`) while decoding, loading
    /// the model, or computing the first chunk at the current playback position.
    Progress {
        gen_id: u64,
        entry_id: u64,
        progress: f32,
        model: v::StemModelUsed,
    },
    /// Cache hit discovered off-thread — ready for immediate dual-stem attach.
    CachedHit {
        gen_id: u64,
        entry_id: u64,
        track_key: String,
        source_path: PathBuf,
        cached: CachedStems,
        pin: PinGuard,
        stats: StemCacheStats,
    },
    /// First progressive chunk (at `start_pos_s`) finished — ready for immediate
    /// progressive dual-stem playback while remaining chunks stream in background.
    ProgressiveReady {
        gen_id: u64,
        entry_id: u64,
        key: String,
        stems: Arc<ProgressiveStems>,
        model: v::StemModelUsed,
        fallback: Option<v::StemFallbackReason>,
        streaming_progress: f32,
    },
    /// Runtime fallback switched separator model/device mid-track: cancel any
    /// previous progressive buffer and reset UI progress before the new pass.
    ProgressiveReset {
        gen_id: u64,
        entry_id: u64,
        model: v::StemModelUsed,
    },
    /// Subsequent progressive chunk completed while progressive playback is active.
    StreamingProgress {
        gen_id: u64,
        entry_id: u64,
        progress: f32,
    },
    /// All progressive chunks finished and `inst.opus` + `vocals.opus` were
    /// committed to [`StemCache`].
    StemsCached {
        gen_id: u64,
        entry_id: u64,
        track_key: String,
        source_path: PathBuf,
        cached: CachedStems,
        pin: PinGuard,
        stats: StemCacheStats,
    },
    /// Foreground cache miss when neural separation is unavailable on this host
    /// or the source file cannot be read.
    Unavailable {
        gen_id: u64,
        entry_id: u64,
    },
    /// Foreground separation or model download failed.
    Failed {
        gen_id: u64,
        entry_id: u64,
        message: String,
    },
    /// Background next-track prefetch hit or completed.
    PrefetchReady {
        gen_id: u64,
        entry_id: u64,
        track_key: String,
        source_path: PathBuf,
        cached: CachedStems,
        pin: PinGuard,
        stats: StemCacheStats,
    },
    /// Background next-track prefetch cancelled, skipped, or failed quietly.
    PrefetchEnded {
        gen_id: u64,
        entry_id: u64,
    },
    /// Warm ONNX vocal-separator residency changed (loaded, switched, or unloaded).
    ModelLoaded(Option<v::LoadedStemModel>),
    /// Saved-pin status updated or queried off-thread for a track.
    SavedUpdated {
        entry_id: Option<u64>,
        track: TrackId,
        track_key: String,
        source_path: PathBuf,
        key: Option<String>,
        saved: bool,
        cached: Option<CachedStems>,
        stats: StemCacheStats,
        toast: Option<String>,
    },
    /// Background `KaraokePrepareTrack` / save-on-miss separation started.
    PrepareStarted {
        title: String,
    },
    /// Background `KaraokePrepareTrack` / save-on-miss separation completed & saved.
    PrepareFinished {
        track: TrackId,
        track_key: String,
        source_path: PathBuf,
        title: String,
        cached: CachedStems,
        stats: StemCacheStats,
    },
    /// Background `KaraokePrepareTrack` / save-on-miss separation failed.
    PrepareFailed {
        title: String,
        message: String,
    },
    /// Mesh offload API separation progress update (`0.0..=1.0`).
    ApiPrepareProgress {
        job_id: u64,
        track: TrackId,
        progress: f32,
        model: v::StemModelUsed,
    },
    /// Mesh offload API separation finished and cached on disk.
    ApiPrepareReady {
        job_id: u64,
        track: TrackId,
        track_key: String,
        source_path: PathBuf,
        cached: CachedStems,
        pin: Option<PinGuard>,
        stats: StemCacheStats,
    },
    /// Mesh offload API separation failed or unavailable.
    ApiPrepareFailed {
        job_id: u64,
        track: TrackId,
        message: String,
    },
    /// Mesh offload API separation was cancelled by peer, unload, or poll timeout.
    ApiPrepareCancelled {
        job_id: u64,
        track: TrackId,
    },
}

struct FgJob {
    gen_id: u64,
    entry_id: u64,
    track: TrackId,
    track_key: String,
    source_path: PathBuf,
    start_pos_s: f64,
    opts: SeparationOptions,
    save_after: bool,
    offline: bool,
    available: bool,
    locale: Locale,
}

struct BgJob {
    gen_id: u64,
    entry_id: u64,
    track: TrackId,
    track_key: String,
    source_path: PathBuf,
    opts: SeparationOptions,
    cache_only: bool,
    offline: bool,
    allow_bg_download: bool,
}

struct PrepareJob {
    track: TrackId,
    track_key: String,
    title: String,
    source_path: PathBuf,
    opts: SeparationOptions,
    offline: bool,
    available: bool,
    locale: Locale,
}

struct SetSavedCmd {
    entry_id: Option<u64>,
    track: TrackId,
    track_key: String,
    title: String,
    source_path: PathBuf,
    known_key: Option<String>,
    saved: bool,
    /// When `true` and `saved == true`, prefer pinning an already-cached entry
    /// (e.g. currently playing stems) instead of forcing re-separation.
    prefer_existing: bool,
    opts: SeparationOptions,
    offline: bool,
    available: bool,
    locale: Locale,
    emit_toast: bool,
}

struct QuerySavedCmd {
    entry_id: u64,
    track: TrackId,
    track_key: String,
    source_path: PathBuf,
}

struct ApiPrepareJob {
    job_id: u64,
    track: TrackId,
    track_key: String,
    source_path: PathBuf,
    cleanup_source: bool,
    opts: SeparationOptions,
    offline: bool,
    available: bool,
    locale: Locale,
    cancel: Arc<AtomicBool>,
    last_polled_ms: Arc<AtomicU64>,
}

struct ApiJobControl {
    job_id: u64,
    cancel: Arc<AtomicBool>,
    last_polled_ms: Arc<AtomicU64>,
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn api_poll_stale(last_polled_ms: &AtomicU64) -> bool {
    let last = last_polled_ms.load(Ordering::Acquire);
    last > 0 && now_unix_ms().saturating_sub(last) >= API_POLL_STALE_MS
}

/// Download lease keeping a freshly-ready Mesh API stem pinned against explicit
/// cache clears while the remote peer fetches `inst.opus` and `vocals.opus`.
const API_READY_LEASE: Duration = Duration::from_secs(120);

enum ApiJobState {
    Preparing {
        job_id: u64,
        progress: f32,
        model: v::StemModelUsed,
    },
    Ready {
        model: v::StemModelUsed,
        fallback: Option<v::StemFallbackReason>,
        inst_path: PathBuf,
        vocals_path: PathBuf,
        inst_bytes: u64,
        vocals_bytes: u64,
        /// Keeps freshly separated Mesh stems pinned against `karaoke_cache_mb = Off`
        /// pruning until the phone downloads them or newer API entries evict it.
        _pin: Option<PinGuard>,
        /// Deadline until which `_pin` is protected from explicit cache clear.
        pin_until: Instant,
    },
    Failed(String),
}

enum WorkerCmd {
    Foreground(FgJob),
    Background(BgJob),
    PrepareTrack(PrepareJob),
    ApiPrepare(ApiPrepareJob),
    ApiCancel(TrackId),
    SetSaved(SetSavedCmd),
    QuerySaved(QuerySavedCmd),
    Unload,
    /// Eviction request from the shared [`GpuArbiter`]: drops GPU sessions
    /// without discarding queued background/prepare work.
    UnloadGpu,
}

/// Identity of the currently running foreground separation job so restarting
/// or repeating the exact same track preserves its in-flight separation and
/// already-separated progressive chunks instead of restarting from 0%.
#[derive(Clone, Debug)]
struct FgIdentity {
    gen_id: u64,
    origin_entry_id: u64,
    track: TrackId,
    source_path: PathBuf,
    model_pref: astems::StemModelPref,
}

/// Currently attached progressive dual-stem stream kept alongside its metadata
/// so same-track restarts can reattach without losing model/fallback state.
struct ActiveProgressive {
    key: String,
    stems: Arc<ProgressiveStems>,
    model: v::StemModelUsed,
    fallback: Option<v::StemFallbackReason>,
}

/// Progressive stream waiting for the listener's current chunk to finish
/// before hot-attaching (prevents audio stutter when the listener seeked or
/// advanced past chunk 0 while it was computing).
struct PendingProgressive {
    gen_id: u64,
    entry_id: u64,
    key: String,
    stems: Arc<ProgressiveStems>,
    model: v::StemModelUsed,
    fallback: Option<v::StemFallbackReason>,
    streaming_progress: f32,
}

/// Grace window after `detach_stems` / track switch before dropping a stem's
/// cache pin so the async audio decoder finishes closing open Opus handles
/// (preventing Windows `os error 145` during `karaoke_cache_mb == Off` pruning).
const PIN_RETIRE_GRACE: Duration = Duration::from_millis(750);

struct PinnedEntry {
    _pin: PinGuard,
    key: String,
    model: v::StemModelUsed,
    fallback: Option<v::StemFallbackReason>,
    saved: bool,
}

struct WaitingBuffer {
    entry_id: u64,
    track: TrackId,
    service: StreamKind,
    locator: String,
    track_key: String,
    next_poll: Instant,
    tries: u32,
}

enum TrackAudio {
    Ready {
        path: PathBuf,
        track_key: String,
    },
    WaitingStream {
        service: StreamKind,
        locator: String,
        track_key: String,
    },
    Unavailable,
}

struct StemWorkerHandle {
    tx: Sender<WorkerCmd>,
    thread: Option<std::thread::JoinHandle<()>>,
}

/// Session-only karaoke state and stem-cache handle owned by [`Worker`].
pub(crate) struct KaraokeState {
    cache: StemCache,
    models_dir: PathBuf,
    available: bool,
    active: bool,
    vocal_level: f32,
    /// Last active vocal slider position remembered for this session only
    /// (defaults to `0.0` on startup; never persisted).
    target_vocal: f32,
    solo_vocal: bool,
    scope: v::KaraokeScope,
    phase: v::KaraokePhase,
    next: v::KaraokeNext,
    streaming_progress: Option<f32>,
    saved: bool,
    loaded_model: Option<v::LoadedStemModel>,
    active_entry: Option<u64>,
    active_key: Option<String>,
    attached_entry: Option<u64>,
    fg_job: Option<FgIdentity>,
    active_progressive: Option<ActiveProgressive>,
    pending_progressive: Option<PendingProgressive>,
    /// Entry id awaiting stream buffering with a pending «Сохранить караоке» flag.
    save_when_ready_entry: Option<u64>,
    pins: HashMap<u64, PinnedEntry>,
    /// Recently detached/replaced stem pins held briefly until async audio
    /// detach / crossfade tails finish closing file handles.
    retiring_pins: Vec<(Instant, PinGuard)>,
    /// Verified cached stems indexed by `(track_key, source_path)` so gapless
    /// next requests and saved-flag refreshes stay zero-I/O on the main loop.
    known_stems: HashMap<(String, PathBuf), CachedStems>,
    api_jobs: HashMap<TrackId, ApiJobState>,
    api_controls: HashMap<TrackId, ApiJobControl>,
    api_job_seq: u64,
    waiting_buffer: Option<WaitingBuffer>,
    prefetch_in_flight: Option<(u64, PathBuf)>,
    cache_entries: u32,
    cache_bytes: u64,
    saved_entries: u32,
    saved_bytes: u64,
    worker: Option<StemWorkerHandle>,
    fg_gen: Arc<AtomicU64>,
    bg_gen: Arc<AtomicU64>,
    /// Shared flag set by `Command::KaraokeSetSaved(true)` while foreground
    /// separation/streaming is in flight so the final cache commit marks `saved = true`.
    fg_save_flag: Arc<AtomicBool>,
    /// Latest audible playback position (ms) of the playing track, read by
    /// runtime fallback resets (`on_reset`) so a fallback model starts at the
    /// listener's live position instead of a stale `start_pos_s`.
    live_pos_ms: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    tx: Sender<Internal>,
}

impl KaraokeState {
    pub(crate) fn new(stems_dir: PathBuf, models_dir: PathBuf, tx: Sender<Internal>) -> Self {
        let cache = StemCache::new(stems_dir);
        let stats = cache.stats();
        Self {
            cache,
            models_dir,
            available: RUNTIME_AVAILABLE,
            active: false,
            vocal_level: 1.0,
            target_vocal: 0.0,
            solo_vocal: false,
            scope: v::KaraokeScope::Session,
            phase: v::KaraokePhase::Idle,
            next: v::KaraokeNext::None,
            streaming_progress: None,
            saved: false,
            loaded_model: None,
            active_entry: None,
            active_key: None,
            attached_entry: None,
            fg_job: None,
            active_progressive: None,
            pending_progressive: None,
            save_when_ready_entry: None,
            pins: HashMap::new(),
            retiring_pins: Vec::new(),
            known_stems: HashMap::new(),
            api_jobs: HashMap::new(),
            api_controls: HashMap::new(),
            api_job_seq: 0,
            waiting_buffer: None,
            prefetch_in_flight: None,
            cache_entries: u32::try_from(stats.entries).unwrap_or(u32::MAX),
            cache_bytes: stats.total_bytes,
            saved_entries: u32::try_from(stats.saved_entries).unwrap_or(u32::MAX),
            saved_bytes: stats.saved_bytes,
            worker: None,
            fg_gen: Arc::new(AtomicU64::new(0)),
            bg_gen: Arc::new(AtomicU64::new(0)),
            fg_save_flag: Arc::new(AtomicBool::new(false)),
            live_pos_ms: Arc::new(AtomicU64::new(0)),
            stop: Arc::new(AtomicBool::new(false)),
            tx,
        }
    }

    pub(crate) fn set_stem_link(&mut self, _link: crate::StemLink) {}

    pub(crate) fn view(&self) -> v::KaraokeView {
        let active_bytes = self
            .active_key
            .as_deref()
            .and_then(|k| {
                self.known_stems
                    .values()
                    .find(|c| c.key == k)
                    .map(|c| c.bytes)
            })
            .unwrap_or(0);
        v::KaraokeView {
            active: self.active,
            vocal_level: self.vocal_level,
            solo_vocal: self.solo_vocal,
            scope: self.scope,
            phase: self.phase.clone(),
            next: self.next,
            streaming_progress: self.streaming_progress,
            saved: self.saved,
            loaded_model: self.loaded_model,
            cache_entries: self.cache_entries,
            cache_bytes: self.cache_bytes,
            saved_entries: self.saved_entries,
            saved_bytes: self.saved_bytes,
            available: self.available,
            local_runtime: self.available,
            source: self.active.then_some(v::KaraokeSource::Local),
            active_bytes,
            peer_name: None,
        }
    }

    /// Updates the live playback position observed by the separation worker
    /// when a mid-track model fallback needs a fresh `start_frame`.
    pub(crate) fn set_live_pos(&self, pos: Duration) {
        let ms = u64::try_from(pos.as_millis()).unwrap_or(u64::MAX);
        self.live_pos_ms.store(ms, Ordering::Release);
    }

    pub(crate) fn vocal_level(&self) -> f32 {
        self.vocal_level
    }

    pub(crate) fn solo_vocal(&self) -> bool {
        self.solo_vocal
    }

    pub(crate) fn poll_deadline(&self) -> Option<Instant> {
        let buf_due = self.waiting_buffer.as_ref().map(|w| w.next_poll);
        let retire_due = self.retiring_pins.iter().map(|(until, _)| *until).min();
        match (buf_due, retire_due) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    fn retire_pin(&mut self, pin: PinGuard, grace: Duration) {
        self.retiring_pins.push((Instant::now() + grace, pin));
    }

    fn sweep_expired_retiring_pins(&mut self) -> bool {
        let now = Instant::now();
        let before = self.retiring_pins.len();
        self.retiring_pins.retain(|(until, _)| *until > now);
        self.retiring_pins.len() != before
    }

    /// Pins a `known_stems` entry BEFORE checking `is_file()` so concurrent
    /// Storage Center cleanup or `Off`-cache pruning cannot evict it in between.
    fn lookup_known_pinned(
        &mut self,
        track_key: &str,
        source_path: &Path,
        pref: StemModelPref,
    ) -> Option<(CachedStems, PinGuard)> {
        let key = (track_key.to_owned(), source_path.to_path_buf());
        let hit = self
            .known_stems
            .get(&key)
            .filter(|c| c.model_used.satisfies(pref))
            .cloned()?;
        let pin = self.cache.pin(&hit.key).ok()?;
        if hit.inst_path.is_file() && hit.vocals_path.is_file() {
            Some((hit, pin))
        } else {
            drop(pin);
            self.known_stems.remove(&key);
            None
        }
    }

    /// Drops `Failed` and lease-expired `Ready` Mesh API entries so stale
    /// `PinGuard`s do not block explicit user cache clearing while preserving
    /// active `Preparing` jobs and freshly-ready entries still inside their
    /// download lease.
    fn clear_finished_api_jobs(&mut self) {
        let now = Instant::now();
        self.api_jobs.retain(|_, st| match st {
            ApiJobState::Preparing { .. } => true,
            ApiJobState::Ready { pin_until, .. } => *pin_until > now,
            ApiJobState::Failed(_) => false,
        });
    }

    fn apply_stats(&mut self, stats: StemCacheStats) {
        self.cache_entries = u32::try_from(stats.entries).unwrap_or(u32::MAX);
        self.cache_bytes = stats.total_bytes;
        self.saved_entries = u32::try_from(stats.saved_entries).unwrap_or(u32::MAX);
        self.saved_bytes = stats.saved_bytes;
    }

    fn remember_cached(&mut self, track_key: &str, source_path: &Path, cached: &CachedStems) {
        if self.known_stems.len() >= KNOWN_STEMS_CAP {
            self.known_stems.clear();
        }
        self.known_stems
            .insert((track_key.to_owned(), source_path.to_path_buf()), cached.clone());
    }

    fn cancel_active_progressive(&mut self) {
        if let Some(prog) = self.active_progressive.take() {
            prog.stems.cancel();
        }
        if let Some(pending) = self.pending_progressive.take() {
            pending.stems.cancel();
        }
        self.streaming_progress = None;
    }

    /// Returns the live playing `entry_id` when a foreground message from
    /// `(gen_id, msg_entry_id)` still targets the currently playing track
    /// (including after a same-track restart/repeat that reused the in-flight job).
    fn matches_fg(&self, gen_id: u64, msg_entry_id: u64, playing: Option<Entry>) -> Option<u64> {
        if !self.active || self.fg_current() != gen_id {
            return None;
        }
        let live = playing?;
        if live.id == msg_entry_id {
            return Some(live.id);
        }
        if self.fg_job.as_ref().is_some_and(|fg| {
            fg.gen_id == gen_id && fg.origin_entry_id == msg_entry_id && fg.track == live.track
        }) {
            return Some(live.id);
        }
        None
    }

    fn bump_api_job(&mut self) -> u64 {
        self.api_job_seq = self.api_job_seq.wrapping_add(1).max(1);
        self.api_job_seq
    }

    /// Keeps `api_jobs` bounded without wiping live `Preparing` jobs or active
    /// `Ready` stems currently being downloaded by a peer.
    fn evict_finished_api_jobs(&mut self, exclude: TrackId) {
        const API_JOBS_CAP: usize = 16;
        if self.api_jobs.len() < API_JOBS_CAP {
            return;
        }
        let drop_ids: Vec<TrackId> = self
            .api_jobs
            .iter()
            .filter(|(id, st)| **id != exclude && !matches!(st, ApiJobState::Preparing { .. }))
            .map(|(id, _)| *id)
            .take(self.api_jobs.len().saturating_sub(API_JOBS_CAP / 2))
            .collect();
        for id in drop_ids {
            self.api_jobs.remove(&id);
        }
    }

    fn bump_fg(&self) -> u64 {
        self.fg_gen.fetch_add(1, Ordering::AcqRel) + 1
    }

    fn bump_bg(&self) -> u64 {
        self.bg_gen.fetch_add(1, Ordering::AcqRel) + 1
    }

    fn fg_current(&self) -> u64 {
        self.fg_gen.load(Ordering::Acquire)
    }

    fn bg_current(&self) -> u64 {
        self.bg_gen.load(Ordering::Acquire)
    }

    fn ensure_worker(&mut self) -> Option<&Sender<WorkerCmd>> {
        if self.worker.is_none() {
            let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded();
            let cache = self.cache.clone();
            let catalog = Catalog::new(self.models_dir.clone());
            let tx = self.tx.clone();
            let fg_gen = Arc::clone(&self.fg_gen);
            let bg_gen = Arc::clone(&self.bg_gen);
            let fg_save_flag = Arc::clone(&self.fg_save_flag);
            let live_pos_ms = Arc::clone(&self.live_pos_ms);
            let stop = Arc::clone(&self.stop);
            let gpu_evict_requested = Arc::new(AtomicBool::new(false));
            let evict_flag = Arc::clone(&gpu_evict_requested);
            let evict_tx = cmd_tx.clone();
            gpu_arbiter().register_evictor(
                GpuOwner::Stems,
                Arc::new(move || {
                    evict_flag.store(true, Ordering::Release);
                    if evict_tx.send(WorkerCmd::UnloadGpu).is_err() {
                        gpu_arbiter().mark_unloaded(GpuOwner::Stems);
                    }
                }),
            );
            match std::thread::Builder::new()
                .name("nikgob-stems".into())
                .spawn(move || {
                    stem_worker_loop(
                        cmd_rx,
                        cache,
                        catalog,
                        tx,
                        fg_gen,
                        bg_gen,
                        fg_save_flag,
                        live_pos_ms,
                        gpu_evict_requested,
                        stop,
                    );
                }) {
                Ok(h) => {
                    self.worker = Some(StemWorkerHandle {
                        tx: cmd_tx,
                        thread: Some(h),
                    });
                }
                Err(e) => {
                    gpu_arbiter().unregister(GpuOwner::Stems);
                    log::warn!("stems: cannot spawn separation thread: {e}");
                    return None;
                }
            }
        }
        self.worker.as_ref().map(|w| &w.tx)
    }

    pub(crate) fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Release);
        gpu_arbiter().unregister(GpuOwner::Stems);
        self.bump_fg();
        self.bump_bg();
        self.cancel_active_progressive();
        self.waiting_buffer = None;
        self.prefetch_in_flight = None;
        self.pins.clear();
        self.retiring_pins.clear();
        if let Some(mut handle) = self.worker.take() {
            let _ = handle.tx.send(WorkerCmd::Unload);
            drop(handle.tx);
            if let Some(t) = handle.thread.take() {
                let deadline = Instant::now() + Duration::from_secs(5);
                while !t.is_finished() && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(20));
                }
                if t.is_finished() {
                    let _ = t.join();
                } else {
                    log::warn!("stems: separation thread still busy at shutdown");
                }
            }
        }
        self.loaded_model = None;
    }
}

impl Drop for KaraokeState {
    fn drop(&mut self) {
        self.shutdown();
    }
}

// ---------------------------------------------------------------------------
// Type conversions (view <-> align)
// ---------------------------------------------------------------------------

const fn to_align_pref(pref: v::StemModelPref) -> StemModelPref {
    match pref {
        v::StemModelPref::Auto => StemModelPref::Auto,
        v::StemModelPref::RoFormerOnly => StemModelPref::RoFormerOnly,
        v::StemModelPref::KimOnly => StemModelPref::KimOnly,
    }
}

const fn from_align_model(model: StemModelUsed) -> v::StemModelUsed {
    match model {
        StemModelUsed::RoFormer => v::StemModelUsed::RoFormer,
        StemModelUsed::KimVocal2 => v::StemModelUsed::KimVocal2,
    }
}

const fn from_align_fallback(reason: FallbackReason) -> v::StemFallbackReason {
    match reason {
        FallbackReason::LowVram => v::StemFallbackReason::LowVram,
        FallbackReason::ModelNotDownloaded => v::StemFallbackReason::ModelNotDownloaded,
        FallbackReason::CpuDevice => v::StemFallbackReason::CpuDevice,
        FallbackReason::RoFormerFailed => v::StemFallbackReason::RoFormerFailed,
    }
}

const fn to_loaded_view(loaded: Option<(StemModelUsed, Device)>) -> Option<v::LoadedStemModel> {
    match loaded {
        Some((model, device)) => Some(v::LoadedStemModel {
            model: from_align_model(model),
            on_gpu: matches!(device, Device::Gpu),
        }),
        None => None,
    }
}

const fn model_satisfies_view(model: v::StemModelUsed, pref: v::StemModelPref) -> bool {
    match pref {
        v::StemModelPref::Auto => true,
        v::StemModelPref::RoFormerOnly => matches!(model, v::StemModelUsed::RoFormer),
        v::StemModelPref::KimOnly => matches!(model, v::StemModelUsed::KimVocal2),
    }
}

/// Zero-I/O provisional model hint displayed on the main thread during the
/// millisecond before the worker thread checks cache / plans separation.
const fn provisional_model(pref: StemModelPref, device: Device) -> v::StemModelUsed {
    match pref {
        StemModelPref::KimOnly => v::StemModelUsed::KimVocal2,
        StemModelPref::RoFormerOnly => v::StemModelUsed::RoFormer,
        StemModelPref::Auto => match device {
            Device::Gpu => v::StemModelUsed::RoFormer,
            Device::Cpu => v::StemModelUsed::KimVocal2,
        },
    }
}

fn cache_budget_bytes(mb: u32) -> u64 {
    match v::clamp_karaoke_cache_mb(mb) {
        v::KARAOKE_CACHE_MB_OFF => 0,
        v::KARAOKE_CACHE_MB_UNLIMITED => u64::MAX,
        finite => u64::from(finite) * 1024 * 1024,
    }
}

fn initial_planned_model(
    loaded: Option<(StemModelUsed, Device)>,
    pref: StemModelPref,
    device: Device,
    catalog: &Catalog,
) -> v::StemModelUsed {
    if let Some((StemModelUsed::RoFormer, Device::Gpu)) = loaded
        && device == Device::Gpu
        && catalog.ready(ModelId::SeparatorDeep)
        && matches!(pref, StemModelPref::Auto | StemModelPref::RoFormerOnly)
    {
        return v::StemModelUsed::RoFormer;
    }
    let free_vram = card_free();
    match astems::plan_separation(
        pref,
        device,
        catalog.ready(ModelId::SeparatorDeep),
        catalog.ready(ModelId::Separator),
        free_vram,
        false,
    ) {
        Ok(plan) => from_align_model(plan.model),
        Err(_) => match astems::required_model(pref, device, free_vram) {
            ModelId::SeparatorDeep => v::StemModelUsed::RoFormer,
            _ => v::StemModelUsed::KimVocal2,
        },
    }
}

// ---------------------------------------------------------------------------
// Background separation worker thread
// ---------------------------------------------------------------------------

#[derive(Default)]
struct FingerprintCache {
    entries: HashMap<PathBuf, (u64, Option<SystemTime>, String)>,
}

impl FingerprintCache {
    fn get_or_compute(&mut self, path: &Path) -> Option<String> {
        let meta = std::fs::metadata(path).ok()?;
        let len = meta.len();
        if len == 0 {
            return None;
        }
        let mtime = meta.modified().ok();
        if let Some((cached_len, cached_mtime, fp)) = self.entries.get(path)
            && *cached_len == len
            && *cached_mtime == mtime
        {
            return Some(fp.clone());
        }
        let fp = astems::fingerprint_file(path).ok()?;
        if self.entries.len() >= FINGERPRINT_CACHE_CAP {
            self.entries.clear();
        }
        self.entries.insert(path.to_path_buf(), (len, mtime, fp.clone()));
        Some(fp)
    }
}

struct WorkerEnv {
    cache: StemCache,
    catalog: Catalog,
    separator: StemSeparator,
    fp_cache: FingerprintCache,
    tx: Sender<Internal>,
    fg_gen: Arc<AtomicU64>,
    bg_gen: Arc<AtomicU64>,
    fg_save_flag: Arc<AtomicBool>,
    live_pos_ms: Arc<AtomicU64>,
    gpu_evict_requested: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    /// Shared with `on_chunk` so every `Msg::ModelLoaded` emission updates the
    /// exact last-reported state (prevents stale UI indicator after chunk>=2
    /// errors or worker panics).
    last_reported_model: Arc<Mutex<Option<(StemModelUsed, Device)>>>,
}

fn report_model_state(
    tx: &Sender<Internal>,
    last_reported: &Mutex<Option<(StemModelUsed, Device)>>,
    current: Option<(StemModelUsed, Device)>,
    force: bool,
) {
    let mut guard = last_reported.lock().unwrap_or_else(|e| e.into_inner());
    if force || *guard != current {
        *guard = current;
        drop(guard);
        let _ = tx.send(Internal::Karaoke(Msg::ModelLoaded(to_loaded_view(current))));
    }
}

impl WorkerEnv {
    fn report_model_if_changed(&mut self, force: bool) {
        let current = self.separator.loaded_model();
        report_model_state(&self.tx, &self.last_reported_model, current, force);
    }

    fn holds_gpu_residency(&self) -> bool {
        self.holds_gpu_residency_with(gpu_arbiter())
    }

    fn holds_gpu_residency_with(&self, arbiter: &GpuArbiter) -> bool {
        self.separator
            .loaded_model()
            .is_some_and(|(_, d)| d == Device::Gpu)
            || arbiter.resident() == Some(GpuOwner::Stems)
    }

    fn take_gpu_evict_requested(&self) -> bool {
        self.gpu_evict_requested.swap(false, Ordering::AcqRel)
    }

    fn unload_model(&mut self, force_notify: bool) {
        self.unload_model_with(gpu_arbiter(), force_notify);
    }

    fn unload_model_with(&mut self, arbiter: &GpuArbiter, force_notify: bool) {
        self.separator.unload();
        crate::release_thread_memory();
        self.gpu_evict_requested.store(false, Ordering::Release);
        arbiter.mark_unloaded(GpuOwner::Stems);
        self.report_model_if_changed(force_notify);
    }

    /// Acquires `quiet::heavy()` for foreground or prepare separation without
    /// risking an AB-BA deadlock against `GpuArbiter`: if `Stems` currently
    /// holds a resident GPU model and another job holds `quiet::heavy()` (which
    /// may itself be waiting in `GpuArbiter::acquire` for `Stems` to evict
    /// VRAM), unload the GPU model BEFORE blocking on `quiet::heavy()`.
    fn acquire_heavy_foreground(
        &mut self,
        who: &'static str,
        cancelled: &dyn Fn() -> bool,
    ) -> Option<crate::quiet::HeavyTurn<'static>> {
        self.acquire_heavy_foreground_with(crate::quiet::heavy(), gpu_arbiter(), who, cancelled)
    }

    fn acquire_heavy_foreground_with<'a>(
        &mut self,
        heavy: &'a crate::quiet::Heavy,
        arbiter: &GpuArbiter,
        who: &'static str,
        cancelled: &dyn Fn() -> bool,
    ) -> Option<crate::quiet::HeavyTurn<'a>> {
        if self.holds_gpu_residency_with(arbiter) {
            if self.take_gpu_evict_requested() || heavy.holder().is_some() {
                log::info!(
                    "stems: unloading resident GPU model while waiting for heavy turn ({who})"
                );
                self.unload_model_with(arbiter, false);
            } else {
                // Close any TOCTOU window where another job acquired `heavy`
                // right after the `holder()` check: try once; if contended,
                // evict VRAM after at most one `STEP` wake and then wait.
                let mut tried_once = false;
                if let Some(turn) = heavy.acquire_foreground(who, || {
                    if cancelled() {
                        return true;
                    }
                    let stop_try = tried_once;
                    tried_once = true;
                    stop_try
                }) {
                    return Some(turn);
                }
                if cancelled() {
                    return None;
                }
                log::info!(
                    "stems: unloading resident GPU model while waiting for heavy turn ({who})"
                );
                self.unload_model_with(arbiter, false);
            }
        }
        heavy.acquire_foreground(who, cancelled)
    }

    fn is_fg_cancelled(&self, gen_id: u64) -> bool {
        self.stop.load(Ordering::Acquire) || self.fg_gen.load(Ordering::Acquire) != gen_id
    }

    fn is_bg_cancelled(&self, gen_id: u64) -> bool {
        self.stop.load(Ordering::Acquire) || self.bg_gen.load(Ordering::Acquire) != gen_id
    }

    fn is_stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }
}

#[derive(Default)]
struct PendingWork {
    fg: Option<FgJob>,
    bg: Option<BgJob>,
    prepare: VecDeque<PrepareJob>,
    api_prepare: VecDeque<ApiPrepareJob>,
    saved: VecDeque<SetSavedCmd>,
    query: Option<QuerySavedCmd>,
    unload_requested: bool,
    unload_gpu_requested: bool,
}

impl PendingWork {
    fn push(&mut self, cmd: WorkerCmd, tx: &Sender<Internal>) {
        match cmd {
            WorkerCmd::Foreground(job) => {
                self.fg = Some(job);
                self.unload_requested = false;
                // Do not clear `unload_gpu_requested`: another subsystem may be
                // waiting in `GpuArbiter::acquire` for `Stems` to evict VRAM,
                // and this foreground job may hit disk cache, run on CPU, or
                // cancel before touching `GpuArbiter`.
            }
            WorkerCmd::Background(job) => {
                self.bg = Some(job);
            }
            WorkerCmd::PrepareTrack(job) => {
                if !self.prepare.iter().any(|p| p.track == job.track) {
                    self.prepare.push_back(job);
                }
            }
            WorkerCmd::ApiPrepare(job) => {
                let mut kept = VecDeque::with_capacity(self.api_prepare.len() + 1);
                for old in self.api_prepare.drain(..) {
                    if old.track == job.track {
                        old.cancel.store(true, Ordering::Release);
                        if old.cleanup_source {
                            let _ = std::fs::remove_file(&old.source_path);
                        }
                        let _ = tx.send(Internal::Karaoke(Msg::ApiPrepareCancelled {
                            job_id: old.job_id,
                            track: old.track,
                        }));
                    } else {
                        kept.push_back(old);
                    }
                }
                kept.push_back(job);
                self.api_prepare = kept;
            }
            WorkerCmd::ApiCancel(track) => {
                let mut kept = VecDeque::with_capacity(self.api_prepare.len());
                for j in self.api_prepare.drain(..) {
                    if j.track == track {
                        j.cancel.store(true, Ordering::Release);
                        if j.cleanup_source {
                            let _ = std::fs::remove_file(&j.source_path);
                        }
                        let _ = tx.send(Internal::Karaoke(Msg::ApiPrepareCancelled {
                            job_id: j.job_id,
                            track: j.track,
                        }));
                    } else {
                        kept.push_back(j);
                    }
                }
                self.api_prepare = kept;
            }
            WorkerCmd::SetSaved(cmd) => {
                self.saved.push_back(cmd);
            }
            WorkerCmd::QuerySaved(q) => {
                self.query = Some(q);
            }
            WorkerCmd::Unload => {
                // Explicit user unload clears pending background work so the
                // model is not immediately reloaded right after unloading.
                self.bg = None;
                self.prepare.clear();
                for j in self.api_prepare.drain(..) {
                    j.cancel.store(true, Ordering::Release);
                    if j.cleanup_source {
                        let _ = std::fs::remove_file(&j.source_path);
                    }
                    let _ = tx.send(Internal::Karaoke(Msg::ApiPrepareCancelled {
                        job_id: j.job_id,
                        track: j.track,
                    }));
                }
                self.unload_requested = true;
            }
            WorkerCmd::UnloadGpu => {
                self.unload_gpu_requested = true;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn stem_worker_loop(
    rx: Receiver<WorkerCmd>,
    cache: StemCache,
    catalog: Catalog,
    tx: Sender<Internal>,
    fg_gen: Arc<AtomicU64>,
    bg_gen: Arc<AtomicU64>,
    fg_save_flag: Arc<AtomicBool>,
    live_pos_ms: Arc<AtomicU64>,
    gpu_evict_requested: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
) {
    struct UnregisterStemsGpu;
    impl Drop for UnregisterStemsGpu {
        fn drop(&mut self) {
            gpu_arbiter().unregister(GpuOwner::Stems);
            crate::release_thread_memory();
        }
    }
    let _gpu_guard = UnregisterStemsGpu;
    // Keep background prefetch & prepare jobs below UI priority; foreground
    // user-initiated Karaoke temporarily restores normal priority below.
    crate::quiet::lower_priority();

    let separator = StemSeparator::new(catalog.clone());
    let mut env = WorkerEnv {
        cache,
        catalog,
        separator,
        fp_cache: FingerprintCache::default(),
        tx,
        fg_gen,
        bg_gen,
        fg_save_flag,
        live_pos_ms,
        gpu_evict_requested,
        stop,
        last_reported_model: Arc::new(Mutex::new(None)),
    };

    let mut pending = PendingWork::default();
    let mut last_job_finished: Option<Instant> = None;

    loop {
        if env.is_stopped() {
            env.unload_model(false);
            return;
        }
        while let Ok(cmd) = rx.try_recv() {
            pending.push(cmd, &env.tx);
        }

        if pending.unload_requested {
            pending.unload_requested = false;
            pending.unload_gpu_requested = false;
            last_job_finished = None;
            env.unload_model(true);
            continue;
        }

        if pending.unload_gpu_requested || env.take_gpu_evict_requested() {
            pending.unload_gpu_requested = false;
            if env.holds_gpu_residency() {
                last_job_finished = None;
                env.unload_model(false);
            } else {
                gpu_arbiter().mark_unloaded(GpuOwner::Stems);
            }
            continue;
        }

        if let Some(q) = pending.query.take() {
            handle_query_saved(&mut env, q);
            continue;
        }

        if let Some(s) = pending.saved.pop_front() {
            if let Some(prep) = handle_set_saved(&mut env, s)
                && !pending.prepare.iter().any(|p| p.track == prep.track)
            {
                pending.prepare.push_front(prep);
            }
            continue;
        }

        if let Some(job) = pending.fg.take() {
            let gen_id = job.gen_id;
            let entry_id = job.entry_id;
            let locale = job.locale;
            crate::quiet::restore_normal_priority();
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_foreground_job(&mut env, job);
            }));
            crate::quiet::lower_priority();
            if res.is_err() {
                log::error!("stems: foreground separation panicked for entry {entry_id}");
                env.unload_model(true);
                let _ = env.tx.send(Internal::Karaoke(Msg::Failed {
                    gen_id,
                    entry_id,
                    message: karaoke_in(locale).err_failed.to_owned(),
                }));
            } else {
                env.report_model_if_changed(false);
                crate::release_thread_memory();
            }
            last_job_finished = env.separator.loaded_model().map(|_| Instant::now());
            continue;
        }

        if let Some(job) = pending.api_prepare.pop_front() {
            let job_id = job.job_id;
            let track = job.track;
            let locale = job.locale;
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_api_prepare_job(&mut env, job);
            }));
            if res.is_err() {
                log::error!("stems: Mesh API prepare panicked for track {track}");
                env.unload_model(true);
                let _ = env.tx.send(Internal::Karaoke(Msg::ApiPrepareFailed {
                    job_id,
                    track,
                    message: karaoke_in(locale).err_failed.to_owned(),
                }));
            } else {
                env.report_model_if_changed(false);
                crate::release_thread_memory();
            }
            last_job_finished = env.separator.loaded_model().map(|_| Instant::now());
            continue;
        }

        if let Some(job) = pending.prepare.pop_front() {
            let title = job.title.clone();
            let locale = job.locale;
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_prepare_job(&mut env, job);
            }));
            if res.is_err() {
                log::error!("stems: prepare separation panicked for {title}");
                env.unload_model(true);
                let _ = env.tx.send(Internal::Karaoke(Msg::PrepareFailed {
                    title,
                    message: karaoke_in(locale).err_failed.to_owned(),
                }));
            } else {
                env.report_model_if_changed(false);
                crate::release_thread_memory();
            }
            last_job_finished = env.separator.loaded_model().map(|_| Instant::now());
            continue;
        }

        if let Some(job) = pending.bg.take() {
            let gen_id = job.gen_id;
            let entry_id = job.entry_id;
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_background_job(&mut env, job);
            }));
            if res.is_err() {
                log::error!("stems: background prefetch panicked for entry {entry_id}");
                env.unload_model(true);
                let _ = env
                    .tx
                    .send(Internal::Karaoke(Msg::PrefetchEnded { gen_id, entry_id }));
            } else {
                env.report_model_if_changed(false);
                crate::release_thread_memory();
            }
            last_job_finished = env.separator.loaded_model().map(|_| Instant::now());
            continue;
        }

        // Queue is empty: auto-unload warm model after 25 s of idle time.
        if env.separator.loaded_model().is_some() {
            let remaining = last_job_finished
                .map_or(Duration::ZERO, |t| MODEL_IDLE_UNLOAD.saturating_sub(t.elapsed()));
            if remaining.is_zero() {
                log::info!(
                    "stems: auto-unloading idle vocal separator after {}s",
                    MODEL_IDLE_UNLOAD.as_secs()
                );
                last_job_finished = None;
                env.unload_model(false);
                continue;
            }
            match rx.recv_timeout(remaining) {
                Ok(cmd) => pending.push(cmd, &env.tx),
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    env.unload_model(false);
                    return;
                }
            }
        } else {
            match rx.recv() {
                Ok(cmd) => pending.push(cmd, &env.tx),
                Err(_) => return,
            }
        }
    }
}

fn handle_query_saved(env: &mut WorkerEnv, q: QuerySavedCmd) {
    let Some(fp) = env.fp_cache.get_or_compute(&q.source_path) else {
        return;
    };
    let key = StemCache::cache_key(&q.track_key, &fp);
    let saved = env.cache.is_saved(&key);
    let stats = env.cache.stats();
    let _ = env.tx.send(Internal::Karaoke(Msg::SavedUpdated {
        entry_id: Some(q.entry_id),
        track: q.track,
        track_key: q.track_key,
        source_path: q.source_path,
        key: Some(key),
        saved,
        cached: None,
        stats,
        toast: None,
    }));
}

/// Handles `WorkerCmd::SetSaved`. Returns `Some(PrepareJob)` when `saved == true`
/// and the track is not yet cached so the caller separates & saves it.
fn handle_set_saved(env: &mut WorkerEnv, cmd: SetSavedCmd) -> Option<PrepareJob> {
    let key = match cmd.known_key {
        Some(k) => k,
        None => {
            let Some(fp) = env.fp_cache.get_or_compute(&cmd.source_path) else {
                if cmd.saved && cmd.emit_toast {
                    let _ = env.tx.send(Internal::Karaoke(Msg::PrepareFailed {
                        title: cmd.title,
                        message: karaoke_in(cmd.locale).status_unavailable.to_owned(),
                    }));
                }
                return None;
            };
            StemCache::cache_key(&cmd.track_key, &fp)
        }
    };

    if !cmd.saved {
        if let Err(e) = env.cache.set_saved(&key, false) {
            log::warn!("stems: failed to unsave {key}: {e}");
        }
        if let Err(e) = env.cache.enforce_budget(cmd.opts.budget_bytes) {
            log::warn!("stems: budget enforcement after unsave failed: {e}");
        }
        let stats = env.cache.stats();
        let _ = env.tx.send(Internal::Karaoke(Msg::SavedUpdated {
            entry_id: cmd.entry_id,
            track: cmd.track,
            track_key: cmd.track_key,
            source_path: cmd.source_path,
            key: Some(key),
            saved: false,
            cached: None,
            stats,
            toast: None,
        }));
        return None;
    }

    // `saved == true`: check if already cached on disk.
    let existing = env.cache.lookup(&key, cmd.opts.pref).or_else(|| {
        cmd.prefer_existing
            .then(|| env.cache.lookup(&key, StemModelPref::Auto))
            .flatten()
    });
    if let Some(mut hit) = existing {
        if let Err(e) = env.cache.set_saved(&hit.key, true) {
            log::warn!("stems: failed to save {}: {e}", hit.key);
            if cmd.emit_toast {
                let _ = env.tx.send(Internal::Karaoke(Msg::PrepareFailed {
                    title: cmd.title,
                    message: karaoke_in(cmd.locale).err_failed.to_owned(),
                }));
            }
            return None;
        }
        hit.saved = true;
        let stats = env.cache.stats();
        let toast = cmd
            .emit_toast
            .then(|| karaoke_in(cmd.locale).saved_karaoke.to_owned());
        let _ = env.tx.send(Internal::Karaoke(Msg::SavedUpdated {
            entry_id: cmd.entry_id,
            track: cmd.track,
            track_key: cmd.track_key,
            source_path: cmd.source_path,
            key: Some(hit.key.clone()),
            saved: true,
            cached: Some(hit),
            stats,
            toast,
        }));
        return None;
    }

    // Cache miss on `KaraokeSetSaved(true)`: queue background separation + save.
    Some(PrepareJob {
        track: cmd.track,
        track_key: cmd.track_key,
        title: cmd.title,
        source_path: cmd.source_path,
        opts: cmd.opts,
        offline: cmd.offline,
        available: cmd.available,
        locale: cmd.locale,
    })
}

fn run_foreground_job(env: &mut WorkerEnv, job: FgJob) {
    let gen_id = job.gen_id;
    let entry_id = job.entry_id;
    if env.is_fg_cancelled(gen_id) {
        return;
    }

    let Some(fingerprint) = env.fp_cache.get_or_compute(&job.source_path) else {
        let _ = env
            .tx
            .send(Internal::Karaoke(Msg::Unavailable { gen_id, entry_id }));
        return;
    };
    let key = StemCache::cache_key(&job.track_key, &fingerprint);

    // 1. Atomic off-thread disk cache lookup + pin (works even when RUNTIME_AVAILABLE is false).
    if let Some((mut hit, pin)) = env.cache.lookup_pinned(&key, job.opts.pref) {
        if env.is_fg_cancelled(gen_id) {
            drop(pin);
            return;
        }
        let want_save = job.save_after || env.fg_save_flag.load(Ordering::Acquire);
        if want_save
            && !hit.saved
            && let Ok(true) = env.cache.set_saved(&hit.key, true)
        {
            hit.saved = true;
        }
        let stats = env.cache.stats();
        let _ = env.tx.send(Internal::Karaoke(Msg::CachedHit {
            gen_id,
            entry_id,
            track_key: job.track_key,
            source_path: job.source_path,
            cached: hit,
            pin,
            stats,
        }));
        return;
    }

    if !job.available {
        let _ = env
            .tx
            .send(Internal::Karaoke(Msg::Unavailable { gen_id, entry_id }));
        return;
    }

    // 2. Foreground cache miss -> progressive 2-second streaming separation.
    let fg_gen = Arc::clone(&env.fg_gen);
    let stop = Arc::clone(&env.stop);
    let is_cancelled = || -> bool {
        stop.load(Ordering::Acquire) || fg_gen.load(Ordering::Acquire) != gen_id
    };
    let cancelled_ref: &dyn Fn() -> bool = &is_cancelled;

    let Some(heavy_turn) = env.acquire_heavy_foreground("karaoke", cancelled_ref) else {
        return;
    };
    if job.opts.device != Device::Gpu && env.holds_gpu_residency() {
        env.unload_model(false);
    }

    let started = Instant::now();
    let tx_dl = env.tx.clone();
    if let Err(err) = ensure_models_for_job(
        &env.catalog,
        job.opts,
        job.offline,
        false,
        cancelled_ref,
        &mut |p| {
            let _ = tx_dl.send(Internal::Karaoke(Msg::DownloadProgress {
                gen_id,
                entry_id,
                progress: p,
            }));
        },
    ) {
        drop(heavy_turn);
        send_fg_error(&env.tx, gen_id, entry_id, job.offline, job.locale, job.track, err);
        return;
    }

    let mut gpu_lease = if job.opts.device == Device::Gpu {
        let Some(lease) = gpu_arbiter().acquire(GpuOwner::Stems, cancelled_ref) else {
            drop(heavy_turn);
            return;
        };
        Some(lease)
    } else {
        None
    };

    let model_hint = initial_planned_model(
        env.separator.loaded_model(),
        job.opts.pref,
        job.opts.device,
        &env.catalog,
    );
    let _ = env.tx.send(Internal::Karaoke(Msg::Progress {
        gen_id,
        entry_id,
        progress: 0.0,
        model: model_hint,
    }));

    let stems_slot: Arc<Mutex<Option<Arc<ProgressiveStems>>>> = Arc::new(Mutex::new(None));
    let slot_for_prio = Arc::clone(&stems_slot);
    let slot_for_chunk = Arc::clone(&stems_slot);
    let slot_for_reset = Arc::clone(&stems_slot);
    let slot_for_prog = Arc::clone(&stems_slot);

    let tx_chunk = env.tx.clone();
    let tx_reset = env.tx.clone();
    let tx_prog = env.tx.clone();
    let reported_for_chunk = Arc::clone(&env.last_reported_model);
    let live_pos_for_reset = Arc::clone(&env.live_pos_ms);
    let key_for_chunk = key.clone();
    let spill_dir = env.cache.spill_dir();
    let spill_dir_for_chunk = spill_dir.clone();
    let mut last_emit = Instant::now() - PROGRESS_EVERY;
    let gpu_pace = job.opts.device == Device::Gpu;

    let mut next_priority = move || -> Option<usize> {
        slot_for_prio
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(|s| s.take_priority_chunk())
    };

    let mut on_reset = move |next_model: StemModelUsed,
                             _next_dev: Device,
                             _fb: Option<FallbackReason>|
          -> Option<f64> {
        if let Some(old) = slot_for_reset
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            old.cancel();
        }
        let _ = tx_reset.send(Internal::Karaoke(Msg::ProgressiveReset {
            gen_id,
            entry_id,
            model: from_align_model(next_model),
        }));
        let ms = live_pos_for_reset.load(Ordering::Acquire);
        Some(ms as f64 / 1000.0)
    };

    let mut on_chunk = move |chunk: ProgressiveChunk| {
        if cancelled_ref() {
            if let Some(s) = slot_for_chunk
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
            {
                s.cancel();
            }
            return;
        }
        let frac = (chunk.completed_chunks as f32 / chunk.total_chunks.max(1) as f32)
            .clamp(0.01, 0.99);
        let mut guard = slot_for_chunk.lock().unwrap_or_else(|e| e.into_inner());
        let is_first = chunk.completed_chunks <= 1 || guard.is_none();
        if is_first {
            if let Some(old) = guard.take() {
                old.cancel();
            }
            let stems = if let Some((mix_l, mix_r)) = chunk.mix_ram {
                let s = ProgressiveStems::new_with_mix(
                    chunk.sample_rate,
                    chunk.total_frames,
                    chunk.chunk_frames,
                    mix_l,
                    mix_r,
                );
                s.push_vocal_chunk(chunk.chunk_idx, chunk.start_frame, chunk.voc_l, chunk.voc_r);
                s
            } else {
                let _ = std::fs::create_dir_all(&spill_dir_for_chunk);
                let seq = PROG_SPILL_SEQ.fetch_add(1, Ordering::Relaxed);
                let spill_path = spill_dir_for_chunk
                    .join(format!("prog_spill_{}_{seq}.pcm", std::process::id()));
                let s = ProgressiveStems::new_spilled(
                    chunk.sample_rate,
                    chunk.total_frames,
                    chunk.chunk_frames,
                    spill_path,
                    SPILLED_MAX_RESIDENT_CHUNKS,
                )
                .unwrap_or_else(|e| {
                    log::warn!("stems: progressive spill init failed ({e}), using RAM buffer");
                    ProgressiveStems::new(chunk.sample_rate, chunk.total_frames, chunk.chunk_frames)
                });
                s.push_chunk(
                    chunk.chunk_idx,
                    chunk.start_frame,
                    chunk.inst_l.unwrap_or_default(),
                    chunk.inst_r.unwrap_or_default(),
                    chunk.voc_l,
                    chunk.voc_r,
                );
                s
            };
            *guard = Some(Arc::clone(&stems));
            drop(guard);

            report_model_state(
                &tx_chunk,
                &reported_for_chunk,
                Some((chunk.model_used, chunk.device)),
                false,
            );
            let _ = tx_chunk.send(Internal::Karaoke(Msg::ProgressiveReady {
                gen_id,
                entry_id,
                key: key_for_chunk.clone(),
                stems,
                model: from_align_model(chunk.model_used),
                fallback: chunk.fallback.map(from_align_fallback),
                streaming_progress: frac,
            }));
        } else if let Some(stems) = guard.as_ref() {
            if let (Some(inst_l), Some(inst_r)) = (chunk.inst_l, chunk.inst_r) {
                stems.push_chunk(
                    chunk.chunk_idx,
                    chunk.start_frame,
                    inst_l,
                    inst_r,
                    chunk.voc_l,
                    chunk.voc_r,
                );
            } else {
                stems.push_vocal_chunk(
                    chunk.chunk_idx,
                    chunk.start_frame,
                    chunk.voc_l,
                    chunk.voc_r,
                );
            }
            drop(guard);
            let _ = tx_chunk.send(Internal::Karaoke(Msg::StreamingProgress {
                gen_id,
                entry_id,
                progress: frac,
            }));
        }
    };

    let mut progress = move |p: f32| -> bool {
        let stream_cancelled = slot_for_prog
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|s| s.is_cancelled());
        if cancelled_ref() || stream_cancelled {
            return false;
        }
        let has_stream = slot_for_prog
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some();
        if !has_stream && (p <= 0.0 || p >= 1.0 || last_emit.elapsed() >= PROGRESS_EVERY) {
            last_emit = Instant::now();
            let _ = tx_prog.send(Internal::Karaoke(Msg::Progress {
                gen_id,
                entry_id,
                progress: p.clamp(0.0, 1.0),
                model: model_hint,
            }));
        }
        if gpu_pace && p > 0.05 && p < 0.85 {
            // Brief inter-chunk yield so DirectML never starves the desktop compositor.
            std::thread::sleep(Duration::from_millis(5));
        }
        !cancelled_ref()
    };

    let sep_res = env.separator.separate_progressive(
        &job.source_path,
        &fingerprint,
        job.start_pos_s,
        &spill_dir,
        job.opts,
        ProgressiveHooks {
            next_priority: &mut next_priority,
            on_chunk: &mut on_chunk,
            on_reset: &mut on_reset,
            progress: &mut progress,
        },
    );

    if env
        .separator
        .loaded_model()
        .is_none_or(|(_, d)| d != Device::Gpu)
        && let Some(lease) = gpu_lease.take()
    {
        lease.release_unloaded();
    } else {
        drop(gpu_lease.take());
    }

    let summary = match sep_res {
        Ok(out) => {
            if let Some(stems) = stems_slot.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                stems.mark_finished();
            }
            out
        }
        Err(AlignError::Stopped) => {
            if let Some(stems) = stems_slot.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                stems.cancel();
            }
            drop(heavy_turn);
            return;
        }
        Err(err) => {
            if let Some(stems) = stems_slot.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                stems.mark_failed(err.to_string());
            }
            drop(heavy_turn);
            send_fg_error(&env.tx, gen_id, entry_id, job.offline, job.locale, job.track, err);
            return;
        }
    };

    let Some(final_stems) = stems_slot.lock().unwrap_or_else(|e| e.into_inner()).clone() else {
        drop(heavy_turn);
        send_fg_error(
            &env.tx,
            gen_id,
            entry_id,
            job.offline,
            job.locale,
            job.track,
            AlignError::Audio("separation produced no chunks".into()),
        );
        return;
    };

    if cancelled_ref() {
        final_stems.cancel();
        drop(heavy_turn);
        return;
    }

    let _ = env.tx.send(Internal::Karaoke(Msg::StreamingProgress {
        gen_id,
        entry_id,
        progress: 0.99,
    }));

    let store_res = env.cache.store_progressive_pinned(
        &key,
        summary.sample_rate,
        summary.total_chunks,
        summary.provenance,
        job.opts,
        &mut |idx, want_inst, out_l, out_r| {
            final_stems
                .read_chunk_for_encode(idx, want_inst, out_l, out_r)
                .map_err(AlignError::from)
        },
        &mut |_f| !cancelled_ref(),
    );
    drop(heavy_turn);

    match store_res {
        Ok((mut cached, pin)) => {
            if cancelled_ref() {
                drop(pin);
                return;
            }
            let want_save = job.save_after || env.fg_save_flag.load(Ordering::Acquire);
            if want_save
                && !cached.saved
                && let Ok(true) = env.cache.set_saved(&cached.key, true)
            {
                cached.saved = true;
            }
            let stats = env.cache.stats();
            log::info!(
                "stems: separated & cached track {} via {:?} ({:?}) in {:.1}s (saved={})",
                job.track,
                cached.model_used,
                cached.device,
                started.elapsed().as_secs_f32(),
                cached.saved
            );
            let _ = env.tx.send(Internal::Karaoke(Msg::StemsCached {
                gen_id,
                entry_id,
                track_key: job.track_key,
                source_path: job.source_path,
                cached,
                pin,
                stats,
            }));
        }
        Err(err) => {
            send_fg_error(&env.tx, gen_id, entry_id, job.offline, job.locale, job.track, err);
        }
    }
}

fn run_background_job(env: &mut WorkerEnv, job: BgJob) {
    let gen_id = job.gen_id;
    let entry_id = job.entry_id;
    if env.is_bg_cancelled(gen_id) {
        let _ = env
            .tx
            .send(Internal::Karaoke(Msg::PrefetchEnded { gen_id, entry_id }));
        return;
    }

    let Some(fingerprint) = env.fp_cache.get_or_compute(&job.source_path) else {
        let _ = env
            .tx
            .send(Internal::Karaoke(Msg::PrefetchEnded { gen_id, entry_id }));
        return;
    };
    let key = StemCache::cache_key(&job.track_key, &fingerprint);

    if let Some((hit, pin)) = env.cache.lookup_pinned(&key, job.opts.pref) {
        if env.is_bg_cancelled(gen_id) {
            drop(pin);
            let _ = env
                .tx
                .send(Internal::Karaoke(Msg::PrefetchEnded { gen_id, entry_id }));
            return;
        }
        let stats = env.cache.stats();
        let _ = env.tx.send(Internal::Karaoke(Msg::PrefetchReady {
            gen_id,
            entry_id,
            track_key: job.track_key,
            source_path: job.source_path,
            cached: hit,
            pin,
            stats,
        }));
        return;
    }

    if job.cache_only {
        let _ = env
            .tx
            .send(Internal::Karaoke(Msg::PrefetchEnded { gen_id, entry_id }));
        return;
    }

    let bg_gen = Arc::clone(&env.bg_gen);
    let stop = Arc::clone(&env.stop);
    let cancelled = move || -> bool {
        stop.load(Ordering::Acquire) || bg_gen.load(Ordering::Acquire) != gen_id
    };

    let heavy_turn = loop {
        if cancelled() || crate::quiet::busy() {
            let _ = env
                .tx
                .send(Internal::Karaoke(Msg::PrefetchEnded { gen_id, entry_id }));
            return;
        }
        if let Some(turn) = crate::quiet::heavy().try_acquire("karaoke prefetch") {
            break turn;
        }
        if env.holds_gpu_residency()
            && (crate::quiet::heavy().holder().is_some() || env.take_gpu_evict_requested())
        {
            log::info!(
                "stems: unloading resident GPU model while prefetch waits for heavy turn"
            );
            env.unload_model(false);
        }
        std::thread::sleep(Duration::from_millis(250));
    };
    if job.opts.device != Device::Gpu && env.holds_gpu_residency() {
        env.unload_model(false);
    }

    let started = Instant::now();
    if let Err(err) = ensure_models_for_job(
        &env.catalog,
        job.opts,
        job.offline,
        job.allow_bg_download,
        &cancelled,
        &mut |_| {},
    ) {
        heavy_turn.release(Duration::ZERO);
        log::debug!("stems: background prefetch for {} skipped: {err}", job.track);
        let _ = env
            .tx
            .send(Internal::Karaoke(Msg::PrefetchEnded { gen_id, entry_id }));
        return;
    }

    let mut gpu_lease = if job.opts.device == Device::Gpu {
        let cancel_or_busy = || cancelled() || crate::quiet::busy();
        let Some(lease) = gpu_arbiter().acquire(GpuOwner::Stems, &cancel_or_busy) else {
            heavy_turn.release(Duration::ZERO);
            let _ = env
                .tx
                .send(Internal::Karaoke(Msg::PrefetchEnded { gen_id, entry_id }));
            return;
        };
        Some(lease)
    } else {
        None
    };

    let gpu_pace = job.opts.device == Device::Gpu;
    let sep_res = env.separator.separate_full(
        &job.source_path,
        &fingerprint,
        job.opts,
        &mut |p| {
            if cancelled() || crate::quiet::busy() {
                return false;
            }
            if gpu_pace && p > 0.05 && p < 0.85 {
                std::thread::sleep(Duration::from_millis(15));
            }
            !cancelled() && !crate::quiet::busy()
        },
    );

    if env
        .separator
        .loaded_model()
        .is_none_or(|(_, d)| d != Device::Gpu)
        && let Some(lease) = gpu_lease.take()
    {
        lease.release_unloaded();
    } else {
        drop(gpu_lease.take());
    }

    let output = match sep_res {
        Ok(out) => out,
        Err(err) => {
            let cores = if job.opts.device == Device::Gpu { 1 } else { THREADS };
            let rest = crate::quiet::rest_for(started.elapsed(), cores).min(Duration::from_secs(15));
            heavy_turn.release(rest);
            log::debug!("stems: background prefetch for {} skipped: {err}", job.track);
            let _ = env
                .tx
                .send(Internal::Karaoke(Msg::PrefetchEnded { gen_id, entry_id }));
            return;
        }
    };

    let store_res = env.cache.store_audio_pinned(
        &key,
        &output.inst,
        &output.vocals,
        output.provenance,
        job.opts,
        &mut |_f| !cancelled() && !crate::quiet::busy(),
    );
    let cores = if job.opts.device == Device::Gpu { 1 } else { THREADS };
    let rest = crate::quiet::rest_for(started.elapsed(), cores).min(Duration::from_secs(15));
    heavy_turn.release(rest);

    match store_res {
        Ok((cached, pin)) if !cancelled() => {
            let stats = env.cache.stats();
            log::info!(
                "stems: prefetched track {} via {:?} ({:?}) in {:.1}s",
                job.track,
                cached.model_used,
                cached.device,
                started.elapsed().as_secs_f32()
            );
            let _ = env.tx.send(Internal::Karaoke(Msg::PrefetchReady {
                gen_id,
                entry_id,
                track_key: job.track_key,
                source_path: job.source_path,
                cached,
                pin,
                stats,
            }));
        }
        Ok((_, pin)) => {
            drop(pin);
            let _ = env
                .tx
                .send(Internal::Karaoke(Msg::PrefetchEnded { gen_id, entry_id }));
        }
        Err(err) => {
            log::debug!("stems: background prefetch for {} skipped: {err}", job.track);
            let _ = env
                .tx
                .send(Internal::Karaoke(Msg::PrefetchEnded { gen_id, entry_id }));
        }
    }
}

fn run_prepare_job(env: &mut WorkerEnv, job: PrepareJob) {
    if env.is_stopped() {
        return;
    }
    let Some(fingerprint) = env.fp_cache.get_or_compute(&job.source_path) else {
        let _ = env.tx.send(Internal::Karaoke(Msg::PrepareFailed {
            title: job.title,
            message: karaoke_in(job.locale).status_unavailable.to_owned(),
        }));
        return;
    };
    let key = StemCache::cache_key(&job.track_key, &fingerprint);

    if let Some(mut hit) = env.cache.lookup(&key, job.opts.pref) {
        if let Err(e) = env.cache.set_saved(&hit.key, true) {
            let _ = env.tx.send(Internal::Karaoke(Msg::PrepareFailed {
                title: job.title,
                message: format!("{}: {e}", karaoke_in(job.locale).err_failed),
            }));
            return;
        }
        hit.saved = true;
        let stats = env.cache.stats();
        let _ = env.tx.send(Internal::Karaoke(Msg::PrepareFinished {
            track: job.track,
            track_key: job.track_key,
            source_path: job.source_path,
            title: job.title,
            cached: hit,
            stats,
        }));
        return;
    }

    if !job.available {
        let _ = env.tx.send(Internal::Karaoke(Msg::PrepareFailed {
            title: job.title,
            message: karaoke_in(job.locale).status_unavailable.to_owned(),
        }));
        return;
    }

    let _ = env.tx.send(Internal::Karaoke(Msg::PrepareStarted {
        title: job.title.clone(),
    }));

    let stop = Arc::clone(&env.stop);
    let cancelled = move || stop.load(Ordering::Acquire);
    let Some(heavy_turn) = env.acquire_heavy_foreground("karaoke prepare", &cancelled) else {
        return;
    };
    if job.opts.device != Device::Gpu && env.holds_gpu_residency() {
        env.unload_model(false);
    }

    let started = Instant::now();
    if let Err(err) = ensure_models_for_job(
        &env.catalog,
        job.opts,
        job.offline,
        false,
        &cancelled,
        &mut |_| {},
    ) {
        drop(heavy_turn);
        if !matches!(err, AlignError::Stopped) {
            let _ = env.tx.send(Internal::Karaoke(Msg::PrepareFailed {
                title: job.title,
                message: format_align_error(err, job.offline, job.locale),
            }));
        }
        return;
    }

    let mut gpu_lease = if job.opts.device == Device::Gpu {
        let Some(lease) = gpu_arbiter().acquire(GpuOwner::Stems, &cancelled) else {
            drop(heavy_turn);
            return;
        };
        Some(lease)
    } else {
        None
    };

    let gpu_pace = job.opts.device == Device::Gpu;
    let sep_res = env.separator.separate_full(
        &job.source_path,
        &fingerprint,
        job.opts,
        &mut |p| {
            if cancelled() {
                return false;
            }
            if gpu_pace && p > 0.05 && p < 0.85 {
                std::thread::sleep(Duration::from_millis(10));
            }
            !cancelled()
        },
    );

    if env
        .separator
        .loaded_model()
        .is_none_or(|(_, d)| d != Device::Gpu)
        && let Some(lease) = gpu_lease.take()
    {
        lease.release_unloaded();
    } else {
        drop(gpu_lease.take());
    }

    let output = match sep_res {
        Ok(out) => out,
        Err(err) => {
            drop(heavy_turn);
            if !matches!(err, AlignError::Stopped) {
                let _ = env.tx.send(Internal::Karaoke(Msg::PrepareFailed {
                    title: job.title,
                    message: format_align_error(err, job.offline, job.locale),
                }));
            }
            return;
        }
    };

    let store_res = env.cache.store_audio(
        &key,
        &output.inst,
        &output.vocals,
        output.provenance,
        job.opts,
        &mut |_f| !cancelled(),
    );
    drop(heavy_turn);

    match store_res {
        Ok(mut cached) => {
            if let Ok(true) = env.cache.set_saved(&cached.key, true) {
                cached.saved = true;
            }
            let stats = env.cache.stats();
            log::info!(
                "stems: prepared & saved track {} via {:?} ({:?}) in {:.1}s",
                job.track,
                cached.model_used,
                cached.device,
                started.elapsed().as_secs_f32()
            );
            let _ = env.tx.send(Internal::Karaoke(Msg::PrepareFinished {
                track: job.track,
                track_key: job.track_key,
                source_path: job.source_path,
                title: job.title,
                cached,
                stats,
            }));
        }
        Err(err) => {
            if !matches!(err, AlignError::Stopped) {
                let _ = env.tx.send(Internal::Karaoke(Msg::PrepareFailed {
                    title: job.title,
                    message: format_align_error(err, job.offline, job.locale),
                }));
            }
        }
    }
}

fn run_api_prepare_job(env: &mut WorkerEnv, job: ApiPrepareJob) {
    struct Cleanup(Option<PathBuf>);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            if let Some(p) = self.0.take() {
                let _ = std::fs::remove_file(p);
            }
        }
    }
    let _cleanup = Cleanup(job.cleanup_source.then(|| job.source_path.clone()));

    if env.is_stopped() {
        return;
    }
    let Some(fingerprint) = env.fp_cache.get_or_compute(&job.source_path) else {
        let _ = env.tx.send(Internal::Karaoke(Msg::ApiPrepareFailed {
            job_id: job.job_id,
            track: job.track,
            message: karaoke_in(job.locale).status_unavailable.to_owned(),
        }));
        return;
    };
    let key = StemCache::cache_key(&job.track_key, &fingerprint);

    if let Some((hit, pin)) = env.cache.lookup_pinned(&key, job.opts.pref) {
        let stats = env.cache.stats();
        let _ = env.tx.send(Internal::Karaoke(Msg::ApiPrepareReady {
            job_id: job.job_id,
            track: job.track,
            track_key: job.track_key,
            source_path: job.source_path,
            cached: hit,
            pin: Some(pin),
            stats,
        }));
        return;
    }

    if !job.available {
        let _ = env.tx.send(Internal::Karaoke(Msg::ApiPrepareFailed {
            job_id: job.job_id,
            track: job.track,
            message: karaoke_in(job.locale).status_unavailable.to_owned(),
        }));
        return;
    }

    let stop = Arc::clone(&env.stop);
    let cancel_flag = Arc::clone(&job.cancel);
    let last_polled = Arc::clone(&job.last_polled_ms);
    let cancelled = move || {
        stop.load(Ordering::Acquire)
            || cancel_flag.load(Ordering::Acquire)
            || api_poll_stale(&last_polled)
    };
    if cancelled() {
        let _ = env.tx.send(Internal::Karaoke(Msg::ApiPrepareCancelled {
            job_id: job.job_id,
            track: job.track,
        }));
        return;
    }
    let Some(heavy_turn) = env.acquire_heavy_foreground("mesh karaoke prepare", &cancelled) else {
        if !env.is_stopped() {
            let _ = env.tx.send(Internal::Karaoke(Msg::ApiPrepareCancelled {
                job_id: job.job_id,
                track: job.track,
            }));
        }
        return;
    };
    if job.opts.device != Device::Gpu && env.holds_gpu_residency() {
        env.unload_model(false);
    }

    let model_hint = initial_planned_model(
        env.separator.loaded_model(),
        job.opts.pref,
        job.opts.device,
        &env.catalog,
    );
    let _ = env.tx.send(Internal::Karaoke(Msg::ApiPrepareProgress {
        job_id: job.job_id,
        track: job.track,
        progress: 0.01,
        model: model_hint,
    }));

    let started = Instant::now();
    let tx_dl = env.tx.clone();
    let job_id_dl = job.job_id;
    let track_dl = job.track;
    let mut last_dl_emit = Instant::now() - PROGRESS_EVERY;
    if let Err(err) = ensure_models_for_job(
        &env.catalog,
        job.opts,
        job.offline,
        false,
        &cancelled,
        &mut |p| {
            if last_dl_emit.elapsed() >= PROGRESS_EVERY {
                last_dl_emit = Instant::now();
                let _ = tx_dl.send(Internal::Karaoke(Msg::ApiPrepareProgress {
                    job_id: job_id_dl,
                    track: track_dl,
                    progress: (0.01 + p.clamp(0.0, 1.0) * 0.04).clamp(0.01, 0.05),
                    model: model_hint,
                }));
            }
        },
    ) {
        drop(heavy_turn);
        if matches!(err, AlignError::Stopped) {
            if !env.is_stopped() {
                let _ = env.tx.send(Internal::Karaoke(Msg::ApiPrepareCancelled {
                    job_id: job.job_id,
                    track: job.track,
                }));
            }
        } else {
            let _ = env.tx.send(Internal::Karaoke(Msg::ApiPrepareFailed {
                job_id: job.job_id,
                track: job.track,
                message: format_align_error(err, job.offline, job.locale),
            }));
        }
        return;
    }

    let mut gpu_lease = if job.opts.device == Device::Gpu {
        let Some(lease) = gpu_arbiter().acquire(GpuOwner::Stems, &cancelled) else {
            drop(heavy_turn);
            if !env.is_stopped() {
                let _ = env.tx.send(Internal::Karaoke(Msg::ApiPrepareCancelled {
                    job_id: job.job_id,
                    track: job.track,
                }));
            }
            return;
        };
        Some(lease)
    } else {
        None
    };

    let tx_prog = env.tx.clone();
    let job_id_prog = job.job_id;
    let track_for_prog = job.track;
    let mut last_emit = Instant::now() - PROGRESS_EVERY;
    let gpu_pace = job.opts.device == Device::Gpu;
    let sep_res = env.separator.separate_full(
        &job.source_path,
        &fingerprint,
        job.opts,
        &mut |p| {
            if cancelled() {
                return false;
            }
            if last_emit.elapsed() >= PROGRESS_EVERY {
                last_emit = Instant::now();
                let _ = tx_prog.send(Internal::Karaoke(Msg::ApiPrepareProgress {
                    job_id: job_id_prog,
                    track: track_for_prog,
                    progress: (0.05 + p.clamp(0.0, 1.0) * 0.88).clamp(0.05, 0.93),
                    model: model_hint,
                }));
            }
            if gpu_pace && p > 0.05 && p < 0.85 {
                std::thread::sleep(Duration::from_millis(8));
            }
            !cancelled()
        },
    );

    if env
        .separator
        .loaded_model()
        .is_none_or(|(_, d)| d != Device::Gpu)
        && let Some(lease) = gpu_lease.take()
    {
        lease.release_unloaded();
    } else {
        drop(gpu_lease.take());
    }

    let output = match sep_res {
        Ok(out) => out,
        Err(err) => {
            drop(heavy_turn);
            if matches!(err, AlignError::Stopped) {
                if !env.is_stopped() {
                    log::info!("stems: Mesh API prepare cancelled for track {}", job.track);
                    let _ = env.tx.send(Internal::Karaoke(Msg::ApiPrepareCancelled {
                        job_id: job.job_id,
                        track: job.track,
                    }));
                }
            } else {
                let _ = env.tx.send(Internal::Karaoke(Msg::ApiPrepareFailed {
                    job_id: job.job_id,
                    track: job.track,
                    message: format_align_error(err, job.offline, job.locale),
                }));
            }
            return;
        }
    };

    let _ = env.tx.send(Internal::Karaoke(Msg::ApiPrepareProgress {
        job_id: job.job_id,
        track: job.track,
        progress: 0.95,
        model: from_align_model(output.provenance.model_used),
    }));

    let store_res = env.cache.store_audio_pinned(
        &key,
        &output.inst,
        &output.vocals,
        output.provenance,
        job.opts,
        &mut |_f| !cancelled(),
    );
    drop(heavy_turn);

    match store_res {
        Ok((cached, pin)) => {
            let stats = env.cache.stats();
            log::info!(
                "stems: Mesh API prepared track {} via {:?} ({:?}) in {:.1}s",
                job.track,
                cached.model_used,
                cached.device,
                started.elapsed().as_secs_f32()
            );
            let _ = env.tx.send(Internal::Karaoke(Msg::ApiPrepareReady {
                job_id: job.job_id,
                track: job.track,
                track_key: job.track_key,
                source_path: job.source_path,
                cached,
                pin: Some(pin),
                stats,
            }));
        }
        Err(err) => {
            if matches!(err, AlignError::Stopped) {
                if !env.is_stopped() {
                    let _ = env.tx.send(Internal::Karaoke(Msg::ApiPrepareCancelled {
                        job_id: job.job_id,
                        track: job.track,
                    }));
                }
            } else {
                let _ = env.tx.send(Internal::Karaoke(Msg::ApiPrepareFailed {
                    job_id: job.job_id,
                    track: job.track,
                    message: format_align_error(err, job.offline, job.locale),
                }));
            }
        }
    }
}

fn ensure_models_for_job(
    catalog: &Catalog,
    opts: SeparationOptions,
    offline: bool,
    allow_bg_download: bool,
    cancelled: &dyn Fn() -> bool,
    on_progress: &mut dyn FnMut(f32),
) -> Result<(), AlignError> {
    let free_vram = card_free();
    let runtime_ready = catalog.ready(ModelId::Runtime);
    let plan_ok = astems::plan_separation(
        opts.pref,
        opts.device,
        catalog.ready(ModelId::SeparatorDeep),
        catalog.ready(ModelId::Separator),
        free_vram,
        opts.background,
    )
    .is_ok();
    if runtime_ready && plan_ok {
        return Ok(());
    }

    if offline || (opts.background && !allow_bg_download) {
        return Err(AlignError::Missing("vocal separation model"));
    }

    let mut needed = Vec::new();
    if !runtime_ready {
        needed.push(ModelId::Runtime);
    }
    if !plan_ok {
        needed.push(astems::required_model(opts.pref, opts.device, free_vram));
    }

    let total_bytes: u64 = needed
        .iter()
        .filter(|id| !catalog.ready(**id))
        .map(|id| id.spec().size())
        .sum();
    if total_bytes > 0
        && let Some(free) = crate::free_bytes(catalog.dir())
    {
        let required = total_bytes.saturating_add(DOWNLOAD_DISK_RESERVE_BYTES);
        if free < required {
            return Err(AlignError::Download(format!(
                "insufficient disk space: need {} MiB free, have {} MiB",
                required.div_ceil(1 << 20),
                free / (1 << 20)
            )));
        }
    }

    let mut before = 0u64;
    let mut last_emit = Instant::now() - PROGRESS_EVERY;
    if total_bytes > 0 {
        on_progress(0.0);
    }

    for id in needed {
        if cancelled() {
            return Err(AlignError::Stopped);
        }
        if catalog.ready(id) {
            continue;
        }
        log::info!("stems: downloading required model {id:?}");
        let res = catalog.download(id, &mut |done, size| {
            if last_emit.elapsed() >= PROGRESS_EVERY {
                last_emit = Instant::now();
                let frac = ((before + done.min(size)) as f32 / total_bytes.max(1) as f32)
                    .clamp(0.0, 1.0);
                on_progress(frac);
            }
            !cancelled()
        });
        if let Err(e) = res {
            if matches!(e, AlignError::Stopped) {
                return Err(e);
            }
            // In Auto mode, if RoFormer failed to download, fall back to downloading Kim Vocal 2.
            if id == ModelId::SeparatorDeep
                && opts.pref == StemModelPref::Auto
                && !catalog.ready(ModelId::Separator)
            {
                log::warn!("stems: RoFormer download failed ({e}), trying Kim Vocal 2");
                let kim_total = before.saturating_add(ModelId::Separator.spec().size());
                on_progress((before as f32 / kim_total.max(1) as f32).clamp(0.0, 1.0));
                catalog.download(ModelId::Separator, &mut |done, size| {
                    if last_emit.elapsed() >= PROGRESS_EVERY {
                        last_emit = Instant::now();
                        let frac = ((before + done.min(size)) as f32 / kim_total.max(1) as f32)
                            .clamp(0.0, 1.0);
                        on_progress(frac);
                    }
                    !cancelled()
                })?;
                before = kim_total;
                continue;
            }
            return Err(e);
        }
        before = before.saturating_add(id.spec().size());
        on_progress((before as f32 / total_bytes.max(1) as f32).clamp(0.0, 1.0));
    }
    Ok(())
}

fn format_align_error(err: AlignError, offline: bool, locale: Locale) -> String {
    let s = karaoke_in(locale);
    match err {
        AlignError::Missing(_) | AlignError::Download(_) => {
            if offline {
                s.err_offline_models.to_owned()
            } else {
                s.err_no_models.to_owned()
            }
        }
        other => format!("{}: {other}", s.err_failed),
    }
}

fn send_fg_error(
    tx: &Sender<Internal>,
    gen_id: u64,
    entry_id: u64,
    offline: bool,
    locale: Locale,
    track: TrackId,
    err: AlignError,
) {
    if matches!(err, AlignError::Stopped) {
        return;
    }
    log::warn!("stems: separation failed for {track}: {err}");
    let _ = tx.send(Internal::Karaoke(Msg::Failed {
        gen_id,
        entry_id,
        message: format_align_error(err, offline, locale),
    }));
}

// ---------------------------------------------------------------------------
// Worker integration
// ---------------------------------------------------------------------------

impl Worker {
    /// Startup maintenance: sweeps stale `.tmp`/`.part` staging files,
    /// dead spill files, corrupt stem cache entries, enforces the LRU budget,
    /// cleans obsolete `runtime-*` / abandoned model `.part` files, and
    /// refreshes `ViewState::karaoke` cache statistics.
    pub(crate) fn karaoke_startup(&mut self) {
        let budget = cache_budget_bytes(self.state.read().prefs.karaoke_cache_mb);
        if let Err(e) = self.karaoke.cache.enforce_budget(budget) {
            log::warn!("stems: startup cache hygiene failed: {e}");
        }
        let _ = Catalog::new(self.karaoke.models_dir.clone()).cleanup_stale();
        let stats = self.karaoke.cache.stats();
        self.karaoke.apply_stats(stats);
        self.publish_karaoke();
    }

    pub(crate) fn publish_karaoke(&mut self) {
        let view = self.karaoke.view();
        self.publish(|s| s.karaoke = view);
    }

    fn karaoke_options(&self, background: bool) -> SeparationOptions {
        let prefs = self.state.read().prefs.clone();
        SeparationOptions {
            pref: to_align_pref(prefs.karaoke_model),
            device: if prefs.lyrics_gpu {
                Device::Gpu
            } else {
                Device::Cpu
            },
            threads: THREADS,
            background,
            budget_bytes: cache_budget_bytes(prefs.karaoke_cache_mb),
            ..SeparationOptions::default()
        }
    }

    fn karaoke_is_live_playing(&self, entry_id: u64, kind: SourceKind) -> bool {
        if kind == SourceKind::Soundcloud && self.official_player_tried == Some(entry_id) {
            return true;
        }
        if self.qualities.iter().any(|(id, q)| {
            *id == entry_id
                && (matches!(q, QualityLabel::SoundcloudPlayer)
                    || matches!(q, QualityLabel::Text(name) if name == "Soloist"))
        }) {
            return true;
        }
        if kind == SourceKind::Spotify
            && self
                .service(StreamKind::Spotify)
                .and_then(|s| s.soloist())
                .is_some_and(|st| st.ready())
        {
            return true;
        }
        false
    }

    fn karaoke_resolve_source(
        &self,
        entry_id: u64,
        track: TrackId,
        src: &Source,
        allow_wait_buffer: bool,
    ) -> TrackAudio {
        let track_key = track.to_string();
        match src.kind.service() {
            None => {
                let path = self.res.path(&src.locator);
                if path.is_file() {
                    TrackAudio::Ready { path, track_key }
                } else {
                    TrackAudio::Unavailable
                }
            }
            Some(service) => {
                if self.karaoke_is_live_playing(entry_id, src.kind) {
                    return TrackAudio::Unavailable;
                }
                let Some(svc) = self.service(service) else {
                    return TrackAudio::Unavailable;
                };
                if let Some(path) = svc.cached_file(&src.locator).filter(|p| p.is_file()) {
                    return TrackAudio::Ready { path, track_key };
                }
                let stream_cache_on = self.state.read().prefs.stream_cache_mb > 0;
                // Only services with disk stream caching (currently YouTube Music)
                // can populate `cached_file` while streaming.
                if allow_wait_buffer && stream_cache_on && service == StreamKind::Youtube {
                    TrackAudio::WaitingStream {
                        service,
                        locator: src.locator.clone(),
                        track_key,
                    }
                } else {
                    TrackAudio::Unavailable
                }
            }
        }
    }

    fn karaoke_resolve_track(&self, track: TrackId, allow_wait_buffer: bool) -> TrackAudio {
        if let Ok(sources) = self.lib.sources_of_track(track) {
            if let Some(local) = sources
                .iter()
                .find(|s| s.kind == SourceKind::LocalFile && s.available && s.trashed_at.is_none())
            {
                return self.karaoke_resolve_source(0, track, local, allow_wait_buffer);
            }
            if let Ok(Some(twin)) = self.lib.recording_local_source(track) {
                return self.karaoke_resolve_source(0, track, &twin, allow_wait_buffer);
            }
            if let Some(stream) = sources
                .iter()
                .find(|s| s.trashed_at.is_none() && s.kind.service().is_some())
            {
                return self.karaoke_resolve_source(0, track, stream, allow_wait_buffer);
            }
        }
        TrackAudio::Unavailable
    }

    fn karaoke_resolve_playing(&mut self, e: Entry) -> TrackAudio {
        if let Some((src_id, kind)) = self.playing_source {
            if let Ok(Some(src)) = self.lib.get_source(src_id) {
                return self.karaoke_resolve_source(e.id, e.track, &src, true);
            }
            if kind == SourceKind::LocalFile
                && let Some(src) = self.connect_source(e.track, &[])
            {
                return self.karaoke_resolve_source(e.id, e.track, &src, true);
            }
        }
        self.karaoke_resolve_track(e.track, true)
    }

    fn karaoke_track_title(&self, track: TrackId) -> String {
        self.lib
            .get_track(track)
            .ok()
            .flatten()
            .map(|t| t.title)
            .unwrap_or_default()
    }

    fn karaoke_pin_settle_grace(&self, include_crossfade: bool) -> Duration {
        let xfade = if include_crossfade {
            let s = self.state.read().prefs.crossfade_s;
            if s.is_finite() && s > 0.0 {
                Duration::from_secs_f32(s.min(15.0))
            } else {
                Duration::ZERO
            }
        } else {
            Duration::ZERO
        };
        PIN_RETIRE_GRACE.saturating_add(xfade)
    }

    fn karaoke_retire_all_pins(&mut self, grace: Duration) {
        let drained: Vec<PinGuard> = self
            .karaoke
            .pins
            .drain()
            .map(|(_, entry)| entry._pin)
            .collect();
        for pin in drained {
            self.karaoke.retire_pin(pin, grace);
        }
    }

    /// Retains pins ONLY for the currently playing entry and the preloaded
    /// next entry, retiring removed pins briefly so any in-flight async
    /// detach / crossfade tail finishes closing open handles before eviction.
    fn karaoke_prune_pins(&mut self) {
        let playing = self.playing.map(|e| e.id);
        let next = self.playback.next_id();
        let grace = self.karaoke_pin_settle_grace(true);
        let drop_ids: Vec<u64> = self
            .karaoke
            .pins
            .keys()
            .copied()
            .filter(|&id| Some(id) != playing && Some(id) != next)
            .collect();
        for id in drop_ids {
            if let Some(entry) = self.karaoke.pins.remove(&id) {
                self.karaoke.retire_pin(entry._pin, grace);
            }
        }
        self.karaoke.sweep_expired_retiring_pins();
    }

    /// Called by [`Worker::request_from`] to attach already-verified cached stems
    /// directly onto a [`PlayRequest`] so tracks (including gapless `next` items
    /// and device-switch restarts) open directly in dual-stem mode without ever
    /// calling `fingerprint_file` on the main runtime loop.
    pub(crate) fn karaoke_stems_for_request(&mut self, e: Entry, src: &Source) -> Option<PlayStems> {
        if !self.karaoke.active {
            return None;
        }
        let allowed = self.karaoke.scope == v::KaraokeScope::Session
            || self.playing.is_some_and(|p| p.id == e.id);
        if !allowed {
            return None;
        }
        let TrackAudio::Ready { path, track_key } =
            self.karaoke_resolve_source(e.id, e.track, src, false)
        else {
            return None;
        };
        let pref = to_align_pref(self.state.read().prefs.karaoke_model);
        let (hit, pin) = self
            .karaoke
            .lookup_known_pinned(&track_key, &path, pref)?;
        let stems = PlayStems::new(hit.inst_path, hit.vocals_path);
        self.karaoke.pins.insert(
            e.id,
            PinnedEntry {
                _pin: pin,
                key: hit.key,
                model: from_align_model(hit.model_used),
                fallback: hit.fallback.map(from_align_fallback),
                saved: hit.saved,
            },
        );
        Some(stems)
    }

    /// `Command::KaraokeToggle`: flips karaoke mode on/off for this session.
    ///
    /// Strictly non-blocking on the main worker loop (<1 ms): dispatches the
    /// active file path directly to `nikgob-stems` without hashing or reading
    /// cache metadata on this thread.
    pub(crate) fn karaoke_toggle(&mut self) {
        if self.karaoke.active {
            self.karaoke_off();
            return;
        }
        self.karaoke.active = true;
        self.karaoke.solo_vocal = false;
        self.karaoke.vocal_level = self.karaoke.target_vocal.clamp(0.0, 1.0);
        self.karaoke.streaming_progress = None;
        self.playback.set_vocal_solo(false);
        self.playback.set_vocal_level(self.karaoke.vocal_level);
        self.karaoke_activate_current();
        self.publish_karaoke();
    }

    /// `Command::KaraokeSetVocal(v)`: updates real-time vocal level (`0.0..=1.0`),
    /// exiting vocal-solo mode cleanly and remembering the target for this session.
    pub(crate) fn karaoke_set_vocal(&mut self, level: f32) {
        if !level.is_finite() {
            return;
        }
        let level = level.clamp(0.0, 1.0);
        let exited_solo = self.karaoke.solo_vocal;
        self.karaoke.solo_vocal = false;
        self.karaoke.vocal_level = level;
        if self.karaoke.active {
            self.karaoke.target_vocal = level;
        }
        if exited_solo {
            self.playback.set_vocal_solo(false);
        }
        self.playback.set_vocal_level(level);
        self.publish_karaoke();
    }

    /// `Command::KaraokeSetSolo(solo)`: enables or disables «Чисто вокал»
    /// (acapella) mode for this session.
    pub(crate) fn karaoke_set_solo(&mut self, solo: bool) {
        if !solo && !self.karaoke.active {
            if self.karaoke.solo_vocal {
                self.karaoke.solo_vocal = false;
                self.playback.set_vocal_solo(false);
                self.publish_karaoke();
            }
            return;
        }
        if solo && !self.karaoke.active {
            self.karaoke.active = true;
            self.karaoke.vocal_level = self.karaoke.target_vocal.clamp(0.0, 1.0);
            self.karaoke.solo_vocal = true;
            self.karaoke.streaming_progress = None;
            self.playback.set_vocal_level(self.karaoke.vocal_level);
            self.playback.set_vocal_solo(true);
            self.karaoke_activate_current();
            self.publish_karaoke();
            return;
        }
        if self.karaoke.solo_vocal == solo {
            return;
        }
        self.karaoke.solo_vocal = solo;
        self.playback.set_vocal_solo(solo);
        self.publish_karaoke();
    }

    /// `Command::KaraokeSetScope(scope)`: switches between `Session` and
    /// `SingleTrack` karaoke persistence for this session.
    pub(crate) fn karaoke_set_scope(&mut self, scope: v::KaraokeScope) {
        if self.karaoke.scope == scope {
            return;
        }
        self.karaoke.scope = scope;
        match scope {
            v::KaraokeScope::SingleTrack => {
                self.karaoke.bump_bg();
                self.karaoke.prefetch_in_flight = None;
                self.karaoke.next = v::KaraokeNext::None;
                self.playback.clear_next_stems();
                let playing = self.playing.map(|e| e.id);
                self.karaoke.pins.retain(|&id, _| Some(id) == playing);
            }
            v::KaraokeScope::Session => {
                if self.karaoke.active
                    && matches!(self.karaoke.phase, v::KaraokePhase::Ready { .. })
                    && self.karaoke.streaming_progress.is_none()
                {
                    self.karaoke_sync_next();
                }
            }
        }
        self.publish_karaoke();
    }

    /// `Command::KaraokeOff`: disables karaoke, restores full vocals (`1.0`),
    /// exits vocal solo, detaches stems, cancels in-flight work, and drops pins.
    pub(crate) fn karaoke_off(&mut self) {
        self.karaoke.bump_fg();
        self.karaoke.bump_bg();
        self.karaoke.fg_job = None;
        self.karaoke.cancel_active_progressive();
        self.karaoke.fg_save_flag.store(false, Ordering::Release);
        self.karaoke.save_when_ready_entry = None;
        self.karaoke.active = false;
        self.karaoke.vocal_level = 1.0;
        self.karaoke.solo_vocal = false;
        self.karaoke.phase = v::KaraokePhase::Idle;
        self.karaoke.next = v::KaraokeNext::None;
        self.karaoke.active_entry = None;
        self.karaoke.waiting_buffer = None;
        self.karaoke.prefetch_in_flight = None;

        self.playback.set_vocal_solo(false);
        self.playback.set_vocal_level(1.0);
        if let Some(attached) = self.karaoke.attached_entry.take() {
            self.playback.detach_stems(attached);
        } else if let Some(e) = self.playing {
            self.playback.detach_stems(e.id);
        }
        self.playback.clear_next_stems();
        self.karaoke_retire_all_pins(PIN_RETIRE_GRACE);
        self.karaoke_prune_if_cache_off();
        self.publish_karaoke();
    }

    /// `Command::KaraokeRetryCurrent`: retries vocal separation for the
    /// currently playing track without turning karaoke off first.
    pub(crate) fn karaoke_retry_current(&mut self) {
        if !self.karaoke.available {
            return;
        }
        self.karaoke.bump_fg();
        self.karaoke.fg_job = None;
        self.karaoke.cancel_active_progressive();
        self.karaoke.waiting_buffer = None;
        self.karaoke.streaming_progress = None;
        if !self.karaoke.active {
            self.karaoke.active = true;
            self.karaoke.solo_vocal = false;
            self.karaoke.vocal_level = self.karaoke.target_vocal.clamp(0.0, 1.0);
            self.playback.set_vocal_solo(false);
            self.playback.set_vocal_level(self.karaoke.vocal_level);
        }
        self.karaoke_activate_current();
        self.publish_karaoke();
    }

    /// `Command::KaraokeClearCache`: removes all unpinned entries from
    /// `<data_dir>/cache/stems/` while preserving any currently pinned active
    /// stems, refreshes stats, and displays a localized confirmation toast.
    pub(crate) fn karaoke_clear_cache(&mut self) {
        self.karaoke_prune_pins();
        self.karaoke.clear_finished_api_jobs();
        let report = match self.karaoke.cache.clear(None) {
            Ok(r) => r,
            Err(e) => {
                log::warn!("stems: cache clear failed: {e}");
                return;
            }
        };
        self.karaoke
            .known_stems
            .retain(|_, c| c.inst_path.is_file() && c.vocals_path.is_file());
        self.karaoke.saved = self
            .karaoke
            .active_key
            .as_deref()
            .is_some_and(|k| self.karaoke.cache.is_saved(k));
        let stats = self.karaoke.cache.stats();
        self.karaoke.apply_stats(stats);
        let kept_pinned = stats.entries > 0;
        self.publish_karaoke();
        let msg = KaraokeStrings::cache_cleared_in(self.locale(), report.freed_bytes, kept_pinned);
        self.toast_ok(msg, None);
    }

    /// Prepares a handle to the desktop stem cache for off-thread unsaved
    /// cleanup, pruning expired playback pins and finished Mesh API pins first.
    pub(crate) fn karaoke_cache_for_cleanup(&mut self) -> StemCache {
        self.karaoke_prune_pins();
        self.karaoke.clear_finished_api_jobs();
        self.karaoke.cache.clone()
    }

    /// Reconciles in-memory karaoke stats and `known_stems` after an off-thread
    /// `StemCache::clear_unsaved` run finishes.
    pub(crate) fn karaoke_reconcile_after_cleanup(&mut self) {
        self.karaoke
            .known_stems
            .retain(|_, c| c.inst_path.is_file() && c.vocals_path.is_file());
        self.karaoke.saved = self
            .karaoke
            .active_key
            .as_deref()
            .is_some_and(|k| self.karaoke.cache.is_saved(k));
        let stats = self.karaoke.cache.stats();
        self.karaoke.apply_stats(stats);
        self.publish_karaoke();
    }

    pub(crate) fn karaoke_refresh_cache_stats(&mut self) {
        self.karaoke_reconcile_after_cleanup();
    }

    /// Handles a non-fatal stem open/attach failure reported by the audio
    /// engine while original audio keeps playing: clears `Ready` UI state and
    /// drops stale cached stem paths so controls never appear active over
    /// un-separated audio.
    pub(crate) fn karaoke_on_stem_error(&mut self, entry_id: u64, message: String) {
        let mut changed = false;
        if self.playing.map(|e| e.id) == Some(entry_id) || self.karaoke.attached_entry == Some(entry_id) {
            self.karaoke.attached_entry = None;
            if let Some(pin) = self.karaoke.pins.remove(&entry_id) {
                self.karaoke.known_stems.retain(|_, c| {
                    c.inst_path.is_file() && c.vocals_path.is_file() && c.key != pin.key
                });
            } else {
                self.karaoke
                    .known_stems
                    .retain(|_, c| c.inst_path.is_file() && c.vocals_path.is_file());
            }
            self.karaoke.saved = false;
            if self.karaoke.active {
                self.karaoke.phase = v::KaraokePhase::Error(message);
            }
            let stats = self.karaoke.cache.stats();
            self.karaoke.apply_stats(stats);
            changed = true;
        } else if self.queue.peek_auto_next().map(|e| e.id) == Some(entry_id) {
            if let Some(pin) = self.karaoke.pins.remove(&entry_id) {
                self.karaoke.known_stems.retain(|_, c| {
                    c.inst_path.is_file() && c.vocals_path.is_file() && c.key != pin.key
                });
            }
            self.karaoke.next = v::KaraokeNext::None;
            changed = true;
        }
        if changed {
            self.publish_karaoke();
        }
    }

    /// `Command::KaraokeSetSaved(saved)`: pins or unpins the currently playing
    /// track's karaoke stems against LRU cache eviction. If `saved == true` and
    /// stems are not cached yet, triggers separation and saves with `saved = true`.
    pub(crate) fn karaoke_set_saved(&mut self, saved: bool) {
        let Some(e) = self.playing else {
            return;
        };
        let loc = self.locale();
        match self.karaoke_resolve_playing(e) {
            TrackAudio::Ready { path, track_key } => {
                if !saved {
                    if self.karaoke.save_when_ready_entry == Some(e.id) {
                        self.karaoke.save_when_ready_entry = None;
                    }
                    if self.karaoke.active_entry == Some(e.id) {
                        self.karaoke.fg_save_flag.store(false, Ordering::Release);
                    }
                    self.karaoke.saved = false;
                    if let Some(pin) = self.karaoke.pins.get_mut(&e.id) {
                        pin.saved = false;
                    }
                    self.publish_karaoke();
                    let known_key = self.karaoke.active_key.clone();
                    self.karaoke_dispatch_set_saved(
                        Some(e.id),
                        e.track,
                        track_key,
                        path,
                        known_key,
                        false,
                        false,
                    );
                    return;
                }

                // `saved == true`: if foreground separation/streaming is already
                // running for this entry, flag it to commit with `saved = true`.
                let in_flight_fg = self.karaoke.active
                    && self.karaoke.active_entry == Some(e.id)
                    && (matches!(
                        self.karaoke.phase,
                        v::KaraokePhase::DownloadingModel { .. } | v::KaraokePhase::Separating { .. }
                    ) || self.karaoke.streaming_progress.is_some());
                if in_flight_fg {
                    self.karaoke.fg_save_flag.store(true, Ordering::Release);
                    self.karaoke.saved = true;
                    self.publish_karaoke();
                    self.toast_info(karaoke_in(loc).saved_karaoke, None);
                    return;
                }

                let known_key = self.karaoke.active_key.clone();
                self.karaoke_dispatch_set_saved(
                    Some(e.id),
                    e.track,
                    track_key,
                    path,
                    known_key,
                    true,
                    true,
                );
            }
            TrackAudio::WaitingStream { .. } => {
                if saved {
                    self.karaoke.save_when_ready_entry = Some(e.id);
                    self.toast_info(karaoke_in(loc).status_waiting_buffer, None);
                } else {
                    if self.karaoke.save_when_ready_entry == Some(e.id) {
                        self.karaoke.save_when_ready_entry = None;
                    }
                    self.karaoke.saved = false;
                    self.publish_karaoke();
                }
            }
            TrackAudio::Unavailable => {
                if saved {
                    self.toast_err(karaoke_in(loc).status_unavailable, None);
                } else {
                    self.karaoke.saved = false;
                    self.publish_karaoke();
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn karaoke_dispatch_set_saved(
        &mut self,
        entry_id: Option<u64>,
        track: TrackId,
        track_key: String,
        source_path: PathBuf,
        known_key: Option<String>,
        saved: bool,
        emit_toast: bool,
    ) {
        let prefer_existing = self.karaoke.active
            && entry_id.is_some()
            && self.karaoke.active_entry == entry_id
            && matches!(self.karaoke.phase, v::KaraokePhase::Ready { .. });
        let cmd = SetSavedCmd {
            entry_id,
            track,
            track_key,
            title: self.karaoke_track_title(track),
            source_path,
            known_key,
            saved,
            prefer_existing,
            opts: self.karaoke_options(false),
            offline: self.effective_offline(),
            available: self.karaoke.available,
            locale: self.locale(),
            emit_toast,
        };
        if let Some(tx) = self.karaoke.ensure_worker() {
            let _ = tx.send(WorkerCmd::SetSaved(cmd));
        }
    }

    /// `Command::KaraokePrepareTrack(track)`: pre-separates and permanently saves
    /// karaoke stems for any library track in the background with toast feedback.
    pub(crate) fn karaoke_prepare_track(&mut self, track: TrackId) {
        let loc = self.locale();
        let title = self.karaoke_track_title(track);

        // If this track is already foreground-separating or progressively
        // streaming right now, attach the save flag instead of duplicating work.
        if let Some(playing) = self.playing
            && playing.track == track
            && self.karaoke.active
            && (matches!(
                self.karaoke.phase,
                v::KaraokePhase::DownloadingModel { .. } | v::KaraokePhase::Separating { .. }
            ) || self.karaoke.streaming_progress.is_some())
        {
            self.karaoke.fg_save_flag.store(true, Ordering::Release);
            self.karaoke.saved = true;
            self.publish_karaoke();
            self.toast_work(KaraokeStrings::preparing_track_in(loc, &title), None);
            return;
        }

        let TrackAudio::Ready { path, track_key } = self.karaoke_resolve_track(track, false) else {
            self.toast_err(karaoke_in(loc).status_unavailable, None);
            return;
        };

        let job = PrepareJob {
            track,
            track_key,
            title,
            source_path: path,
            opts: self.karaoke_options(true),
            offline: self.effective_offline(),
            available: self.karaoke.available,
            locale: loc,
        };
        if let Some(tx) = self.karaoke.ensure_worker() {
            let _ = tx.send(WorkerCmd::PrepareTrack(job));
        } else {
            self.toast_err(karaoke_in(loc).err_failed, None);
        }
    }

    /// Re-attaches an in-flight progressive stem stream after an audio device
    /// restart so ongoing karaoke playback continues seamlessly.
    pub(crate) fn karaoke_reattach_after_device_switch(&mut self, entry_id: u64) {
        if self.karaoke.active
            && self.karaoke.attached_entry == Some(entry_id)
            && let Some(prog) = self.karaoke.active_progressive.as_ref()
        {
            self.playback
                .attach_progressive_stems(entry_id, Arc::clone(&prog.stems));
        }
    }

    /// Prioritizes the progressive chunk at `pos` when the user seeks inside a
    /// progressively separating track (including restarting from 0:00 via `Previous`).
    pub(crate) fn karaoke_on_seek(&mut self, pos: Duration) {
        self.karaoke.set_live_pos(pos);
        if !self.karaoke.active {
            return;
        }
        if let Some(active) = self.karaoke.active_progressive.as_ref()
            && active.stems.total_chunks() > 0
        {
            let frame = astems::frame_for_secs(
                pos.as_secs_f64(),
                active.stems.sample_rate(),
                active.stems.total_frames(),
            );
            let chunk = active.stems.chunk_for_frame(frame);
            if !active.stems.is_chunk_ready(chunk) {
                active.stems.request_priority_chunk(chunk);
            }
            return;
        }
        if let Some(pending) = self.karaoke.pending_progressive.take() {
            let live_entry = self.playing.map(|e| e.id);
            let frame = astems::frame_for_secs(
                pos.as_secs_f64(),
                pending.stems.sample_rate(),
                pending.stems.total_frames(),
            );
            let chunk = pending.stems.chunk_for_frame(frame);
            if let Some(entry_id) = live_entry
                && (pending.stems.total_chunks() == 0 || pending.stems.is_chunk_ready(chunk))
            {
                let stems = Arc::clone(&pending.stems);
                let model = pending.model;
                let fallback = pending.fallback;
                let clamped = pending.streaming_progress;
                self.karaoke.active_key = Some(pending.key.clone());
                self.karaoke.active_progressive = Some(ActiveProgressive {
                    key: pending.key,
                    stems: Arc::clone(&stems),
                    model,
                    fallback,
                });
                self.karaoke.attached_entry = Some(entry_id);
                self.karaoke.phase = v::KaraokePhase::Ready { model, fallback };
                self.karaoke.streaming_progress = Some(clamped);
                self.playback.set_vocal_level(self.karaoke.vocal_level);
                self.playback.set_vocal_solo(self.karaoke.solo_vocal);
                self.playback.attach_progressive_stems(entry_id, stems);
                self.publish_karaoke();
            } else {
                pending.stems.request_priority_chunk(chunk);
                self.karaoke.pending_progressive = Some(pending);
            }
        }
    }

    /// `Command::KaraokeUnloadModel`: immediately drops any warm ONNX separator
    /// model from GPU VRAM / CPU RAM and clears `KaraokeView::loaded_model`.
    pub(crate) fn karaoke_unload_model(&mut self) {
        // Cancel background prefetch so it doesn't hold the model open.
        self.karaoke.bump_bg();
        self.karaoke.prefetch_in_flight = None;
        if let Some(handle) = &self.karaoke.worker {
            let _ = handle.tx.send(WorkerCmd::Unload);
        } else if self.karaoke.loaded_model.take().is_some() {
            self.publish_karaoke();
        }
    }

    /// Enforces an updated `prefs.karaoke_cache_mb` budget immediately
    /// (preserving `saved == true` and pinned entries).
    pub(crate) fn karaoke_budget_changed(&mut self, mb: u32) {
        let budget = cache_budget_bytes(mb);
        if let Err(e) = self.karaoke.cache.enforce_budget(budget) {
            log::warn!("stems: enforcing updated budget failed: {e}");
        }
        self.karaoke
            .known_stems
            .retain(|_, c| c.inst_path.is_file() && c.vocals_path.is_file());
        let stats = self.karaoke.cache.stats();
        self.karaoke.apply_stats(stats);
        self.publish_karaoke();
    }

    /// When caching is explicitly disabled (`KARAOKE_CACHE_MB_OFF`), immediately
    /// sweeps released unpinned stems once playback leaves a track or karaoke turns off.
    fn karaoke_prune_if_cache_off(&mut self) -> bool {
        if self.state.read().prefs.karaoke_cache_mb != v::KARAOKE_CACHE_MB_OFF {
            return false;
        }
        if self.karaoke.cache_entries <= self.karaoke.saved_entries {
            return false;
        }
        let prev = (self.karaoke.cache_entries, self.karaoke.cache_bytes);
        if let Err(e) = self.karaoke.cache.enforce_budget(0) {
            log::warn!("stems: pruning off-cache entries failed: {e}");
        }
        self.karaoke
            .known_stems
            .retain(|_, c| c.inst_path.is_file() && c.vocals_path.is_file());
        let stats = self.karaoke.cache.stats();
        self.karaoke.apply_stats(stats);
        (self.karaoke.cache_entries, self.karaoke.cache_bytes) != prev
    }

    /// Reacts to `prefs.karaoke_model` or `prefs.lyrics_gpu` changes.
    ///
    /// When `karaoke_model` changes while karaoke is active, immediately bumps
    /// `fg_gen` (cancelling any active separation after the current chunk),
    /// clears stale progressive state, detaches incompatible stems so Windows
    /// file locks release cleanly, and re-triggers separation with the new pref.
    pub(crate) fn karaoke_prefs_changed(&mut self, model_changed: bool, gpu_changed: bool) {
        let prefs = self.state.read().prefs.clone();
        if gpu_changed && !prefs.lyrics_gpu && self.karaoke.loaded_model.is_some_and(|m| m.on_gpu)
        {
            self.karaoke_unload_model();
        }
        if !self.karaoke.active {
            return;
        }
        let pref = prefs.karaoke_model;
        let is_streaming = self.karaoke.streaming_progress.is_some();
        let restart_needed = match self.karaoke.phase {
            v::KaraokePhase::Ready { model, fallback } => {
                is_streaming
                    || !model_satisfies_view(model, pref)
                    || (gpu_changed
                        && prefs.lyrics_gpu
                        && fallback == Some(v::StemFallbackReason::CpuDevice))
            }
            v::KaraokePhase::DownloadingModel { .. }
            | v::KaraokePhase::Separating { .. }
            | v::KaraokePhase::Error(_) => true,
            _ => false,
        };
        if restart_needed {
            self.karaoke.bump_fg();
            self.karaoke.cancel_active_progressive();
            if let Some(attached) = self.karaoke.attached_entry.take() {
                self.playback.detach_stems(attached);
                if let Some(entry) = self.karaoke.pins.remove(&attached) {
                    self.karaoke.retire_pin(entry._pin, PIN_RETIRE_GRACE);
                }
            }
            if model_changed {
                // Drop cached next-track stems so the next track also uses the new model.
                self.karaoke.bump_bg();
                self.karaoke.prefetch_in_flight = None;
                self.playback.clear_next_stems();
            }
            self.karaoke_activate_current();
        } else if self.karaoke.scope == v::KaraokeScope::Session {
            self.karaoke.bump_bg();
            self.karaoke.prefetch_in_flight = None;
            self.karaoke_sync_next();
        }
        self.publish_karaoke();
    }

    fn karaoke_refresh_saved_for(&mut self, e: Entry) {
        match self.karaoke_resolve_playing(e) {
            TrackAudio::Ready { path, track_key } => {
                if let Some(hit) = self
                    .karaoke
                    .known_stems
                    .get(&(track_key.clone(), path.clone()))
                    .filter(|c| c.inst_path.is_file() && c.vocals_path.is_file())
                    .cloned()
                {
                    let changed = self.karaoke.saved != hit.saved
                        || self.karaoke.active_key.as_deref() != Some(hit.key.as_str());
                    self.karaoke.saved = hit.saved;
                    self.karaoke.active_key = Some(hit.key);
                    if changed {
                        self.publish_karaoke();
                    }
                    return;
                }
                let changed = self.karaoke.saved || self.karaoke.active_key.is_some();
                self.karaoke.saved = false;
                self.karaoke.active_key = None;
                if changed {
                    self.publish_karaoke();
                }
                if self.karaoke.cache_entries > 0
                    && let Some(tx) = self.karaoke.ensure_worker()
                {
                    let _ = tx.send(WorkerCmd::QuerySaved(QuerySavedCmd {
                        entry_id: e.id,
                        track: e.track,
                        track_key,
                        source_path: path,
                    }));
                }
            }
            _ => {
                if self.karaoke.saved || self.karaoke.active_key.is_some() {
                    self.karaoke.saved = false;
                    self.karaoke.active_key = None;
                    self.publish_karaoke();
                }
            }
        }
    }

    /// Called when playback switches to `e` (via `start_with`, `advance_gapless`,
    /// or `try_next_source`). `had_stems` is true when `PlayRequest` already
    /// carried pre-attached stems for `e`.
    pub(crate) fn karaoke_on_track_changed(&mut self, e: Entry, had_stems: bool) {
        if !self.karaoke.active {
            self.karaoke.fg_job = None;
            self.karaoke.cancel_active_progressive();
            self.karaoke.fg_save_flag.store(false, Ordering::Release);
            self.karaoke.save_when_ready_entry = None;
            self.karaoke.attached_entry = None;
            self.karaoke_prune_pins();
            let pruned = self.karaoke_prune_if_cache_off();
            self.karaoke_refresh_saved_for(e);
            if pruned {
                self.publish_karaoke();
            }
            return;
        }
        if self.karaoke.scope == v::KaraokeScope::SingleTrack
            && self.karaoke.active_entry.is_some_and(|prev| prev != e.id)
        {
            self.karaoke.attached_entry = had_stems.then_some(e.id);
            self.karaoke_off();
            self.karaoke_refresh_saved_for(e);
            return;
        }

        // Same-track restart/repeat while foreground separation or progressive
        // chunk streaming is still running: preserve the in-flight worker and
        // already-separated chunks instead of aborting and restarting from 0%.
        if !had_stems
            && let Some(fg) = self.karaoke.fg_job.clone()
            && fg.gen_id == self.karaoke.fg_current()
            && fg.track == e.track
            && fg.model_pref == to_align_pref(self.state.read().prefs.karaoke_model)
            && matches!(
                self.karaoke_resolve_playing(e),
                TrackAudio::Ready { ref path, .. } if *path == fg.source_path
            )
        {
            self.karaoke.active_entry = Some(e.id);
            self.karaoke.waiting_buffer = None;
            self.karaoke.set_live_pos(Duration::ZERO);
            if let Some(active) = self.karaoke.active_progressive.take() {
                active.stems.request_priority_chunk(0);
                if active.stems.total_chunks() == 0 || active.stems.is_chunk_ready(0) {
                    let stems = Arc::clone(&active.stems);
                    let model = active.model;
                    let fallback = active.fallback;
                    self.karaoke.active_key = Some(active.key.clone());
                    self.karaoke.active_progressive = Some(active);
                    self.karaoke.attached_entry = Some(e.id);
                    self.karaoke.phase = v::KaraokePhase::Ready { model, fallback };
                    self.playback.set_vocal_level(self.karaoke.vocal_level);
                    self.playback.set_vocal_solo(self.karaoke.solo_vocal);
                    self.playback.attach_progressive_stems(e.id, stems);
                } else {
                    let progress = self.karaoke.streaming_progress.unwrap_or(0.01);
                    let model = active.model;
                    self.karaoke.attached_entry = None;
                    self.karaoke.pending_progressive = Some(PendingProgressive {
                        gen_id: fg.gen_id,
                        entry_id: fg.origin_entry_id,
                        key: active.key,
                        stems: active.stems,
                        model,
                        fallback: active.fallback,
                        streaming_progress: progress,
                    });
                    self.karaoke.phase = v::KaraokePhase::Separating { progress, model };
                    self.karaoke.streaming_progress = None;
                }
            } else if let Some(pending) = self.karaoke.pending_progressive.take() {
                pending.stems.request_priority_chunk(0);
                if pending.stems.total_chunks() == 0 || pending.stems.is_chunk_ready(0) {
                    let stems = Arc::clone(&pending.stems);
                    let model = pending.model;
                    let fallback = pending.fallback;
                    let progress = pending.streaming_progress;
                    self.karaoke.active_key = Some(pending.key.clone());
                    self.karaoke.active_progressive = Some(ActiveProgressive {
                        key: pending.key,
                        stems: Arc::clone(&stems),
                        model,
                        fallback,
                    });
                    self.karaoke.attached_entry = Some(e.id);
                    self.karaoke.phase = v::KaraokePhase::Ready { model, fallback };
                    self.karaoke.streaming_progress = Some(progress);
                    self.playback.set_vocal_level(self.karaoke.vocal_level);
                    self.playback.set_vocal_solo(self.karaoke.solo_vocal);
                    self.playback.attach_progressive_stems(e.id, stems);
                } else {
                    self.karaoke.attached_entry = None;
                    self.karaoke.pending_progressive = Some(pending);
                }
            } else {
                // Worker is still computing the first chunk for this track — keep it running.
                self.karaoke.attached_entry = None;
            }
            self.publish_karaoke();
            return;
        }

        self.karaoke.fg_job = None;
        self.karaoke.cancel_active_progressive();
        self.karaoke.fg_save_flag.store(false, Ordering::Release);
        self.karaoke.save_when_ready_entry = None;

        self.karaoke.active_entry = Some(e.id);
        self.karaoke.waiting_buffer = None;
        self.karaoke.bump_fg();
        self.karaoke_prune_pins();
        self.karaoke_prune_if_cache_off();

        if had_stems {
            self.karaoke.attached_entry = Some(e.id);
            self.playback.set_vocal_level(self.karaoke.vocal_level);
            self.playback.set_vocal_solo(self.karaoke.solo_vocal);
            if let Some(pin) = self.karaoke.pins.get(&e.id) {
                self.karaoke.phase = v::KaraokePhase::Ready {
                    model: pin.model,
                    fallback: pin.fallback,
                };
                self.karaoke.saved = pin.saved;
                self.karaoke.active_key = Some(pin.key.clone());
            } else {
                self.karaoke.phase = v::KaraokePhase::Ready {
                    model: v::StemModelUsed::KimVocal2,
                    fallback: None,
                };
                self.karaoke.saved = false;
                self.karaoke.active_key = None;
            }
            if self.karaoke.scope == v::KaraokeScope::Session {
                self.karaoke_sync_next();
            }
            self.publish_karaoke();
            return;
        }

        self.karaoke.attached_entry = None;
        self.karaoke_activate_current();
        self.publish_karaoke();
    }

    /// Called when playback stops completely.
    pub(crate) fn karaoke_on_stop(&mut self) {
        self.karaoke.bump_fg();
        self.karaoke.bump_bg();
        self.karaoke.fg_job = None;
        self.karaoke.cancel_active_progressive();
        self.karaoke.fg_save_flag.store(false, Ordering::Release);
        self.karaoke.save_when_ready_entry = None;
        self.karaoke.waiting_buffer = None;
        self.karaoke.prefetch_in_flight = None;
        self.karaoke.attached_entry = None;
        self.karaoke.active_entry = None;
        self.karaoke.active_key = None;
        self.karaoke.saved = false;
        self.karaoke_retire_all_pins(PIN_RETIRE_GRACE);
        self.karaoke_prune_if_cache_off();
        if !self.karaoke.active {
            self.publish_karaoke();
            return;
        }
        if self.karaoke.scope == v::KaraokeScope::SingleTrack {
            self.karaoke_off();
            return;
        }
        self.karaoke.phase = v::KaraokePhase::Idle;
        self.karaoke.next = v::KaraokeNext::None;
        self.publish_karaoke();
    }

    /// Activates karaoke for `self.playing` without blocking the worker loop:
    /// dispatches the path to `nikgob-stems` for off-thread cache lookup /
    /// progressive 2-second separation, or enters `WaitingBuffer` for streams.
    fn karaoke_activate_current(&mut self) {
        self.karaoke.bump_fg();
        self.karaoke.fg_job = None;
        self.karaoke.cancel_active_progressive();
        self.karaoke.waiting_buffer = None;
        let Some(e) = self.playing else {
            self.karaoke.active_entry = None;
            self.karaoke.active_key = None;
            self.karaoke.saved = false;
            self.karaoke.phase = v::KaraokePhase::Idle;
            self.karaoke.next = v::KaraokeNext::None;
            return;
        };
        self.karaoke.active_entry = Some(e.id);
        match self.karaoke_resolve_playing(e) {
            TrackAudio::Ready { path, track_key } => {
                self.karaoke_dispatch_foreground(e, path, track_key);
            }
            TrackAudio::WaitingStream {
                service,
                locator,
                track_key,
            } => {
                if !self.karaoke.available {
                    self.karaoke.phase = v::KaraokePhase::Unavailable;
                    return;
                }
                self.karaoke.phase = v::KaraokePhase::WaitingBuffer;
                self.karaoke.waiting_buffer = Some(WaitingBuffer {
                    entry_id: e.id,
                    track: e.track,
                    service,
                    locator,
                    track_key,
                    next_poll: Instant::now() + BUFFER_POLL_EVERY,
                    tries: 0,
                });
            }
            TrackAudio::Unavailable => {
                self.karaoke.phase = v::KaraokePhase::Unavailable;
                self.karaoke.next = v::KaraokeNext::None;
            }
        }
    }

    fn karaoke_dispatch_foreground(&mut self, e: Entry, path: PathBuf, track_key: String) {
        let opts = self.karaoke_options(false);
        let save_after = self.karaoke.save_when_ready_entry.take() == Some(e.id);

        // Fast O(1) RAM cache hit: pin BEFORE checking disk so concurrent
        // cleanup cannot evict the entry between check and pin.
        if let Some((hit, pin)) = self
            .karaoke
            .lookup_known_pinned(&track_key, &path, opts.pref)
        {
            let need_disk_save = save_after && !hit.saved;
            let key_for_save = hit.key.clone();
            self.karaoke.fg_job = None;
            self.karaoke.fg_save_flag.store(false, Ordering::Release);
            self.karaoke_attach_cached(e.id, hit, pin, save_after);
            if need_disk_save {
                self.karaoke_dispatch_set_saved(
                    Some(e.id),
                    e.track,
                    track_key,
                    path,
                    Some(key_for_save),
                    true,
                    false,
                );
            }
            return;
        }

        // Preempt any background prefetch so foreground gets full priority.
        self.karaoke.bump_bg();
        self.karaoke.prefetch_in_flight = None;
        let gen_id = self.karaoke.bump_fg();
        self.karaoke.fg_job = Some(FgIdentity {
            gen_id,
            origin_entry_id: e.id,
            track: e.track,
            source_path: path.clone(),
            model_pref: opts.pref,
        });
        self.karaoke.fg_save_flag.store(save_after, Ordering::Release);
        let model = provisional_model(opts.pref, opts.device);
        self.karaoke.phase = v::KaraokePhase::Separating {
            progress: 0.0,
            model,
        };
        self.karaoke.streaming_progress = None;

        let start_pos_s = self.position_now().as_secs_f64().max(0.0);
        self.karaoke
            .set_live_pos(Duration::from_secs_f64(start_pos_s));
        let job = FgJob {
            gen_id,
            entry_id: e.id,
            track: e.track,
            track_key,
            source_path: path,
            start_pos_s,
            opts,
            save_after,
            offline: self.effective_offline(),
            available: self.karaoke.available,
            locale: self.locale(),
        };
        if let Some(tx) = self.karaoke.ensure_worker() {
            let _ = tx.send(WorkerCmd::Foreground(job));
        } else {
            self.karaoke.phase =
                v::KaraokePhase::Error(karaoke_in(self.locale()).err_failed.to_owned());
        }
    }

    fn karaoke_attach_cached(
        &mut self,
        entry_id: u64,
        hit: CachedStems,
        pin: PinGuard,
        saved_override: bool,
    ) {
        let model = from_align_model(hit.model_used);
        let fallback = hit.fallback.map(from_align_fallback);
        let saved = hit.saved || saved_override;
        self.karaoke.active_key = Some(hit.key.clone());
        self.karaoke.saved = saved;
        self.karaoke.pins.insert(
            entry_id,
            PinnedEntry {
                _pin: pin,
                key: hit.key,
                model,
                fallback,
                saved,
            },
        );
        self.karaoke_prune_pins();
        self.playback.set_vocal_level(self.karaoke.vocal_level);
        self.playback.set_vocal_solo(self.karaoke.solo_vocal);
        self.playback
            .attach_stems(entry_id, hit.inst_path, hit.vocals_path);
        self.karaoke.attached_entry = Some(entry_id);
        self.karaoke.streaming_progress = None;
        self.karaoke.phase = v::KaraokePhase::Ready { model, fallback };
        if self.karaoke.scope == v::KaraokeScope::Session {
            self.karaoke_sync_next();
        }
    }

    /// Polls retired pin deadlines (for safe `Off`-cache pruning after async
    /// detach / crossfade tails settle) and the stream service disk cache
    /// (~1.5 s cadence) while a streaming track is in `WaitingBuffer`.
    pub(crate) fn karaoke_poll_buffer(&mut self) {
        if self.karaoke.sweep_expired_retiring_pins() && self.karaoke_prune_if_cache_off() {
            self.publish_karaoke();
        }
        let buf_due = self
            .karaoke
            .waiting_buffer
            .as_ref()
            .is_some_and(|w| w.next_poll <= Instant::now());
        if !buf_due {
            return;
        }
        let Some(wb) = self.karaoke.waiting_buffer.take() else {
            return;
        };
        if !self.karaoke.active || self.playing.map(|e| e.id) != Some(wb.entry_id) {
            return;
        }
        let stream_cache_on = self.state.read().prefs.stream_cache_mb > 0;
        if !stream_cache_on {
            self.karaoke.phase = v::KaraokePhase::Unavailable;
            self.publish_karaoke();
            return;
        }
        let cached_path = self
            .service(wb.service)
            .and_then(|svc| svc.cached_file(&wb.locator))
            .filter(|p| p.is_file());
        if let Some(path) = cached_path {
            self.karaoke_dispatch_foreground(
                Entry {
                    id: wb.entry_id,
                    track: wb.track,
                },
                path,
                wb.track_key,
            );
            self.publish_karaoke();
            return;
        }
        if wb.tries >= BUFFER_POLL_MAX_TRIES {
            self.karaoke.phase = v::KaraokePhase::Unavailable;
            self.publish_karaoke();
            return;
        }
        self.karaoke.waiting_buffer = Some(WaitingBuffer {
            tries: wb.tries + 1,
            next_poll: Instant::now() + BUFFER_POLL_EVERY,
            ..wb
        });
    }

    /// Synchronizes next-track background pre-separation with the current
    /// upcoming queue entry when `KaraokeScope::Session` is active and the
    /// playing track is fully ready (not mid-progressive-stream).
    pub(crate) fn karaoke_sync_next(&mut self) {
        if !self.karaoke.active
            || self.karaoke.scope != v::KaraokeScope::Session
            || !matches!(self.karaoke.phase, v::KaraokePhase::Ready { .. })
            || self.karaoke.streaming_progress.is_some()
        {
            if self.karaoke.next != v::KaraokeNext::None {
                self.karaoke.next = v::KaraokeNext::None;
                self.publish_karaoke();
            }
            return;
        }

        let playing_id = self.playing.map(|e| e.id);
        let next_entry = self
            .queue
            .peek_auto_next()
            .filter(|n| Some(n.id) != playing_id);
        let Some(next_entry) = next_entry else {
            self.karaoke.bump_bg();
            self.karaoke.prefetch_in_flight = None;
            self.karaoke_prune_pins();
            if self.karaoke.next != v::KaraokeNext::None {
                self.karaoke.next = v::KaraokeNext::None;
                self.publish_karaoke();
            }
            return;
        };

        let Some(src) = self.pick_source(next_entry, &[]) else {
            if self.karaoke.next != v::KaraokeNext::None {
                self.karaoke.next = v::KaraokeNext::None;
                self.publish_karaoke();
            }
            return;
        };

        // Background prefetch only touches local files or already-cached streams.
        let TrackAudio::Ready { path, track_key } =
            self.karaoke_resolve_source(next_entry.id, next_entry.track, &src, false)
        else {
            self.karaoke.bump_bg();
            self.karaoke.prefetch_in_flight = None;
            if self.karaoke.next != v::KaraokeNext::None {
                self.karaoke.next = v::KaraokeNext::None;
                self.publish_karaoke();
            }
            return;
        };

        let opts = self.karaoke_options(true);
        // Fast O(1) RAM check against already-verified cached stems (zero hashing).
        if let Some((hit, pin)) = self
            .karaoke
            .lookup_known_pinned(&track_key, &path, opts.pref)
        {
            let stems = PlayStems::new(hit.inst_path, hit.vocals_path);
            self.karaoke.pins.insert(
                next_entry.id,
                PinnedEntry {
                    _pin: pin,
                    key: hit.key,
                    model: from_align_model(hit.model_used),
                    fallback: hit.fallback.map(from_align_fallback),
                    saved: hit.saved,
                },
            );
            self.karaoke_prune_pins();
            self.playback.set_next_stems(next_entry.id, Some(stems));
            self.karaoke.prefetch_in_flight = None;
            if self.karaoke.next != v::KaraokeNext::Ready {
                self.karaoke.next = v::KaraokeNext::Ready;
                self.publish_karaoke();
            }
            return;
        }

        if self.karaoke.prefetch_in_flight.as_ref() == Some(&(next_entry.id, path.clone())) {
            return;
        }

        let cache_only = !self.karaoke.available || crate::quiet::busy();
        let gen_id = self.karaoke.bump_bg();
        self.karaoke.prefetch_in_flight = Some((next_entry.id, path.clone()));
        if !cache_only {
            self.karaoke.next = v::KaraokeNext::Preparing;
        }
        let job = BgJob {
            gen_id,
            entry_id: next_entry.id,
            track: next_entry.track,
            track_key,
            source_path: path,
            opts,
            cache_only,
            offline: self.effective_offline(),
            allow_bg_download: self.allow_bg_enrichment() && !self.effective_low_bandwidth(),
        };
        if let Some(tx) = self.karaoke.ensure_worker() {
            let _ = tx.send(WorkerCmd::Background(job));
        } else {
            self.karaoke.prefetch_in_flight = None;
            self.karaoke.next = v::KaraokeNext::None;
        }
        self.publish_karaoke();
    }

    /// Handles messages sent back from the `nikgob-stems` background thread.
    pub(crate) fn karaoke_msg(&mut self, msg: Msg) {
        match msg {
            Msg::DownloadProgress {
                gen_id,
                entry_id,
                progress,
            } => {
                if self.karaoke.matches_fg(gen_id, entry_id, self.playing).is_none()
                    || self.karaoke.active_progressive.is_some()
                {
                    return;
                }
                self.karaoke.phase = v::KaraokePhase::DownloadingModel {
                    progress: progress.clamp(0.0, 1.0),
                };
                self.publish_karaoke();
            }
            Msg::Progress {
                gen_id,
                entry_id,
                progress,
                model,
            } => {
                if self.karaoke.matches_fg(gen_id, entry_id, self.playing).is_none()
                    || self.karaoke.active_progressive.is_some()
                {
                    return;
                }
                self.karaoke.phase = v::KaraokePhase::Separating { progress, model };
                self.publish_karaoke();
            }
            Msg::CachedHit {
                gen_id,
                entry_id,
                track_key,
                source_path,
                cached,
                pin,
                stats,
            } => {
                self.karaoke.apply_stats(stats);
                self.karaoke.remember_cached(&track_key, &source_path, &cached);
                let Some(live_entry_id) = self.karaoke.matches_fg(gen_id, entry_id, self.playing)
                else {
                    drop(pin);
                    self.karaoke_prune_if_cache_off();
                    self.publish_karaoke();
                    return;
                };
                self.karaoke.fg_job = None;
                self.karaoke.cancel_active_progressive();
                self.karaoke_attach_cached(live_entry_id, cached, pin, false);
                self.publish_karaoke();
            }
            Msg::ProgressiveReady {
                gen_id,
                entry_id,
                key,
                stems,
                model,
                fallback,
                streaming_progress,
            } => {
                let Some(live_entry_id) = self.karaoke.matches_fg(gen_id, entry_id, self.playing)
                else {
                    stems.cancel();
                    return;
                };
                let live_frame = astems::frame_for_secs(
                    self.position_now().as_secs_f64(),
                    stems.sample_rate(),
                    stems.total_frames(),
                );
                let live_chunk = stems.chunk_for_frame(live_frame);
                if stems.total_chunks() > 0 && !stems.is_chunk_ready(live_chunk) {
                    // The listener moved into an uncomputed chunk while the
                    // first chunk ran: prioritize `live_chunk` and hold off
                    // attaching until that chunk is ready so playback stays
                    // glitch-free.
                    stems.request_priority_chunk(live_chunk);
                    if let Some(prev) = self.karaoke.pending_progressive.take() {
                        prev.stems.cancel();
                    }
                    if let Some(prev) = self.karaoke.active_progressive.take() {
                        prev.stems.cancel();
                    }
                    let clamped = streaming_progress.clamp(0.0, 0.99);
                    self.karaoke.pending_progressive = Some(PendingProgressive {
                        gen_id,
                        entry_id,
                        key,
                        stems,
                        model,
                        fallback,
                        streaming_progress: clamped,
                    });
                    self.karaoke.phase = v::KaraokePhase::Separating {
                        progress: clamped,
                        model,
                    };
                    self.karaoke.streaming_progress = None;
                    self.publish_karaoke();
                    return;
                }
                if let Some(prev) = self.karaoke.pending_progressive.take() {
                    prev.stems.cancel();
                }
                if let Some(prev) = self.karaoke.active_progressive.replace(ActiveProgressive {
                    key: key.clone(),
                    stems: Arc::clone(&stems),
                    model,
                    fallback,
                }) {
                    prev.stems.cancel();
                }
                self.karaoke.active_key = Some(key);
                self.karaoke.attached_entry = Some(live_entry_id);
                self.karaoke.phase = v::KaraokePhase::Ready { model, fallback };
                self.karaoke.streaming_progress = Some(streaming_progress.clamp(0.0, 0.99));
                self.playback.set_vocal_level(self.karaoke.vocal_level);
                self.playback.set_vocal_solo(self.karaoke.solo_vocal);
                self.playback.attach_progressive_stems(live_entry_id, stems);
                self.publish_karaoke();
            }
            Msg::ProgressiveReset {
                gen_id,
                entry_id,
                model,
            } => {
                let Some(live_entry_id) = self.karaoke.matches_fg(gen_id, entry_id, self.playing)
                else {
                    return;
                };
                let was_attached = self.karaoke.active_progressive.is_some()
                    && self.karaoke.attached_entry == Some(live_entry_id);
                self.karaoke.cancel_active_progressive();
                if was_attached {
                    self.karaoke.attached_entry = None;
                    self.playback.detach_stems(live_entry_id);
                }
                self.karaoke.phase = v::KaraokePhase::Separating {
                    progress: 0.0,
                    model,
                };
                self.publish_karaoke();
            }
            Msg::StreamingProgress {
                gen_id,
                entry_id,
                progress,
            } => {
                let Some(live_entry_id) = self.karaoke.matches_fg(gen_id, entry_id, self.playing)
                else {
                    return;
                };
                let clamped = progress.clamp(0.0, 0.99);
                if let Some(mut pending) = self
                    .karaoke
                    .pending_progressive
                    .take_if(|p| p.gen_id == gen_id && p.entry_id == entry_id)
                {
                    let live_frame = astems::frame_for_secs(
                        self.position_now().as_secs_f64(),
                        pending.stems.sample_rate(),
                        pending.stems.total_frames(),
                    );
                    let live_chunk = pending.stems.chunk_for_frame(live_frame);
                    if pending.stems.total_chunks() == 0 || pending.stems.is_chunk_ready(live_chunk)
                    {
                        let stems = Arc::clone(&pending.stems);
                        let model = pending.model;
                        let fallback = pending.fallback;
                        self.karaoke.active_key = Some(pending.key.clone());
                        self.karaoke.active_progressive = Some(ActiveProgressive {
                            key: pending.key,
                            stems: Arc::clone(&stems),
                            model,
                            fallback,
                        });
                        self.karaoke.attached_entry = Some(live_entry_id);
                        self.karaoke.phase = v::KaraokePhase::Ready { model, fallback };
                        self.karaoke.streaming_progress = Some(clamped);
                        self.playback.set_vocal_level(self.karaoke.vocal_level);
                        self.playback.set_vocal_solo(self.karaoke.solo_vocal);
                        self.playback.attach_progressive_stems(live_entry_id, stems);
                        self.publish_karaoke();
                        return;
                    }
                    pending.stems.request_priority_chunk(live_chunk);
                    pending.streaming_progress = clamped;
                    let model = pending.model;
                    self.karaoke.pending_progressive = Some(pending);
                    self.karaoke.phase = v::KaraokePhase::Separating {
                        progress: clamped,
                        model,
                    };
                    self.publish_karaoke();
                    return;
                }
                if self.karaoke.active_progressive.is_none() {
                    return;
                }
                self.karaoke.streaming_progress = Some(clamped);
                self.publish_karaoke();
            }
            Msg::StemsCached {
                gen_id,
                entry_id,
                track_key,
                source_path,
                cached,
                pin,
                stats,
            } => {
                self.karaoke.apply_stats(stats);
                self.karaoke.remember_cached(&track_key, &source_path, &cached);
                let Some(live_entry_id) = self.karaoke.matches_fg(gen_id, entry_id, self.playing)
                else {
                    drop(pin);
                    self.karaoke_prune_if_cache_off();
                    self.publish_karaoke();
                    return;
                };
                let want_save = self.karaoke.fg_save_flag.load(Ordering::Acquire);
                let need_late_save = want_save && !cached.saved;
                let key_for_save = cached.key.clone();
                let track_for_save = self.playing.map(|e| e.track);
                self.karaoke.fg_job = None;
                self.karaoke.active_progressive = None;
                self.karaoke.pending_progressive = None;
                self.karaoke.streaming_progress = None;
                self.karaoke_attach_cached(live_entry_id, cached, pin, want_save);
                if need_late_save
                    && let Some(track) = track_for_save
                {
                    self.karaoke_dispatch_set_saved(
                        Some(live_entry_id),
                        track,
                        track_key,
                        source_path,
                        Some(key_for_save),
                        true,
                        false,
                    );
                }
                self.publish_karaoke();
            }
            Msg::Unavailable { gen_id, entry_id } => {
                if self.karaoke.matches_fg(gen_id, entry_id, self.playing).is_none() {
                    return;
                }
                self.karaoke.fg_job = None;
                self.karaoke.cancel_active_progressive();
                self.karaoke.phase = v::KaraokePhase::Unavailable;
                self.publish_karaoke();
            }
            Msg::Failed {
                gen_id,
                entry_id,
                message,
            } => {
                let Some(live_entry_id) = self.karaoke.matches_fg(gen_id, entry_id, self.playing)
                else {
                    return;
                };
                self.karaoke.fg_job = None;
                let had_progressive = self.karaoke.active_progressive.is_some();
                self.karaoke.cancel_active_progressive();
                if had_progressive && self.karaoke.attached_entry == Some(live_entry_id) {
                    self.karaoke.attached_entry = None;
                    self.playback.detach_stems(live_entry_id);
                }
                self.karaoke.phase = v::KaraokePhase::Error(message);
                self.publish_karaoke();
            }
            Msg::PrefetchReady {
                gen_id,
                entry_id,
                track_key,
                source_path,
                cached,
                pin,
                stats,
            } => {
                self.karaoke.apply_stats(stats);
                self.karaoke.remember_cached(&track_key, &source_path, &cached);
                if self.karaoke.bg_current() != gen_id || !self.karaoke.active {
                    drop(pin);
                    self.publish_karaoke();
                    return;
                }
                self.karaoke.prefetch_in_flight = None;

                // Race-proof: if gapless playback ALREADY crossed into `entry_id`,
                // hot-attach stems directly onto the now-playing track!
                if self.playing.map(|e| e.id) == Some(entry_id) {
                    self.karaoke.cancel_active_progressive();
                    self.karaoke_attach_cached(entry_id, cached, pin, false);
                    self.publish_karaoke();
                    return;
                }

                let is_upcoming = self.karaoke.scope == v::KaraokeScope::Session
                    && self.queue.peek_auto_next().map(|e| e.id) == Some(entry_id);
                if !is_upcoming {
                    drop(pin);
                    self.karaoke.next = v::KaraokeNext::None;
                    self.publish_karaoke();
                    return;
                }

                let stems = PlayStems::new(cached.inst_path, cached.vocals_path);
                self.karaoke.pins.insert(
                    entry_id,
                    PinnedEntry {
                        _pin: pin,
                        key: cached.key,
                        model: from_align_model(cached.model_used),
                        fallback: cached.fallback.map(from_align_fallback),
                        saved: cached.saved,
                    },
                );
                self.karaoke_prune_pins();
                self.playback.set_next_stems(entry_id, Some(stems));
                self.karaoke.next = v::KaraokeNext::Ready;
                self.publish_karaoke();
            }
            Msg::PrefetchEnded { gen_id, entry_id } => {
                if self.karaoke.bg_current() != gen_id {
                    return;
                }
                if self
                    .karaoke
                    .prefetch_in_flight
                    .as_ref()
                    .is_some_and(|(id, _)| *id == entry_id)
                {
                    self.karaoke.prefetch_in_flight = None;
                }
                if self.karaoke.next == v::KaraokeNext::Preparing {
                    self.karaoke.next = v::KaraokeNext::None;
                    self.publish_karaoke();
                }
            }
            Msg::ModelLoaded(loaded) => {
                if self.karaoke.loaded_model != loaded {
                    self.karaoke.loaded_model = loaded;
                    self.publish_karaoke();
                }
            }
            Msg::SavedUpdated {
                entry_id,
                track,
                track_key,
                source_path,
                key,
                saved,
                cached,
                stats,
                toast,
            } => {
                self.karaoke.apply_stats(stats);
                if let Some(c) = cached {
                    self.karaoke.remember_cached(&track_key, &source_path, &c);
                } else if let Some(entry) = self
                    .karaoke
                    .known_stems
                    .get_mut(&(track_key, source_path))
                {
                    entry.saved = saved;
                }
                let matches_playing = self
                    .playing
                    .is_some_and(|p| p.track == track && entry_id.is_none_or(|id| id == p.id));
                if matches_playing {
                    self.karaoke.saved = saved;
                    if key.is_some() {
                        self.karaoke.active_key = key;
                    }
                    if let Some(eid) = self.playing.map(|p| p.id)
                        && let Some(pin) = self.karaoke.pins.get_mut(&eid)
                    {
                        pin.saved = saved;
                    }
                }
                self.publish_karaoke();
                if let Some(msg) = toast {
                    self.toast_ok(msg, None);
                }
            }
            Msg::PrepareStarted { title } => {
                let loc = self.locale();
                let msg = if title.is_empty() {
                    karaoke_in(loc).preparing_karaoke.to_owned()
                } else {
                    KaraokeStrings::preparing_track_in(loc, &title)
                };
                self.toast_work(msg, None);
            }
            Msg::PrepareFinished {
                track,
                track_key,
                source_path,
                title,
                cached,
                stats,
            } => {
                self.karaoke.apply_stats(stats);
                self.karaoke.remember_cached(&track_key, &source_path, &cached);
                if let Some(playing) = self.playing
                    && playing.track == track
                {
                    self.karaoke.saved = cached.saved;
                    self.karaoke.active_key = Some(cached.key.clone());
                    if let Some(pin) = self.karaoke.pins.get_mut(&playing.id) {
                        pin.saved = cached.saved;
                    }
                }
                self.publish_karaoke();
                let loc = self.locale();
                let msg = if title.is_empty() {
                    karaoke_in(loc).saved_karaoke.to_owned()
                } else {
                    KaraokeStrings::saved_track_in(loc, &title)
                };
                self.toast_ok(msg, None);
            }
            Msg::PrepareFailed { title, message } => {
                let loc = self.locale();
                let msg = if title.is_empty() {
                    message
                } else {
                    KaraokeStrings::prepare_failed_in(loc, &title, &message)
                };
                self.toast_err(msg, None);
            }
            Msg::ApiPrepareProgress {
                job_id,
                track,
                progress,
                model,
            } => {
                if !self
                    .karaoke
                    .api_controls
                    .get(&track)
                    .is_some_and(|c| c.job_id == job_id)
                {
                    return;
                }
                self.karaoke.evict_finished_api_jobs(track);
                self.karaoke.api_jobs.insert(
                    track,
                    ApiJobState::Preparing {
                        job_id,
                        progress,
                        model,
                    },
                );
            }
            Msg::ApiPrepareReady {
                job_id,
                track,
                track_key,
                source_path,
                cached,
                pin,
                stats,
            } => {
                self.karaoke.apply_stats(stats);
                self.karaoke.remember_cached(&track_key, &source_path, &cached);
                if !self
                    .karaoke
                    .api_controls
                    .get(&track)
                    .is_some_and(|c| c.job_id == job_id)
                {
                    drop(pin);
                    self.karaoke_prune_if_cache_off();
                    self.publish_karaoke();
                    return;
                }
                self.karaoke.api_controls.remove(&track);
                self.karaoke.evict_finished_api_jobs(track);
                let inst_bytes = std::fs::metadata(&cached.inst_path).map_or(0, |m| m.len());
                let vocals_bytes = std::fs::metadata(&cached.vocals_path).map_or(0, |m| m.len());
                self.karaoke.api_jobs.insert(
                    track,
                    ApiJobState::Ready {
                        model: from_align_model(cached.model_used),
                        fallback: cached.fallback.map(from_align_fallback),
                        inst_path: cached.inst_path,
                        vocals_path: cached.vocals_path,
                        inst_bytes,
                        vocals_bytes,
                        _pin: pin,
                        pin_until: Instant::now() + API_READY_LEASE,
                    },
                );
                self.publish_karaoke();
            }
            Msg::ApiPrepareFailed {
                job_id,
                track,
                message,
            } => {
                if !self
                    .karaoke
                    .api_controls
                    .get(&track)
                    .is_some_and(|c| c.job_id == job_id)
                {
                    return;
                }
                self.karaoke.api_controls.remove(&track);
                self.karaoke.evict_finished_api_jobs(track);
                self.karaoke
                    .api_jobs
                    .insert(track, ApiJobState::Failed(message));
            }
            Msg::ApiPrepareCancelled { job_id, track } => {
                if !self
                    .karaoke
                    .api_controls
                    .get(&track)
                    .is_some_and(|c| c.job_id == job_id)
                {
                    return;
                }
                self.karaoke.api_controls.remove(&track);
                if matches!(
                    self.karaoke.api_jobs.get(&track),
                    Some(ApiJobState::Preparing { job_id: cur, .. }) if *cur == job_id
                ) {
                    self.karaoke.api_jobs.remove(&track);
                }
            }
        }
    }

    pub(crate) fn karaoke_mesh_changed(&mut self) {}

    pub(crate) fn stem_offload_report(&mut self, _report: v::StemOffloadReport) {}

    fn api_job_json(state: &ApiJobState) -> serde_json::Value {
        match state {
            ApiJobState::Preparing { progress, model, .. } => serde_json::json!({
                "status": "preparing",
                "progress": progress,
                "model": model,
            }),
            ApiJobState::Ready {
                model,
                fallback,
                inst_path,
                vocals_path,
                inst_bytes,
                vocals_bytes,
                ..
            } => serde_json::json!({
                "status": "ready",
                "progress": 1.0,
                "model": model,
                "fallback": fallback,
                "inst_path": inst_path.to_string_lossy(),
                "vocals_path": vocals_path.to_string_lossy(),
                "inst_bytes": inst_bytes,
                "vocals_bytes": vocals_bytes,
            }),
            ApiJobState::Failed(msg) => serde_json::json!({
                "status": "error",
                "message": msg,
            }),
        }
    }

    /// Handles `POST /v1/stems/{track}/prepare` from a paired owner Mesh peer.
    pub(crate) fn api_karaoke_prepare(
        &mut self,
        track: TrackId,
        pref: v::StemModelPref,
        audio_override: Option<PathBuf>,
        reply: v::ApiReply,
    ) {
        if !self.karaoke.available {
            if let Some(p) = audio_override {
                let _ = std::fs::remove_file(p);
            }
            reply.send(Ok(serde_json::json!({ "status": "unavailable" })));
            return;
        }
        // Reuse an already-finished ready stem pair if its files are still on disk.
        if let Some(st) = self.karaoke.api_jobs.get_mut(&track)
            && let ApiJobState::Ready {
                model,
                inst_path,
                vocals_path,
                pin_until,
                ..
            } = st
            && model_satisfies_view(*model, pref)
            && inst_path.is_file()
            && vocals_path.is_file()
        {
            *pin_until = Instant::now() + API_READY_LEASE;
            let json = Self::api_job_json(st);
            if let Some(p) = audio_override {
                let _ = std::fs::remove_file(p);
            }
            reply.send(Ok(json));
            return;
        }
        if let Some(s @ ApiJobState::Preparing { .. }) = self.karaoke.api_jobs.get(&track) {
            if let Some(ctrl) = self.karaoke.api_controls.get(&track) {
                ctrl.last_polled_ms.store(now_unix_ms(), Ordering::Release);
            }
            if let Some(p) = audio_override {
                let _ = std::fs::remove_file(p);
            }
            reply.send(Ok(Self::api_job_json(s)));
            return;
        }

        let (source_path, track_key, cleanup_source) = match audio_override {
            Some(p) if p.is_file() => (p, track.to_string(), true),
            Some(p) => {
                let _ = std::fs::remove_file(p);
                reply.send(Ok(serde_json::json!({ "status": "unavailable" })));
                return;
            }
            None => match self.karaoke_resolve_track(track, false) {
                TrackAudio::Ready { path, track_key } => (path, track_key, false),
                TrackAudio::WaitingStream { .. } | TrackAudio::Unavailable => {
                    reply.send(Ok(serde_json::json!({ "status": "need_audio" })));
                    return;
                }
            },
        };

        let mut opts = self.karaoke_options(false);
        opts.pref = to_align_pref(pref);

        // Fast O(1) RAM cache hit before touching worker queue (pin before `is_file`).
        if let Some((hit, pin)) = self
            .karaoke
            .lookup_known_pinned(&track_key, &source_path, opts.pref)
        {
            let inst_bytes = std::fs::metadata(&hit.inst_path).map_or(0, |m| m.len());
            let vocals_bytes = std::fs::metadata(&hit.vocals_path).map_or(0, |m| m.len());
            let st = ApiJobState::Ready {
                model: from_align_model(hit.model_used),
                fallback: hit.fallback.map(from_align_fallback),
                inst_path: hit.inst_path,
                vocals_path: hit.vocals_path,
                inst_bytes,
                vocals_bytes,
                _pin: Some(pin),
                pin_until: Instant::now() + API_READY_LEASE,
            };
            let json = Self::api_job_json(&st);
            self.karaoke.evict_finished_api_jobs(track);
            self.karaoke.api_jobs.insert(track, st);
            reply.send(Ok(json));
            return;
        }

        let job_id = self.karaoke.bump_api_job();
        let model = provisional_model(opts.pref, opts.device);
        let init_state = ApiJobState::Preparing {
            job_id,
            progress: 0.0,
            model,
        };
        let json = Self::api_job_json(&init_state);
        self.karaoke.evict_finished_api_jobs(track);
        self.karaoke.api_jobs.insert(track, init_state);
        let cancel = Arc::new(AtomicBool::new(false));
        let last_polled_ms = Arc::new(AtomicU64::new(now_unix_ms()));
        self.karaoke.api_controls.insert(
            track,
            ApiJobControl {
                job_id,
                cancel: Arc::clone(&cancel),
                last_polled_ms: Arc::clone(&last_polled_ms),
            },
        );
        let cleanup_path = cleanup_source.then(|| source_path.clone());
        let job = ApiPrepareJob {
            job_id,
            track,
            track_key,
            source_path,
            cleanup_source,
            opts,
            offline: self.effective_offline(),
            available: self.karaoke.available,
            locale: self.locale(),
            cancel,
            last_polled_ms,
        };
        if let Some(tx) = self.karaoke.ensure_worker()
            && tx.send(WorkerCmd::ApiPrepare(job)).is_ok()
        {
            reply.send(Ok(json));
        } else {
            self.karaoke.api_controls.remove(&track);
            if let Some(p) = cleanup_path {
                let _ = std::fs::remove_file(p);
            }
            let msg = karaoke_in(self.locale()).err_failed.to_owned();
            self.karaoke
                .api_jobs
                .insert(track, ApiJobState::Failed(msg.clone()));
            reply.send(Ok(serde_json::json!({ "status": "error", "message": msg })));
        }
    }

    /// Handles `DELETE /v1/stems/{track}` from a paired owner Mesh peer: cancels
    /// an in-flight or queued separation job so abandoned CPU/GPU work stops quickly.
    pub(crate) fn api_karaoke_cancel(&mut self, track: TrackId) {
        if let Some(ctrl) = self.karaoke.api_controls.remove(&track) {
            ctrl.cancel.store(true, Ordering::Release);
        }
        if matches!(
            self.karaoke.api_jobs.get(&track),
            Some(ApiJobState::Preparing { .. })
        ) {
            self.karaoke.api_jobs.remove(&track);
        }
        if let Some(handle) = &self.karaoke.worker {
            let _ = handle.tx.send(WorkerCmd::ApiCancel(track));
        }
    }

    /// Handles `GET /v1/stems/{track}/status` and stem file path resolution.
    pub(crate) fn api_karaoke_status(
        &mut self,
        track: TrackId,
        pref: v::StemModelPref,
        reply: v::ApiReply,
    ) {
        if let Some(ctrl) = self.karaoke.api_controls.get(&track) {
            ctrl.last_polled_ms.store(now_unix_ms(), Ordering::Release);
        }
        if let Some(st) = self.karaoke.api_jobs.get_mut(&track) {
            let still_valid = match st {
                ApiJobState::Ready {
                    inst_path,
                    vocals_path,
                    pin_until,
                    ..
                } => {
                    let ok = inst_path.is_file() && vocals_path.is_file();
                    if ok {
                        *pin_until = Instant::now() + API_READY_LEASE;
                    }
                    ok
                }
                _ => true,
            };
            if still_valid {
                reply.send(Ok(Self::api_job_json(st)));
                return;
            }
            self.karaoke.api_jobs.remove(&track);
        }
        if !self.karaoke.available {
            reply.send(Ok(serde_json::json!({ "status": "unavailable" })));
            return;
        }
        // Check known_stems directly if the track was already separated earlier.
        let pref_align = to_align_pref(pref);
        if let TrackAudio::Ready { path, track_key } = self.karaoke_resolve_track(track, false)
            && let Some((hit, pin)) = self
                .karaoke
                .lookup_known_pinned(&track_key, &path, pref_align)
        {
            let inst_bytes = std::fs::metadata(&hit.inst_path).map_or(0, |m| m.len());
            let vocals_bytes = std::fs::metadata(&hit.vocals_path).map_or(0, |m| m.len());
            let st = ApiJobState::Ready {
                model: from_align_model(hit.model_used),
                fallback: hit.fallback.map(from_align_fallback),
                inst_path: hit.inst_path,
                vocals_path: hit.vocals_path,
                inst_bytes,
                vocals_bytes,
                _pin: Some(pin),
                pin_until: Instant::now() + API_READY_LEASE,
            };
            let json = Self::api_job_json(&st);
            self.karaoke.evict_finished_api_jobs(track);
            self.karaoke.api_jobs.insert(track, st);
            reply.send(Ok(json));
            return;
        }
        reply.send(Ok(serde_json::json!({ "status": "not_found" })));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use nikgob_align::stems::{DEFAULT_CACHE_BUDGET_BYTES, StemProvenance};
    use nikgob_core::model::{Artist, ArtistCredit, Codec, Source, Track};
    use nikgob_core::streaming::{
        Account, AudioStream, BoxFuture, EntityKind, FakeService, LoginInput, Played, StreamAlbum,
        StreamArtist, StreamError, StreamPlaylist, StreamSearch, StreamService, StreamTrack,
    };
    use nikgob_library::Library;

    use super::*;
    use crate::{PlayRequest, Playback, Runtime, RuntimeConfig};

    #[derive(Default)]
    struct KaraokeMockState {
        played: Vec<PlayRequest>,
        next_calls: Vec<Option<PlayRequest>>,
        attached: Vec<(u64, PathBuf, PathBuf)>,
        progressive_attached: Vec<(u64, Arc<ProgressiveStems>)>,
        detached: Vec<u64>,
        vocal_levels: Vec<f32>,
        vocal_solos: Vec<bool>,
    }

    #[derive(Clone, Default)]
    struct KaraokeMockPlayback {
        inner: Arc<Mutex<KaraokeMockState>>,
    }

    impl KaraokeMockPlayback {
        fn state(&self) -> std::sync::MutexGuard<'_, KaraokeMockState> {
            self.inner.lock().unwrap_or_else(|e| e.into_inner())
        }
    }

    impl Playback for KaraokeMockPlayback {
        fn play(&mut self, item: PlayRequest) {
            self.state().played.push(item);
        }
        fn set_next(&mut self, item: Option<PlayRequest>) {
            self.state().next_calls.push(item);
        }
        fn pause(&mut self) {}
        fn resume(&mut self) {}
        fn stop(&mut self) {}
        fn seek(&mut self, _: Duration) {}
        fn set_volume(&mut self, _: f32) {}
        fn position(&self) -> Duration {
            Duration::ZERO
        }
        fn set_vocal_level(&mut self, level: f32) {
            self.state().vocal_levels.push(level);
        }
        fn set_vocal_solo(&mut self, solo: bool) {
            self.state().vocal_solos.push(solo);
        }
        fn attach_stems(&mut self, id: u64, inst: PathBuf, vocals: PathBuf) {
            self.state().attached.push((id, inst, vocals));
        }
        fn attach_progressive_stems(&mut self, id: u64, stems: Arc<ProgressiveStems>) {
            self.state().progressive_attached.push((id, stems));
        }
        fn detach_stems(&mut self, id: u64) {
            self.state().detached.push(id);
        }
    }

    fn wait_until(label: &str, timeout: Duration, mut pred: impl FnMut() -> bool) {
        let deadline = Instant::now() + timeout;
        while !pred() {
            assert!(Instant::now() < deadline, "timed out waiting for {label}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn seed_cached_stems(
        data_dir: &Path,
        track: TrackId,
        audio_path: &Path,
        model: StemModelUsed,
        fallback: Option<FallbackReason>,
    ) -> CachedStems {
        let tmp = tempfile::tempdir().unwrap();
        let inst = tmp.path().join("inst.opus");
        let vocals = tmp.path().join("vocals.opus");
        std::fs::write(&inst, vec![0x41u8; 4096]).unwrap();
        std::fs::write(&vocals, vec![0x42u8; 3072]).unwrap();
        let fp = astems::fingerprint_file(audio_path).unwrap();
        let key = StemCache::cache_key(&track.to_string(), &fp);
        let cache = StemCache::from_data_dir(data_dir);
        cache
            .store(
                &key,
                &inst,
                &vocals,
                StemProvenance {
                    model_used: model,
                    device: Device::Gpu,
                    fallback,
                    source_fingerprint: fp,
                    frames_48k: 48_000,
                },
                DEFAULT_CACHE_BUDGET_BYTES,
            )
            .unwrap()
    }

    fn make_local_tracks(
        lib: &Library,
        lib_dir: &Path,
        count: usize,
    ) -> Vec<(TrackId, PathBuf)> {
        let artist = lib.upsert_artist(&Artist::new("Karaoke Artist")).unwrap();
        let credit = ArtistCredit::single("Karaoke Artist", Some(artist.id));
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let mut t = Track::new(format!("Song {i}"), credit.clone());
            t.duration_ms = Some(180_000);
            let t = lib.upsert_track(&t).unwrap();
            let rel = format!("song_{i}.flac");
            let full = lib_dir.join(&rel);
            std::fs::write(&full, format!("fake-audio-payload-{i}-0123456789")).unwrap();
            lib.add_source(&Source::new(t.id, SourceKind::LocalFile, &rel, Codec::Flac))
                .unwrap();
            out.push((t.id, full));
        }
        out
    }

    fn test_options(data_dir: &Path) -> crate::RuntimeOptions {
        crate::RuntimeOptions {
            data_dir: Some(data_dir.to_path_buf()),
            ..crate::RuntimeOptions::default()
        }
    }

    fn start_test_runtime(
        data_dir: &Path,
        config: RuntimeConfig,
        mock: KaraokeMockPlayback,
    ) -> Runtime {
        Runtime::start_with(
            config,
            Box::new(mock),
            Arc::new(|| {}),
            crate::StreamSchedule::default(),
            test_options(data_dir),
        )
    }

    #[test]
    fn session_vs_single_track_lifecycle_and_vocal_solo_controls() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let lib_dir = dir.path().join("lib");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&lib_dir).unwrap();
        let prefs_path = data_dir.join("prefs.json");

        let lib = Library::open_in_memory().unwrap();
        let tracks = make_local_tracks(&lib, &lib_dir, 3);
        let c0 = seed_cached_stems(&data_dir, tracks[0].0, &tracks[0].1, StemModelUsed::RoFormer, None);
        let c1 = seed_cached_stems(
            &data_dir,
            tracks[1].0,
            &tracks[1].1,
            StemModelUsed::KimVocal2,
            Some(FallbackReason::LowVram),
        );
        let _c2 = seed_cached_stems(&data_dir, tracks[2].0, &tracks[2].1, StemModelUsed::RoFormer, None);

        let mock = KaraokeMockPlayback::default();
        let rt = start_test_runtime(
            &data_dir,
            RuntimeConfig {
                library: lib,
                streams: Vec::new(),
                library_dir: lib_dir,
                prefs: v::Prefs {
                    gapless: true,
                    ..v::Prefs::default()
                },
                prefs_path: Some(prefs_path),
                settings_path: None,
                import: None,
            },
            mock.clone(),
        );

        // Startup defaults: off, vocals 1.0, solo false, Session scope, 3 cached entries.
        wait_until("initial karaoke stats", Duration::from_secs(5), || {
            rt.state().karaoke.cache_entries == 3
        });
        {
            let k = rt.state().karaoke.clone();
            assert!(!k.active);
            assert_eq!(k.vocal_level, 1.0);
            assert!(!k.solo_vocal);
            assert_eq!(k.scope, v::KaraokeScope::Session);
            assert_eq!(k.phase, v::KaraokePhase::Idle);
            assert_eq!(k.streaming_progress, None);
            assert!(!k.saved);
            assert_eq!(k.loaded_model, None);
        }

        // Play queue [0, 1, 2].
        let ids: Vec<TrackId> = tracks.iter().map(|(id, _)| *id).collect();
        rt.send(v::Command::PlayTracks {
            tracks: ids,
            start: 0,
            context: v::QueueOrigin::Library,
        });
        wait_until("track 0 plays", Duration::from_secs(5), || {
            mock.state().played.len() == 1
        });
        let entry0 = mock.state().played[0].id;
        assert!(mock.state().played[0].stems.is_none());

        // Toggle Karaoke ON -> hot-attaches cached stems for track 0 & upgrades preloaded track 1 in place.
        rt.send(v::Command::KaraokeToggle);
        wait_until("track 0 stems ready & track 1 next ready", Duration::from_secs(5), || {
            let k = &rt.state().karaoke;
            k.active
                && matches!(k.phase, v::KaraokePhase::Ready { model: v::StemModelUsed::RoFormer, fallback: None })
                && k.next == v::KaraokeNext::Ready
                && mock.state().attached.len() >= 2
        });
        {
            let st = mock.state();
            assert_eq!(st.attached.len(), 2);
            assert_eq!(st.attached[0].0, entry0);
            assert_eq!(st.attached[0].1, c0.inst_path);
            assert_eq!(st.attached[0].2, c0.vocals_path);
            assert_eq!(st.vocal_levels.last().copied(), Some(0.0));
            // Preloaded track 1 receives stems via in-place `attach_stems` without
            // tearing down gapless preload via a duplicate `set_next` call.
            assert_ne!(st.attached[1].0, entry0);
            assert_eq!(st.attached[1].1, c1.inst_path);
            assert_eq!(st.attached[1].2, c1.vocals_path);
        }

        // Adjust vocal slider, enable vocal solo, then drag slider to verify solo exits cleanly.
        rt.send(v::Command::KaraokeSetVocal(0.25));
        wait_until("vocal 0.25", Duration::from_secs(5), || {
            (rt.state().karaoke.vocal_level - 0.25).abs() < 1e-6
        });
        rt.send(v::Command::KaraokeSetSolo(true));
        wait_until("solo on", Duration::from_secs(5), || rt.state().karaoke.solo_vocal);
        assert_eq!(mock.state().vocal_solos.last().copied(), Some(true));

        rt.send(v::Command::KaraokeSetVocal(0.35));
        wait_until("slider exits solo", Duration::from_secs(5), || {
            let k = &rt.state().karaoke;
            !k.solo_vocal && (k.vocal_level - 0.35).abs() < 1e-6
        });
        assert_eq!(mock.state().vocal_solos.last().copied(), Some(false));
        assert_eq!(mock.state().vocal_levels.last().copied(), Some(0.35));

        // Advance to Track 1 in Session scope -> starts DIRECTLY with Track 1 stems attached!
        rt.send(v::Command::Next);
        wait_until("track 1 starts with stems", Duration::from_secs(5), || {
            mock.state().played.len() == 2
        });
        assert_eq!(
            mock.state().played[1].stems.as_ref(),
            Some(&PlayStems::new(c1.inst_path, c1.vocals_path))
        );
        wait_until("track 1 ready with fallback reason", Duration::from_secs(5), || {
            matches!(
                rt.state().karaoke.phase,
                v::KaraokePhase::Ready {
                    model: v::StemModelUsed::KimVocal2,
                    fallback: Some(v::StemFallbackReason::LowVram)
                }
            )
        });

        // Switch scope to SingleTrack -> next track change auto-resets karaoke OFF!
        rt.send(v::Command::KaraokeSetScope(v::KaraokeScope::SingleTrack));
        wait_until("scope SingleTrack", Duration::from_secs(5), || {
            let k = &rt.state().karaoke;
            k.scope == v::KaraokeScope::SingleTrack && k.next == v::KaraokeNext::None
        });

        rt.send(v::Command::Next);
        wait_until("track 2 auto-resets karaoke off", Duration::from_secs(5), || {
            mock.state().played.len() == 3 && !rt.state().karaoke.active
        });
        assert!(mock.state().played[2].stems.is_none());
        {
            let k = rt.state().karaoke.clone();
            assert!(!k.active);
            assert_eq!(k.vocal_level, 1.0);
            assert!(!k.solo_vocal);
            assert_eq!(k.phase, v::KaraokePhase::Idle);
        }
        assert_eq!(mock.state().vocal_levels.last().copied(), Some(1.0));

        // Toggling back ON in the same session remembers the last active target vocal (0.35)!
        rt.send(v::Command::KaraokeToggle);
        wait_until("re-toggle remembers session vocal target", Duration::from_secs(5), || {
            let k = &rt.state().karaoke;
            k.active && (k.vocal_level - 0.35).abs() < 1e-6
        });

        // Explicit KaraokeOff restores 1.0 and detaches stems.
        let entry2 = mock.state().played[2].id;
        rt.send(v::Command::KaraokeOff);
        wait_until("karaoke off detaches", Duration::from_secs(5), || {
            !rt.state().karaoke.active && mock.state().detached.contains(&entry2)
        });
        assert_eq!(mock.state().vocal_levels.last().copied(), Some(1.0));
        assert_eq!(mock.state().vocal_solos.last().copied(), Some(false));

        // KaraokeRetryCurrent reactivates and attaches stems without needing a toggle cycle.
        rt.send(v::Command::KaraokeRetryCurrent);
        wait_until("retry activates and reaches Ready", Duration::from_secs(5), || {
            let k = &rt.state().karaoke;
            k.active && matches!(k.phase, v::KaraokePhase::Ready { .. })
        });
    }

    #[test]
    fn restart_always_resets_session_karaoke_state_while_persisting_prefs() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let lib_dir = dir.path().join("lib");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&lib_dir).unwrap();
        let prefs_path = data_dir.join("prefs.json");
        let session_path = data_dir.join("session.json");
        let db_path = data_dir.join("library.db");

        let lib1 = Library::open(&db_path).unwrap();
        let tracks = make_local_tracks(&lib1, &lib_dir, 1);
        seed_cached_stems(&data_dir, tracks[0].0, &tracks[0].1, StemModelUsed::KimVocal2, None);

        {
            let mock1 = KaraokeMockPlayback::default();
            let rt1 = start_test_runtime(
                &data_dir,
                RuntimeConfig {
                    library: lib1,
                    streams: Vec::new(),
                    library_dir: lib_dir.clone(),
                    prefs: v::Prefs::default(),
                    prefs_path: Some(prefs_path.clone()),
                    settings_path: None,
                    import: None,
                },
                mock1.clone(),
            );
            rt1.send(v::Command::PlayTracks {
                tracks: vec![tracks[0].0],
                start: 0,
                context: v::QueueOrigin::Library,
            });
            wait_until("session 1 plays", Duration::from_secs(5), || {
                mock1.state().played.len() == 1
            });
            rt1.send(v::Command::KaraokeToggle);
            rt1.send(v::Command::KaraokeSetVocal(0.2));
            rt1.send(v::Command::KaraokeSetSolo(true));
            rt1.send(v::Command::KaraokeSetScope(v::KaraokeScope::SingleTrack));
            rt1.send(v::Command::SetPref(v::PrefPatch::KaraokeModel(v::StemModelPref::KimOnly)));
            rt1.send(v::Command::SetPref(v::PrefPatch::KaraokeCacheMb(512)));
            rt1.send(v::Command::SetPref(v::PrefPatch::KaraokeShowButton(true)));
            wait_until("session 1 state applied", Duration::from_secs(5), || {
                let s = rt1.state();
                s.karaoke.active
                    && s.karaoke.solo_vocal
                    && s.karaoke.scope == v::KaraokeScope::SingleTrack
                    && s.prefs.karaoke_model == v::StemModelPref::KimOnly
                    && s.prefs.karaoke_cache_mb == 512
                    && s.prefs.karaoke_show_button
            });
            rt1.shutdown();
        }

        let prefs_json = std::fs::read_to_string(&prefs_path).unwrap();
        let saved_prefs: v::Prefs = serde_json::from_str(&prefs_json).unwrap();
        assert_eq!(saved_prefs.karaoke_model, v::StemModelPref::KimOnly);
        assert_eq!(saved_prefs.karaoke_cache_mb, 512);
        assert!(saved_prefs.karaoke_show_button);
        assert!(!prefs_json.contains("solo_vocal"));
        assert!(!prefs_json.contains("vocal_level"));

        if session_path.exists() {
            let sess_json = std::fs::read_to_string(&session_path).unwrap();
            assert!(!sess_json.contains("karaoke"));
            assert!(!sess_json.contains("vocal_level"));
            assert!(!sess_json.contains("solo_vocal"));
        }

        let lib2 = Library::open(&db_path).unwrap();
        let mock2 = KaraokeMockPlayback::default();
        let rt2 = start_test_runtime(
            &data_dir,
            RuntimeConfig {
                library: lib2,
                streams: Vec::new(),
                library_dir: lib_dir,
                prefs: saved_prefs,
                prefs_path: Some(prefs_path),
                settings_path: None,
                import: None,
            },
            mock2.clone(),
        );

        wait_until("session 2 initialized", Duration::from_secs(5), || {
            !mock2.state().vocal_levels.is_empty()
        });
        {
            let s = rt2.state();
            assert!(!s.karaoke.active);
            assert_eq!(s.karaoke.vocal_level, 1.0);
            assert!(!s.karaoke.solo_vocal);
            assert_eq!(s.karaoke.scope, v::KaraokeScope::Session);
            assert_eq!(s.karaoke.phase, v::KaraokePhase::Idle);
            assert_eq!(s.prefs.karaoke_model, v::StemModelPref::KimOnly);
            assert_eq!(s.prefs.karaoke_cache_mb, 512);
            assert!(s.prefs.karaoke_show_button);
        }
        assert_eq!(mock2.state().vocal_levels[0], 1.0);
        assert!(!mock2.state().vocal_solos[0]);
    }

    #[test]
    fn cache_budget_bytes_handles_off_finite_and_unlimited() {
        assert_eq!(cache_budget_bytes(v::KARAOKE_CACHE_MB_OFF), 0);
        assert_eq!(cache_budget_bytes(64), 128 * 1024 * 1024);
        assert_eq!(cache_budget_bytes(1024), 1024 * 1024 * 1024);
        assert_eq!(cache_budget_bytes(v::KARAOKE_CACHE_MB_UNLIMITED), u64::MAX);
    }

    #[test]
    fn clear_cache_preserves_pinned_active_entry_and_removes_unpinned() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let lib_dir = dir.path().join("lib");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&lib_dir).unwrap();

        let lib = Library::open_in_memory().unwrap();
        let tracks = make_local_tracks(&lib, &lib_dir, 3);
        let c0 = seed_cached_stems(&data_dir, tracks[0].0, &tracks[0].1, StemModelUsed::RoFormer, None);
        let c1 = seed_cached_stems(&data_dir, tracks[1].0, &tracks[1].1, StemModelUsed::RoFormer, None);
        let c2 = seed_cached_stems(&data_dir, tracks[2].0, &tracks[2].1, StemModelUsed::RoFormer, None);

        let mock = KaraokeMockPlayback::default();
        let rt = start_test_runtime(
            &data_dir,
            RuntimeConfig {
                library: lib,
                streams: Vec::new(),
                library_dir: lib_dir,
                prefs: v::Prefs::default(),
                prefs_path: Some(data_dir.join("prefs.json")),
                settings_path: None,
                import: None,
            },
            mock.clone(),
        );

        wait_until("3 cached entries visible", Duration::from_secs(5), || {
            rt.state().karaoke.cache_entries == 3
        });

        rt.send(v::Command::PlayTracks {
            tracks: vec![tracks[0].0, tracks[1].0, tracks[2].0],
            start: 0,
            context: v::QueueOrigin::Library,
        });
        wait_until("track 0 plays", Duration::from_secs(5), || {
            mock.state().played.len() == 1
        });
        rt.send(v::Command::KaraokeSetScope(v::KaraokeScope::SingleTrack));
        rt.send(v::Command::KaraokeToggle);
        wait_until("track 0 ready & pinned", Duration::from_secs(5), || {
            matches!(rt.state().karaoke.phase, v::KaraokePhase::Ready { .. })
        });

        rt.send(v::Command::KaraokeClearCache);
        wait_until("only pinned track 0 remains", Duration::from_secs(5), || {
            rt.state().karaoke.cache_entries == 1
        });
        assert!(c0.inst_path.is_file() && c0.vocals_path.is_file());
        assert!(!c1.inst_path.exists());
        assert!(!c2.inst_path.exists());
        assert_eq!(rt.state().karaoke.cache_bytes, c0.bytes);

        rt.send(v::Command::KaraokeOff);
        wait_until("karaoke off", Duration::from_secs(5), || !rt.state().karaoke.active);
        // Wait for async detach pin retirement grace before expecting explicit
        // clear to reclaim the previously attached entry.
        std::thread::sleep(PIN_RETIRE_GRACE + Duration::from_millis(50));
        rt.send(v::Command::KaraokeClearCache);
        wait_until("cache completely empty", Duration::from_secs(5), || {
            rt.state().karaoke.cache_entries == 0 && rt.state().karaoke.cache_bytes == 0
        });
        assert!(!c0.inst_path.exists());
    }

    #[test]
    fn save_unsave_and_prepare_track_persist_saved_flag_and_survive_lru_budget() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let lib_dir = dir.path().join("lib");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&lib_dir).unwrap();

        let lib = Library::open_in_memory().unwrap();
        let tracks = make_local_tracks(&lib, &lib_dir, 2);
        let c0 = seed_cached_stems(&data_dir, tracks[0].0, &tracks[0].1, StemModelUsed::RoFormer, None);
        let c1 = seed_cached_stems(&data_dir, tracks[1].0, &tracks[1].1, StemModelUsed::RoFormer, None);
        let cache = StemCache::from_data_dir(&data_dir);
        assert!(!cache.is_saved(&c0.key));
        assert!(!cache.is_saved(&c1.key));

        let mock = KaraokeMockPlayback::default();
        let rt = start_test_runtime(
            &data_dir,
            RuntimeConfig {
                library: lib,
                streams: Vec::new(),
                library_dir: lib_dir,
                prefs: v::Prefs::default(),
                prefs_path: Some(data_dir.join("prefs.json")),
                settings_path: None,
                import: None,
            },
            mock.clone(),
        );

        rt.send(v::Command::PlayTracks {
            tracks: vec![tracks[0].0, tracks[1].0],
            start: 0,
            context: v::QueueOrigin::Library,
        });
        wait_until("track 0 plays", Duration::from_secs(5), || {
            mock.state().played.len() == 1
        });
        rt.send(v::Command::KaraokeToggle);
        wait_until("track 0 ready", Duration::from_secs(5), || {
            matches!(rt.state().karaoke.phase, v::KaraokePhase::Ready { .. })
        });
        assert!(!rt.state().karaoke.saved);

        // Save current track -> updates view and persists saved = true on disk.
        rt.send(v::Command::KaraokeSetSaved(true));
        wait_until("track 0 saved", Duration::from_secs(5), || {
            rt.state().karaoke.saved && cache.is_saved(&c0.key)
        });

        // Prepare cached track 1 from menu -> marks saved = true and emits toast for Song 1.
        rt.send(v::Command::KaraokePrepareTrack(tracks[1].0));
        wait_until("track 1 prepared & saved", Duration::from_secs(5), || {
            cache.is_saved(&c1.key)
                && rt
                    .state()
                    .toasts
                    .iter()
                    .any(|t| t.text.contains("Song 1"))
        });

        // Turn karaoke off (drops active PinGuard) and enforce 1-byte budget:
        // saved entries MUST survive automatic LRU eviction.
        rt.send(v::Command::KaraokeOff);
        wait_until("karaoke off", Duration::from_secs(5), || !rt.state().karaoke.active);
        cache.enforce_budget(1).unwrap();
        assert!(c0.inst_path.is_file() && c1.inst_path.is_file());

        // Unsave track 0 -> clears view flag and disk saved flag.
        rt.send(v::Command::KaraokeSetSaved(false));
        wait_until("track 0 unsaved", Duration::from_secs(5), || {
            !rt.state().karaoke.saved && !cache.is_saved(&c0.key)
        });
        assert!(cache.is_saved(&c1.key));
    }

    #[test]
    fn progressive_attach_streaming_progress_model_change_cancel_and_unload() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let lib_dir = dir.path().join("lib");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&lib_dir).unwrap();

        let lib = Library::open_in_memory().unwrap();
        let tracks = make_local_tracks(&lib, &lib_dir, 1);
        let cached = seed_cached_stems(&data_dir, tracks[0].0, &tracks[0].1, StemModelUsed::RoFormer, None);
        let cache = StemCache::from_data_dir(&data_dir);

        let mock = KaraokeMockPlayback::default();
        let state = Arc::new(parking_lot::RwLock::new(v::ViewState::default()));
        let (in_tx, _in_rx) = crossbeam_channel::unbounded();
        let mut w = Worker::new_with(
            RuntimeConfig {
                library: lib,
                streams: Vec::new(),
                library_dir: lib_dir,
                prefs: v::Prefs::default(),
                prefs_path: Some(data_dir.join("prefs.json")),
                settings_path: None,
                import: None,
            },
            Box::new(mock.clone()),
            Arc::clone(&state),
            Arc::new(|| {}),
            in_tx,
            test_options(&data_dir),
        );

        w.offline = true;
        w.karaoke.available = false;
        w.play_tracks(&[tracks[0].0], Some(0), v::QueueOrigin::Library);
        let entry_id = w.playing.expect("playing entry").id;

        // Simulate active foreground separation -> first chunk ProgressiveReady.
        w.karaoke.active = true;
        w.karaoke.vocal_level = 0.0;
        w.karaoke.active_entry = Some(entry_id);
        let gen_id = w.karaoke.bump_fg();
        let stems = ProgressiveStems::new(44_100, 44_100 * 16, 44_100 * 8);
        stems.push_chunk(
            0,
            0,
            vec![0.1; 44_100 * 8],
            vec![0.1; 44_100 * 8],
            vec![0.2; 44_100 * 8],
            vec![0.2; 44_100 * 8],
        );
        w.karaoke_msg(Msg::ProgressiveReady {
            gen_id,
            entry_id,
            key: cached.key.clone(),
            stems: Arc::clone(&stems),
            model: v::StemModelUsed::RoFormer,
            fallback: None,
            streaming_progress: 0.5,
        });

        assert!(matches!(
            state.read().karaoke.phase,
            v::KaraokePhase::Ready {
                model: v::StemModelUsed::RoFormer,
                fallback: None
            }
        ));
        assert_eq!(state.read().karaoke.streaming_progress, Some(0.5));
        assert_eq!(mock.state().progressive_attached.len(), 1);
        assert_eq!(mock.state().progressive_attached[0].0, entry_id);

        // Progress updates smoothly while staying in Ready phase.
        w.karaoke_msg(Msg::StreamingProgress {
            gen_id,
            entry_id,
            progress: 0.85,
        });
        assert_eq!(state.read().karaoke.streaming_progress, Some(0.85));

        // Changing karaoke_model while streaming cancels ProgressiveStems immediately,
        // bumps fg_gen, clears streaming_progress, and detaches stale progressive stems.
        let mut new_prefs = state.read().prefs.clone();
        new_prefs.karaoke_model = v::StemModelPref::KimOnly;
        w.set_prefs(Box::new(new_prefs));
        assert!(stems.is_cancelled());
        assert_ne!(w.karaoke.fg_current(), gen_id);
        assert_eq!(state.read().karaoke.streaming_progress, None);
        assert!(mock.state().detached.contains(&entry_id));

        // Simulate StemsCached upgrading cleanly to cached Opus files.
        let gen2 = w.karaoke.fg_current();
        let pin = cache.pin(&cached.key).unwrap();
        let stats = cache.stats();
        w.karaoke_msg(Msg::StemsCached {
            gen_id: gen2,
            entry_id,
            track_key: tracks[0].0.to_string(),
            source_path: tracks[0].1.clone(),
            cached: cached.clone(),
            pin,
            stats,
        });
        assert_eq!(state.read().karaoke.streaming_progress, None);
        assert_eq!(mock.state().attached.len(), 1);
        assert_eq!(mock.state().attached[0].1, cached.inst_path);

        // Simulate loaded model indicator + manual KaraokeUnloadModel.
        w.karaoke_msg(Msg::ModelLoaded(Some(v::LoadedStemModel {
            model: v::StemModelUsed::RoFormer,
            on_gpu: true,
        })));
        assert_eq!(
            state.read().karaoke.loaded_model,
            Some(v::LoadedStemModel {
                model: v::StemModelUsed::RoFormer,
                on_gpu: true,
            })
        );
        // Shutdown worker cleanly before testing no-worker unload path.
        w.karaoke.shutdown();
        w.karaoke.loaded_model = Some(v::LoadedStemModel {
            model: v::StemModelUsed::KimVocal2,
            on_gpu: false,
        });
        w.karaoke_unload_model();
        assert_eq!(state.read().karaoke.loaded_model, None);
    }

    #[test]
    fn progressive_ready_defers_attach_until_live_chunk_ready_handles_reset_and_download_phase() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let lib_dir = dir.path().join("lib");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&lib_dir).unwrap();

        let lib = Library::open_in_memory().unwrap();
        let tracks = make_local_tracks(&lib, &lib_dir, 1);

        let mock = KaraokeMockPlayback::default();
        let state = Arc::new(parking_lot::RwLock::new(v::ViewState::default()));
        let (in_tx, _in_rx) = crossbeam_channel::unbounded();
        let mut w = Worker::new_with(
            RuntimeConfig {
                library: lib,
                streams: Vec::new(),
                library_dir: lib_dir,
                prefs: v::Prefs::default(),
                prefs_path: Some(data_dir.join("prefs.json")),
                settings_path: None,
                import: None,
            },
            Box::new(mock.clone()),
            Arc::clone(&state),
            Arc::new(|| {}),
            in_tx,
            test_options(&data_dir),
        );

        w.offline = true;
        w.karaoke.available = false;
        w.play_tracks(&[tracks[0].0], Some(0), v::QueueOrigin::Library);
        let entry_id = w.playing.expect("playing entry").id;
        w.karaoke.active = true;
        w.karaoke.active_entry = Some(entry_id);
        let gen_id = w.karaoke.bump_fg();

        // 1. Model download phase publishes `DownloadingModel { progress }`.
        w.karaoke_msg(Msg::DownloadProgress {
            gen_id,
            entry_id,
            progress: 0.42,
        });
        assert_eq!(
            state.read().karaoke.phase,
            v::KaraokePhase::DownloadingModel { progress: 0.42 }
        );

        // 2. Listener is at 10 s (chunk 1), while only chunk 0 is ready in `stems`:
        // `ProgressiveReady` must NOT attach yet; it must prioritize chunk 1.
        w.position = Duration::from_secs(10);
        w.position_at = Instant::now();
        w.rate = 0.0;
        let stems = ProgressiveStems::new(44_100, 44_100 * 16, 44_100 * 8);
        stems.push_chunk(
            0,
            0,
            vec![0.1; 44_100 * 8],
            vec![0.1; 44_100 * 8],
            vec![0.2; 44_100 * 8],
            vec![0.2; 44_100 * 8],
        );
        w.karaoke_msg(Msg::ProgressiveReady {
            gen_id,
            entry_id,
            key: "k-defer".into(),
            stems: Arc::clone(&stems),
            model: v::StemModelUsed::RoFormer,
            fallback: None,
            streaming_progress: 0.5,
        });
        assert_eq!(
            mock.state().progressive_attached.len(),
            0,
            "must not attach while live chunk 1 is still uncomputed"
        );
        assert_eq!(stems.take_priority_chunk(), Some(1));
        assert!(matches!(
            state.read().karaoke.phase,
            v::KaraokePhase::Separating { .. }
        ));

        // Once chunk 1 finishes, `StreamingProgress` attaches immediately!
        stems.push_chunk(
            1,
            44_100 * 8,
            vec![0.1; 44_100 * 8],
            vec![0.1; 44_100 * 8],
            vec![0.2; 44_100 * 8],
            vec![0.2; 44_100 * 8],
        );
        w.karaoke_msg(Msg::StreamingProgress {
            gen_id,
            entry_id,
            progress: 0.9,
        });
        assert_eq!(mock.state().progressive_attached.len(), 1);
        assert!(matches!(
            state.read().karaoke.phase,
            v::KaraokePhase::Ready {
                model: v::StemModelUsed::RoFormer,
                fallback: None
            }
        ));

        // 3. Runtime fallback `ProgressiveReset` cancels & detaches old stems
        // and resets UI progress cleanly for the fallback model.
        w.karaoke_msg(Msg::ProgressiveReset {
            gen_id,
            entry_id,
            model: v::StemModelUsed::KimVocal2,
        });
        assert!(stems.is_cancelled());
        assert!(mock.state().detached.contains(&entry_id));
        assert_eq!(
            state.read().karaoke.phase,
            v::KaraokePhase::Separating {
                progress: 0.0,
                model: v::StemModelUsed::KimVocal2,
            }
        );
    }

    /// Minimal YouTube wrapper exposing a controllable `cached_file` slot to
    /// test `WaitingBuffer` -> cached stem attachment deterministically.
    struct ControllableYoutube {
        inner: FakeService,
        cached: Arc<Mutex<Option<PathBuf>>>,
    }

    impl StreamService for ControllableYoutube {
        fn service(&self) -> StreamKind {
            StreamKind::Youtube
        }
        fn account(&self) -> Account {
            self.inner.account()
        }
        fn login(&self, input: LoginInput) -> BoxFuture<'_, Result<(), StreamError>> {
            self.inner.login(input)
        }
        fn logout(&self) {
            self.inner.logout();
        }
        fn search(&self, query: &str) -> BoxFuture<'_, Result<StreamSearch, StreamError>> {
            self.inner.search(query)
        }
        fn track(&self, id: &str) -> BoxFuture<'_, Result<StreamTrack, StreamError>> {
            self.inner.track(id)
        }
        fn album(&self, id: &str) -> BoxFuture<'_, Result<StreamAlbum, StreamError>> {
            self.inner.album(id)
        }
        fn artist(&self, id: &str) -> BoxFuture<'_, Result<StreamArtist, StreamError>> {
            self.inner.artist(id)
        }
        fn playlist(&self, id: &str) -> BoxFuture<'_, Result<StreamPlaylist, StreamError>> {
            self.inner.playlist(id)
        }
        fn find_isrc(&self, isrc: &str) -> BoxFuture<'_, Result<Option<StreamTrack>, StreamError>> {
            self.inner.find_isrc(isrc)
        }
        fn liked(&self) -> BoxFuture<'_, Result<Vec<StreamTrack>, StreamError>> {
            self.inner.liked()
        }
        fn set_liked(&self, id: &str, liked: bool) -> BoxFuture<'_, Result<(), StreamError>> {
            self.inner.set_liked(id, liked)
        }
        fn my_playlists(&self) -> BoxFuture<'_, Result<Vec<StreamPlaylist>, StreamError>> {
            self.inner.my_playlists()
        }
        fn create_playlist(&self, name: &str) -> BoxFuture<'_, Result<String, StreamError>> {
            self.inner.create_playlist(name)
        }
        fn playlist_edit(
            &self,
            id: &str,
            add: &[String],
            remove: &[String],
        ) -> BoxFuture<'_, Result<Option<String>, StreamError>> {
            self.inner.playlist_edit(id, add, remove)
        }
        fn recent(&self) -> BoxFuture<'_, Result<Vec<Played>, StreamError>> {
            self.inner.recent()
        }
        fn open_audio(&self, id: &str) -> Result<Box<dyn AudioStream>, StreamError> {
            self.inner.open_audio(id)
        }
        fn save_audio(&self, id: &str, dir: &Path) -> BoxFuture<'_, Result<PathBuf, StreamError>> {
            self.inner.save_audio(id, dir)
        }
        fn web_url(&self, kind: EntityKind, id: &str) -> String {
            self.inner.web_url(kind, id)
        }
        fn cached_file(&self, _id: &str) -> Option<PathBuf> {
            self.cached.lock().unwrap_or_else(|e| e.into_inner()).clone()
        }
    }

    #[test]
    fn stream_track_waits_for_buffer_then_attaches_when_cached_file_arrives() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let lib_dir = dir.path().join("lib");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&lib_dir).unwrap();

        let lib = Library::open_in_memory().unwrap();
        let artist = lib.upsert_artist(&Artist::new("Stream Artist")).unwrap();
        let credit = ArtistCredit::single("Stream Artist", Some(artist.id));
        let mut t = Track::new("Buffered Song", credit);
        t.duration_ms = Some(180_000);
        let t = lib.upsert_track(&t).unwrap();
        lib.add_source(&Source::new(t.id, SourceKind::Youtube, "vid-123", Codec::Opus))
            .unwrap();

        let stream_file = data_dir.join("vid-123.webm");
        std::fs::write(&stream_file, b"complete-cached-youtube-audio-bytes").unwrap();
        let expected_stems =
            seed_cached_stems(&data_dir, t.id, &stream_file, StemModelUsed::KimVocal2, None);

        let cached_slot = Arc::new(Mutex::new(None::<PathBuf>));
        let yt = Arc::new(ControllableYoutube {
            inner: FakeService::youtube(),
            cached: Arc::clone(&cached_slot),
        });
        let mock = KaraokeMockPlayback::default();
        let rt = start_test_runtime(
            &data_dir,
            RuntimeConfig {
                library: lib,
                streams: vec![yt],
                library_dir: lib_dir,
                prefs: v::Prefs {
                    stream_cache_mb: 500,
                    ..v::Prefs::default()
                },
                prefs_path: Some(data_dir.join("prefs.json")),
                settings_path: None,
                import: None,
            },
            mock.clone(),
        );

        rt.send(v::Command::PlayTracks {
            tracks: vec![t.id],
            start: 0,
            context: v::QueueOrigin::Library,
        });
        wait_until("stream track plays", Duration::from_secs(5), || {
            mock.state().played.len() == 1
        });

        rt.send(v::Command::KaraokeToggle);
        if RUNTIME_AVAILABLE {
            wait_until("waiting buffer phase", Duration::from_secs(5), || {
                rt.state().karaoke.phase == v::KaraokePhase::WaitingBuffer
            });

            *cached_slot.lock().unwrap() = Some(stream_file);
            wait_until("buffer poll attaches cached stems", Duration::from_secs(6), || {
                matches!(
                    rt.state().karaoke.phase,
                    v::KaraokePhase::Ready {
                        model: v::StemModelUsed::KimVocal2,
                        ..
                    }
                )
            });
            assert_eq!(mock.state().attached.len(), 1);
            assert_eq!(mock.state().attached[0].1, expected_stems.inst_path);
            assert_eq!(mock.state().attached[0].2, expected_stems.vocals_path);
        }
    }

    #[test]
    fn pending_work_preserves_unload_gpu_when_foreground_arrives() {
        let (tx, _rx) = crossbeam_channel::unbounded();
        let mut pending = PendingWork::default();
        pending.push(WorkerCmd::UnloadGpu, &tx);
        pending.push(
            WorkerCmd::Foreground(FgJob {
                gen_id: 1,
                entry_id: 1,
                track: TrackId::new(),
                track_key: "k".into(),
                source_path: PathBuf::from("song.flac"),
                start_pos_s: 0.0,
                opts: SeparationOptions::default(),
                save_after: false,
                offline: true,
                available: false,
                locale: Locale::En,
            }),
            &tx,
        );
        assert!(
            pending.unload_gpu_requested,
            "Foreground arrival must not discard pending GpuArbiter eviction"
        );
    }

    #[test]
    fn acquire_heavy_foreground_unloads_resident_gpu_to_break_abba_deadlock() {
        let dir = tempfile::tempdir().unwrap();
        let heavy = Arc::new(crate::quiet::Heavy::new());
        let arbiter = Arc::new(GpuArbiter::new());
        let (tx, _rx) = crossbeam_channel::unbounded();
        let evict_flag = Arc::new(AtomicBool::new(false));
        let evict_cb_flag = Arc::clone(&evict_flag);
        arbiter.register_evictor(
            GpuOwner::Stems,
            Arc::new(move || {
                evict_cb_flag.store(true, Ordering::Release);
            }),
        );

        // Leave Stems marked GPU-resident (dropped lease, warm VRAM session).
        let stems_lease = arbiter.acquire(GpuOwner::Stems, &|| false).unwrap();
        drop(stems_lease);
        assert_eq!(arbiter.resident(), Some(GpuOwner::Stems));

        // Another heavy job holds `heavy` first and then blocks on
        // `arbiter.acquire(Align)` waiting for Stems to evict VRAM.
        let (heavy_ready_tx, heavy_ready_rx) = crossbeam_channel::bounded(1);
        let align_done = Arc::new(AtomicBool::new(false));
        let align_done_t = Arc::clone(&align_done);
        let heavy_t = Arc::clone(&heavy);
        let arbiter_t = Arc::clone(&arbiter);
        let align_thread = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            let turn = heavy_t
                .acquire_foreground("test-align", || Instant::now() >= deadline)
                .expect("acquire heavy");
            let _ = heavy_ready_tx.send(());
            let lease = arbiter_t
                .acquire(GpuOwner::Align, &|| Instant::now() >= deadline)
                .expect("Stems must unload GPU before blocking on heavy()");
            align_done_t.store(true, Ordering::Release);
            lease.release_unloaded();
            turn.release(Duration::ZERO);
        });
        heavy_ready_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("align thread acquired heavy");

        let mut env = WorkerEnv {
            cache: StemCache::new(dir.path().join("stems")),
            catalog: Catalog::new(dir.path().join("models")),
            separator: StemSeparator::new(Catalog::new(dir.path().join("models"))),
            fp_cache: FingerprintCache::default(),
            tx,
            fg_gen: Arc::new(AtomicU64::new(1)),
            bg_gen: Arc::new(AtomicU64::new(0)),
            fg_save_flag: Arc::new(AtomicBool::new(false)),
            live_pos_ms: Arc::new(AtomicU64::new(0)),
            gpu_evict_requested: evict_flag,
            stop: Arc::new(AtomicBool::new(false)),
            last_reported_model: Arc::new(Mutex::new(None)),
        };

        let deadline = Instant::now() + Duration::from_secs(5);
        let turn = env
            .acquire_heavy_foreground_with(&heavy, &arbiter, "karaoke", &|| {
                Instant::now() >= deadline
            })
            .expect("must not deadlock acquiring heavy turn");
        turn.release(Duration::ZERO);

        align_thread.join().unwrap();
        assert!(align_done.load(Ordering::Acquire));
    }

    #[test]
    fn fg_identity_matches_same_track_restart_and_rejects_other_tracks() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, _rx) = crossbeam_channel::unbounded();
        let mut ks = KaraokeState::new(
            dir.path().join("stems"),
            dir.path().join("models"),
            tx,
        );
        ks.active = true;
        let gen_id = ks.bump_fg();
        let track_a = TrackId::new();
        let track_b = TrackId::new();
        ks.fg_job = Some(FgIdentity {
            gen_id,
            origin_entry_id: 10,
            track: track_a,
            source_path: PathBuf::from("a.flac"),
            model_pref: astems::StemModelPref::Auto,
        });

        // Same entry_id (e.g. Repeat One) matches directly.
        assert_eq!(
            ks.matches_fg(gen_id, 10, Some(Entry { id: 10, track: track_a })),
            Some(10)
        );
        // New entry_id for the exact same track (e.g. Repeat All / re-click)
        // still matches the in-flight job and returns the new live entry_id!
        assert_eq!(
            ks.matches_fg(gen_id, 10, Some(Entry { id: 42, track: track_a })),
            Some(42)
        );
        // A different track never matches.
        assert_eq!(
            ks.matches_fg(gen_id, 10, Some(Entry { id: 43, track: track_b })),
            None
        );
        // Stale gen_id never matches.
        assert_eq!(
            ks.matches_fg(gen_id + 1, 10, Some(Entry { id: 42, track: track_a })),
            None
        );
    }

    #[test]
    fn api_poll_stale_respects_threshold() {
        let now = now_unix_ms();
        let fresh = AtomicU64::new(now);
        assert!(!api_poll_stale(&fresh));

        let unset = AtomicU64::new(0);
        assert!(!api_poll_stale(&unset));

        let expired = AtomicU64::new(now.saturating_sub(API_POLL_STALE_MS + 1_000));
        assert!(api_poll_stale(&expired));
    }

    #[test]
    fn cached_track_restart_reattaches_immediately_and_api_cancel_is_safe() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let lib_dir = dir.path().join("lib");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&lib_dir).unwrap();

        let lib = Library::open_in_memory().unwrap();
        let tracks = make_local_tracks(&lib, &lib_dir, 1);
        let c0 = seed_cached_stems(&data_dir, tracks[0].0, &tracks[0].1, StemModelUsed::KimVocal2, None);

        let mock = KaraokeMockPlayback::default();
        let rt = start_test_runtime(
            &data_dir,
            RuntimeConfig {
                library: lib,
                streams: Vec::new(),
                library_dir: lib_dir,
                prefs: v::Prefs::default(),
                prefs_path: Some(data_dir.join("prefs.json")),
                settings_path: None,
                import: None,
            },
            mock.clone(),
        );

        rt.send(v::Command::PlayTracks {
            tracks: vec![tracks[0].0],
            start: 0,
            context: v::QueueOrigin::Library,
        });
        wait_until("track 0 plays", Duration::from_secs(5), || {
            mock.state().played.len() == 1
        });
        rt.send(v::Command::KaraokeToggle);
        wait_until("track 0 ready", Duration::from_secs(5), || {
            matches!(rt.state().karaoke.phase, v::KaraokePhase::Ready { .. })
        });
        assert_eq!(mock.state().attached.len(), 1);

        // Restart the same track (allocating a brand-new queue entry_id).
        // Because stems are already in `known_stems`, `start()` passes them
        // directly into `play(..., Some(stems))` with zero `Separating` flash.
        rt.send(v::Command::PlayTracks {
            tracks: vec![tracks[0].0],
            start: 0,
            context: v::QueueOrigin::Library,
        });
        wait_until("restarted track starts directly with cached stems", Duration::from_secs(5), || {
            mock.state().played.len() == 2
                && matches!(rt.state().karaoke.phase, v::KaraokePhase::Ready { .. })
        });
        assert_eq!(
            mock.state().played[1].stems.as_ref(),
            Some(&PlayStems::new(c0.inst_path, c0.vocals_path))
        );

        // Cancelling a non-existent / already-cached API stem job is a safe no-op.
        rt.send(v::Command::ApiKaraokeCancel(tracks[0].0));
        rt.send(v::Command::Seek(Duration::from_secs(12)));
        wait_until("karaoke stays ready after seek and api cancel", Duration::from_secs(3), || {
            matches!(rt.state().karaoke.phase, v::KaraokePhase::Ready { .. })
        });
    }

    #[test]
    fn same_track_restart_preserves_in_flight_progressive_stems_and_commits_cache() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let lib_dir = dir.path().join("lib");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&lib_dir).unwrap();

        let lib = Library::open_in_memory().unwrap();
        let tracks = make_local_tracks(&lib, &lib_dir, 1);
        let cached = seed_cached_stems(&data_dir, tracks[0].0, &tracks[0].1, StemModelUsed::KimVocal2, None);
        let cache = StemCache::from_data_dir(&data_dir);

        let mock = KaraokeMockPlayback::default();
        let state = Arc::new(parking_lot::RwLock::new(v::ViewState::default()));
        let (in_tx, _in_rx) = crossbeam_channel::unbounded();
        let mut w = Worker::new_with(
            RuntimeConfig {
                library: lib,
                streams: Vec::new(),
                library_dir: lib_dir,
                prefs: v::Prefs::default(),
                prefs_path: Some(data_dir.join("prefs.json")),
                settings_path: None,
                import: None,
            },
            Box::new(mock.clone()),
            Arc::clone(&state),
            Arc::new(|| {}),
            in_tx,
            test_options(&data_dir),
        );

        w.offline = true;
        w.karaoke.available = false;
        w.play_tracks(&[tracks[0].0], Some(0), v::QueueOrigin::Library);
        let entry1 = w.playing.expect("first entry").id;
        w.karaoke.active = true;
        w.karaoke.active_entry = Some(entry1);
        let gen_id = w.karaoke.bump_fg();
        w.karaoke.fg_job = Some(FgIdentity {
            gen_id,
            origin_entry_id: entry1,
            track: tracks[0].0,
            source_path: tracks[0].1.clone(),
            model_pref: to_align_pref(w.state.read().prefs.karaoke_model),
        });

        // Chunk 0 is ready, chunk 1 is still separating on CPU (50% done).
        let stems = ProgressiveStems::new(44_100, 44_100 * 16, 44_100 * 8);
        stems.push_chunk(
            0,
            0,
            vec![0.1; 44_100 * 8],
            vec![0.1; 44_100 * 8],
            vec![0.2; 44_100 * 8],
            vec![0.2; 44_100 * 8],
        );
        w.karaoke_msg(Msg::ProgressiveReady {
            gen_id,
            entry_id: entry1,
            key: cached.key.clone(),
            stems: Arc::clone(&stems),
            model: v::StemModelUsed::KimVocal2,
            fallback: None,
            streaming_progress: 0.5,
        });
        {
            let st = mock.state();
            assert_eq!(st.progressive_attached.len(), 1);
            assert_eq!(st.progressive_attached[0].0, entry1);
            assert!(Arc::ptr_eq(&st.progressive_attached[0].1, &stems));
        }

        // Seeking into unseparated chunk 1 requests priority for chunk 1.
        w.karaoke_on_seek(Duration::from_secs(10));
        assert_eq!(stems.take_priority_chunk(), Some(1));

        // Restarting the exact same track creates a new entry_id (`entry2`),
        // but MUST keep the in-flight job alive and immediately reattach chunk 0.
        w.play_tracks(&[tracks[0].0], Some(0), v::QueueOrigin::Library);
        let entry2 = w.playing.expect("restarted entry").id;
        assert_ne!(entry1, entry2);
        assert!(
            !stems.is_cancelled(),
            "same-track restart must not cancel in-flight ProgressiveStems"
        );
        assert_eq!(
            w.karaoke.fg_current(),
            gen_id,
            "same-track restart must not bump fg_gen and kill separation"
        );
        {
            let st = mock.state();
            assert_eq!(st.progressive_attached.len(), 2);
            assert_eq!(st.progressive_attached[1].0, entry2);
            assert!(Arc::ptr_eq(&st.progressive_attached[1].1, &stems));
        }
        assert!(matches!(
            state.read().karaoke.phase,
            v::KaraokePhase::Ready {
                model: v::StemModelUsed::KimVocal2,
                ..
            }
        ));

        // When the original job finishes and emits StemsCached with `entry1`,
        // `matches_fg` routes it to `entry2` and upgrades to cached Opus stems!
        let pin = cache.pin(&cached.key).unwrap();
        let stats = cache.stats();
        w.karaoke_msg(Msg::StemsCached {
            gen_id,
            entry_id: entry1,
            track_key: tracks[0].0.to_string(),
            source_path: tracks[0].1.clone(),
            cached: cached.clone(),
            pin,
            stats,
        });
        assert_eq!(state.read().karaoke.streaming_progress, None);
        assert_eq!(mock.state().attached.len(), 1);
        assert_eq!(mock.state().attached[0].0, entry2);
        assert_eq!(mock.state().attached[0].1, cached.inst_path);
    }

    #[test]
    fn api_cancel_and_retry_job_id_prevents_stale_cancel_clobbering_new_job() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let lib_dir = dir.path().join("lib");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&lib_dir).unwrap();

        let lib = Library::open_in_memory().unwrap();
        let tracks = make_local_tracks(&lib, &lib_dir, 1);
        let track = tracks[0].0;
        let cached = seed_cached_stems(&data_dir, track, &tracks[0].1, StemModelUsed::KimVocal2, None);

        let mock = KaraokeMockPlayback::default();
        let state = Arc::new(parking_lot::RwLock::new(v::ViewState::default()));
        state.write().prefs.karaoke_cache_mb = v::KARAOKE_CACHE_MB_OFF;
        let (in_tx, _in_rx) = crossbeam_channel::unbounded();
        let mut w = Worker::new_with(
            RuntimeConfig {
                library: lib,
                streams: Vec::new(),
                library_dir: lib_dir,
                prefs: v::Prefs {
                    karaoke_cache_mb: v::KARAOKE_CACHE_MB_OFF,
                    ..v::Prefs::default()
                },
                prefs_path: Some(data_dir.join("prefs.json")),
                settings_path: None,
                import: None,
            },
            Box::new(mock),
            Arc::clone(&state),
            Arc::new(|| {}),
            in_tx,
            test_options(&data_dir),
        );

        // Simulate job #1 Preparing -> cancelled -> job #2 Preparing.
        let job1 = w.karaoke.bump_api_job();
        w.karaoke.api_controls.insert(
            track,
            ApiJobControl {
                job_id: job1,
                cancel: Arc::new(AtomicBool::new(false)),
                last_polled_ms: Arc::new(AtomicU64::new(now_unix_ms())),
            },
        );
        w.karaoke.api_jobs.insert(
            track,
            ApiJobState::Preparing {
                job_id: job1,
                progress: 0.25,
                model: v::StemModelUsed::KimVocal2,
            },
        );

        w.api_karaoke_cancel(track);
        assert!(!w.karaoke.api_jobs.contains_key(&track));
        assert!(!w.karaoke.api_controls.contains_key(&track));

        // Phone immediately retries (`job2`).
        let job2 = w.karaoke.bump_api_job();
        w.karaoke.api_controls.insert(
            track,
            ApiJobControl {
                job_id: job2,
                cancel: Arc::new(AtomicBool::new(false)),
                last_polled_ms: Arc::new(AtomicU64::new(now_unix_ms())),
            },
        );
        w.karaoke.api_jobs.insert(
            track,
            ApiJobState::Preparing {
                job_id: job2,
                progress: 0.0,
                model: v::StemModelUsed::KimVocal2,
            },
        );

        // Late Cancelled and Failed from `job1` MUST NOT touch `job2`!
        w.karaoke_msg(Msg::ApiPrepareCancelled { job_id: job1, track });
        w.karaoke_msg(Msg::ApiPrepareFailed {
            job_id: job1,
            track,
            message: "stale".into(),
        });
        assert!(
            matches!(
                w.karaoke.api_jobs.get(&track),
                Some(ApiJobState::Preparing { job_id, .. }) if *job_id == job2
            ),
            "stale cancel/fail from job1 must not clobber job2"
        );
        assert_eq!(w.karaoke.api_controls.get(&track).map(|c| c.job_id), Some(job2));

        // When `job2` finishes with a pin, `karaoke_cache_mb = Off` pruning
        // MUST NOT delete the `.opus` files before the phone downloads them!
        let pin = w.karaoke.cache.pin(&cached.key).ok();
        let stats = w.karaoke.cache.stats();
        w.karaoke_msg(Msg::ApiPrepareReady {
            job_id: job2,
            track,
            track_key: track.to_string(),
            source_path: tracks[0].1.clone(),
            cached: cached.clone(),
            pin,
            stats,
        });
        w.karaoke_prune_if_cache_off();
        assert!(
            cached.inst_path.is_file() && cached.vocals_path.is_file(),
            "ApiJobState::Ready pin must protect stems from Off-cache pruning"
        );

        // Explicit user cache clear (`karaoke_clear_cache` / Storage Center cleanup)
        // MUST preserve freshly-ready Mesh stems still inside their download lease
        // (so an in-flight peer download never hits 404), then reclaim them once
        // the lease expires (while still keeping active `Preparing` jobs).
        let other_track = TrackId::new();
        w.karaoke.api_jobs.insert(
            other_track,
            ApiJobState::Preparing {
                job_id: 99,
                progress: 0.5,
                model: v::StemModelUsed::RoFormer,
            },
        );
        w.karaoke_clear_cache();
        assert!(
            w.karaoke.api_jobs.contains_key(&track) && cached.inst_path.is_file(),
            "active download lease must protect freshly-ready Mesh stems during cache clear"
        );

        let expired = Instant::now();
        if let Some(ApiJobState::Ready { pin_until, .. }) = w.karaoke.api_jobs.get_mut(&track) {
            *pin_until = expired;
        }
        w.karaoke_clear_cache();
        assert!(
            !w.karaoke.api_jobs.contains_key(&track),
            "expired API job pin must be cleared on explicit cache clear"
        );
        assert!(
            matches!(
                w.karaoke.api_jobs.get(&other_track),
                Some(ApiJobState::Preparing { job_id: 99, .. })
            ),
            "in-flight Preparing API job must be preserved on cache clear"
        );
        assert!(
            !cached.inst_path.is_file(),
            "unpinned Mesh-served stems must be deleted on explicit cache clear"
        );
    }

    #[test]
    fn off_cache_eviction_waits_for_retiring_pin_grace_before_pruning() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let lib_dir = dir.path().join("lib");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&lib_dir).unwrap();

        let lib = Library::open_in_memory().unwrap();
        let tracks = make_local_tracks(&lib, &lib_dir, 1);
        let track = tracks[0].0;
        let cached =
            seed_cached_stems(&data_dir, track, &tracks[0].1, StemModelUsed::KimVocal2, None);

        let mock = KaraokeMockPlayback::default();
        let state = Arc::new(parking_lot::RwLock::new(v::ViewState::default()));
        state.write().prefs.karaoke_cache_mb = v::KARAOKE_CACHE_MB_OFF;
        let (in_tx, _in_rx) = crossbeam_channel::unbounded();
        let mut w = Worker::new_with(
            RuntimeConfig {
                library: lib,
                streams: Vec::new(),
                library_dir: lib_dir,
                prefs: v::Prefs {
                    karaoke_cache_mb: v::KARAOKE_CACHE_MB_OFF,
                    ..v::Prefs::default()
                },
                prefs_path: Some(data_dir.join("prefs.json")),
                settings_path: None,
                import: None,
            },
            Box::new(mock),
            Arc::clone(&state),
            Arc::new(|| {}),
            in_tx,
            test_options(&data_dir),
        );

        let pin = w.karaoke.cache.pin(&cached.key).unwrap();
        let stats = w.karaoke.cache.stats();
        w.karaoke.apply_stats(stats);
        w.karaoke.active = true;
        w.karaoke.attached_entry = Some(1);
        w.karaoke.pins.insert(
            1,
            PinnedEntry {
                _pin: pin,
                key: cached.key.clone(),
                model: v::StemModelUsed::KimVocal2,
                fallback: None,
                saved: false,
            },
        );

        // Turning karaoke off retires the pin briefly so async `detach_stems`
        // finishes closing file handles before `enforce_budget(0)` deletes files.
        w.karaoke_off();
        assert!(
            cached.inst_path.is_file() && cached.vocals_path.is_file(),
            "retiring pin must protect stems during async detach grace window"
        );
        assert!(w.karaoke.poll_deadline().is_some());

        // Once the grace deadline elapses, `karaoke_poll_buffer` drops the
        // retiring pin and prunes the unpinned Off-cache entry cleanly.
        let expired = Instant::now();
        for (until, _) in &mut w.karaoke.retiring_pins {
            *until = expired;
        }
        w.karaoke_poll_buffer();
        assert!(w.karaoke.retiring_pins.is_empty());
        assert!(
            !cached.inst_path.is_file(),
            "expired retiring pin must allow Off-cache eviction"
        );
    }
}
