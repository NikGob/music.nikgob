//! The runtime between the core services and a design system.
//!
//! One worker thread executes [`Command`]s from the UI against the library,
//! the play queue and the playback backend, and publishes the result into a
//! shared [`ViewState`]. The UI reads that state each frame under a short
//! read lock and never calls the library or the audio engine itself.

#[cfg(feature = "align")]
mod align;
#[cfg(not(feature = "align"))]
#[allow(dead_code)]
mod align {
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::time::Duration;

    use nikgob_core::lyrics::{LyricLine, LyricsSource, LyricsSync};
    use nikgob_core::model::TrackId;

    use crate::Worker;
    use crate::lyrics::Text;

    pub(crate) const MADE_BY: &str = "align-8";

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Timing {
        None,
        Fits,
        Shifted,
        Elsewhere,
    }

    pub(crate) fn plain_lines(text: &str) -> Vec<LyricLine> {
        text.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .filter(|l| !(l.starts_with('[') && l.ends_with(']')))
            .map(|l| LyricLine::new(Duration::ZERO, l))
            .collect()
    }

    pub(crate) fn to_lines(lines: &[LyricLine]) -> Vec<LyricLine> {
        lines.iter().map(|l| LyricLine { words: Vec::new(), ..l.clone() }).collect()
    }

    pub(crate) struct AlignText {
        pub(crate) source: LyricsSource,
        pub(crate) lines: Vec<LyricLine>,
        pub(crate) timed: bool,
        pub(crate) hash: String,
    }

    pub(crate) enum Msg {
        Kept { track: TrackId, result: Result<Text, String> },
        KeptOwn { track: TrackId, result: Result<Text, String> },
        SongSaved { track: TrackId, result: Result<PathBuf, String> },
    }

    #[derive(Default)]
    pub(crate) struct AlignService {
        pub(crate) tag_later: HashMap<TrackId, (PathBuf, crate::lyrics_keep::Keep)>,
        pub(crate) after_import: HashMap<TrackId, crate::lyrics_keep::Keep>,
        pub(crate) saved_audio: HashMap<PathBuf, TrackId>,
        pub(crate) own_trashed: HashMap<TrackId, (PathBuf, PathBuf)>,
    }

    impl AlignService {
        pub(crate) fn shutdown(&mut self) {}
    }

    impl Worker {
        pub(crate) fn start_align(&mut self) {}
        pub(crate) fn align_settings(&mut self) {}
        pub(crate) fn align_playing(&mut self, _playing: bool) {}
        pub(crate) fn clip_audio(&self, _track: TrackId) -> Option<String> {
            None
        }
        pub(crate) fn check_lyrics(&mut self, _track: TrackId) {}
        pub(crate) fn align_msg(&mut self, m: Msg) {
            match m {
                Msg::Kept { track, result } => self.lyrics_kept(track, result),
                Msg::KeptOwn { track, result } => self.own_lyrics_kept(track, result),
                Msg::SongSaved { track, result } => self.song_saved(track, result),
            }
        }
        pub(crate) fn craft_lyrics(&mut self, _track: TrackId, _source: LyricsSource, _target: LyricsSync, _deep: bool) {}
        pub(crate) fn cancel_craft(&mut self) {}
        pub(crate) fn clear_craft(&mut self) {}
        pub(crate) fn align_model(&mut self, _key: &str, _download: bool) {}
    }
}
mod analysis;
mod api;
mod artist_names;
mod quality;
mod same_audio;
mod better_covers;
#[cfg(feature = "cloud-backup")]
mod cloud_backup;
#[cfg(not(feature = "cloud-backup"))]
#[allow(dead_code)]
mod cloud_backup {
    use nikgob_core::settings::CloudProvider;

    use crate::Worker;

    #[derive(Default)]
    pub(crate) struct CloudBackupKeep;

    impl Worker {
        pub(crate) fn cloud_backup_load(&mut self) {}
        pub(crate) fn cloud_backup_tick(&mut self) {}
        pub(crate) fn cloud_inactive_nodes(&self) -> Vec<String> {
            Vec::new()
        }
        pub(crate) fn cloud_active_node(&self) -> Option<&'static str> {
            None
        }
        pub(crate) fn cloud_active_target_identity(&self) -> Option<String> {
            None
        }
        pub(crate) fn cloud_set_enabled(&mut self, _on: bool) {}
        pub(crate) fn cloud_set_provider(&mut self, _provider: CloudProvider) {}
        pub(crate) fn cloud_set_upload_limit(&mut self, _kbps: u32) {}
        pub(crate) fn cloud_set_rclone_remote(&mut self, _remote: String) {}
        pub(crate) fn cloud_gdrive_sign_in(&mut self, _client_id: String, _client_secret: Option<String>) {}
        pub(crate) fn cloud_gdrive_cancel_sign_in(&mut self) {}
        pub(crate) fn cloud_gdrive_disconnect(&mut self) {}
        pub(crate) fn cloud_backup_cancel(&mut self) {}
        pub(crate) fn cloud_backup_sync_now(&mut self) {}
        pub(crate) fn cloud_backup_restore(&mut self, _hash: String) {}
        pub(crate) fn cloud_verify_for_release(
            &mut self,
            _hashes: Vec<String>,
            done: impl FnOnce(&mut Worker, std::collections::HashSet<String>, Option<String>) + Send + 'static,
        ) {
            done(self, std::collections::HashSet::new(), None);
        }
    }
}
mod cover_refresh;
mod stream_covers;
mod convert;
mod enrich;
mod gain;
mod hd_covers;
mod heap;
pub use heap::{release_thread_memory, tune_allocator};
mod home;
mod home_build;
mod home_feed;
mod home_v2;
mod import;
#[cfg(feature = "downloads")]
mod inbox_torrents;
mod library_load;
mod library_search;
mod logs_export;
mod lyrics;
mod mesh;
mod connect;
mod replica;
mod lyrics_keep;
mod playlist_cover;
mod recs;
mod running;
mod search;
#[cfg(feature = "downloads")]
mod soulseek;
#[cfg(not(feature = "downloads"))]
#[allow(dead_code)]
mod soulseek {
    use std::collections::HashMap;
    use std::path::PathBuf;

    use nikgob_core::source::Offer;
    use nikgob_view as v;

    use crate::Worker;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum SlskPhase {
        Queued(Option<u32>),
        Connecting,
        Transferring { bps: u64 },
    }

    pub(crate) struct SoulseekService;

    impl SoulseekService {
        pub(crate) fn new(_library_dir: PathBuf, _state_dir: Option<PathBuf>) -> Self {
            Self
        }
        pub(crate) fn with_downloads_dir(self, _dir: Option<PathBuf>) -> Self {
            self
        }
        pub(crate) fn phases(&self) -> HashMap<PathBuf, SlskPhase> {
            HashMap::new()
        }
        pub(crate) fn shutdown(&mut self) {}
    }

    pub(crate) fn folder_listing(_offer: &Offer) -> Option<Vec<(String, Option<u32>)>> {
        None
    }

    impl Worker {
        pub(crate) fn soulseek_apply(&mut self) {}
        pub(crate) fn set_soulseek(&mut self, _form: v::SoulseekForm) {}
        pub(crate) fn set_soulseek_slots(&mut self, _n: u32) {}
        pub(crate) fn set_soulseek_share(&mut self, _share: bool, _upload_limit_kbps: u32) {}
    }
}
mod quiet;
pub use quiet::set_enabled as set_background_quiet;
mod tags;
#[cfg(feature = "downloads")]
mod torrents;
#[cfg(not(feature = "downloads"))]
#[allow(dead_code)]
mod torrents {
    use std::collections::{HashMap, HashSet};
    use std::path::PathBuf;

    use nikgob_core::indexer::TorrentPayload;
    use nikgob_core::model::{Download, WishlistId};
    use nikgob_view::{self as v, Command};

    use crate::Worker;

    pub(crate) struct Added;
    pub(crate) type NotAdded = (String, Option<PathBuf>, Option<WishlistId>);

    pub(crate) struct TorrentFile {
        pub(crate) index: usize,
        pub(crate) path: String,
        pub(crate) size: u64,
    }

    pub(crate) struct TorrentMeta {
        pub(crate) info_hash: String,
        pub(crate) files: Vec<TorrentFile>,
    }

    pub(crate) struct Torrents {
        pub(crate) cleaning: bool,
        pub(crate) imports_after: Vec<crate::import::LaterImport>,
        pub(crate) move_after: Option<PathBuf>,
        pub(crate) shown: bool,
    }

    impl Torrents {
        pub(crate) fn new(_state_dir: PathBuf, _offline: bool) -> Self {
            Self { cleaning: false, imports_after: Vec::new(), move_after: None, shown: false }
        }
        pub(crate) fn is_starting(&self) -> bool {
            false
        }
        pub(crate) fn has_pending_add(&self, _id: WishlistId) -> bool {
            false
        }
        pub(crate) fn live_torrent_hashes(
            &self,
            _downloads: &HashMap<String, Download>,
        ) -> Option<(HashSet<String>, HashSet<String>)> {
            None
        }
    }

    impl Worker {
        pub(crate) fn resume_torrents(&mut self) {}
        pub(crate) fn resume_online_torrents(&mut self) {}
        pub(crate) fn quiet_torrents_if_not_downloading(&mut self) {}
        pub(crate) fn torrent_command(&mut self, _c: Command) {}
        pub(crate) fn payload_fetched(
            &mut self,
            _result: usize,
            _r: Result<TorrentPayload, String>,
            _then: Box<dyn FnOnce(&mut Worker, TorrentPayload) + Send>,
        ) {}
        pub(crate) fn add_payload_for(
            &mut self,
            _p: TorrentPayload,
            _files: Option<Vec<usize>>,
            _magnet: Option<String>,
            _wish: Option<WishlistId>,
        ) {}
        pub(crate) fn torrent_added(&mut self, _r: Result<Added, NotAdded>) {}
        pub(crate) fn poll_torrents(&mut self) {}
        pub(crate) fn relocalize_torrents(&mut self) {}
        pub(crate) fn load_torrent_history(&mut self) {}
        pub(crate) fn torrent_cleanup_done(&mut self, _left: Vec<(String, Vec<PathBuf>)>) {}
        pub(crate) fn torrent_prefs(&mut self, _p: &v::Prefs) {}
        pub(crate) fn shutdown_torrents(&mut self) {}
    }
}
pub mod queue;
mod session;
#[cfg(feature = "downloads")]
mod sharing;
#[cfg(not(feature = "downloads"))]
#[allow(dead_code)]
mod sharing {
    use std::path::Path;

    use crate::Worker;

    pub(crate) struct SlskPoll;

    pub(crate) struct Sharing;

    impl Sharing {
        pub(crate) fn new(_dir: Option<&Path>) -> Self {
            Self
        }
        pub(crate) fn save(&mut self, _force: bool) {}
    }

    impl Worker {
        pub(crate) fn poll_share(&mut self) {}
        pub(crate) fn share_polled(&mut self, _p: SlskPoll) {}
    }
}
mod sleep;
mod stats;
#[cfg(feature = "align")]
mod stems;
#[cfg(not(feature = "align"))]
#[path = "stems_remote.rs"]
mod stems;
mod storage;
mod db_copy;
mod duck;
pub use duck::DUCK_RESTORE_FADE;
#[cfg(feature = "align")]
mod sound_model;
#[cfg(not(feature = "align"))]
#[allow(dead_code)]
mod sound_model {
    use std::path::PathBuf;
    use std::sync::atomic::AtomicBool;

    use nikgob_recs::{AnalysisError, EMBEDDED_WITH, SoundModel};
    use nikgob_view as v;

    #[derive(Clone, Copy, Debug, PartialEq)]
    pub(crate) enum ModelState {
        Idle,
        Downloading(f32),
        Ready,
        Failed,
    }

    pub(crate) struct Effnet;

    impl Effnet {
        pub(crate) fn new(_models: PathBuf) -> Self {
            Self
        }
        pub(crate) fn ready(&self) -> bool {
            false
        }
        pub(crate) fn state(&self) -> ModelState {
            ModelState::Idle
        }
        pub(crate) fn resting(&self) -> bool {
            false
        }
        pub(crate) fn set_device(&self, _device: v::SoundDevice) {}
        pub(crate) fn download(&self, _stop: &AtomicBool, _tick: &mut dyn FnMut()) -> bool {
            false
        }
        pub(crate) fn loaded(&self) -> Option<bool> {
            None
        }
        pub(crate) fn unload(&self) {}
    }

    impl SoundModel for Effnet {
        fn name(&self) -> &str {
            EMBEDDED_WITH
        }
        fn dim(&self) -> usize {
            1280
        }
        fn sample_rate(&self) -> u32 {
            16_000
        }
        fn embed(&self, _mono: &[f32]) -> Result<Vec<f32>, AnalysisError> {
            Err(AnalysisError::Model("sound model disabled".into()))
        }
        fn embed_with_styles(&self, _mono: &[f32]) -> Result<(Vec<f32>, Option<Vec<f32>>), AnalysisError> {
            Err(AnalysisError::Model("sound model disabled".into()))
        }
    }
}
mod editions;
mod engine;
mod streams;
mod api_types;
mod devices;
mod discord;
mod dispatch;
mod library_ops;
mod playback;
mod prefs_ops;
mod scrobble;
mod tv_pair;
mod update;
#[cfg(test)]
mod perf;
#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use crossbeam_channel::{Receiver, Sender, select, tick};
use nikgob_core::model::{EventContext, EventOrigin, SourceId, SourceKind, TrackId};
use nikgob_core::streaming::{Service as StreamKind, StreamService};
use nikgob_library::Library;
use nikgob_view::{Command, Status, Toast, ViewState};
use parking_lot::RwLock;

pub use api_types::*;
pub use convert::Resolver;
pub use storage::free_bytes;
pub use update::{extract_daemon_binary_from_tar_gz, is_executable_updatable, is_nixos_store_exe};

#[cfg(feature = "perf-bench")]
#[doc(hidden)]
pub mod bench_hooks {
    //! Opt-in hooks for the offline `perf_bench` suite. Never compiled into
    //! normal or release player builds.

    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use parking_lot::Mutex;

    /// One recorded `Worker::publish` lock acquisition: wait to acquire
    /// `RwLock<ViewState>::write()` and duration held before dropping the guard.
    #[derive(Clone, Copy, Debug)]
    pub struct PublishSample {
        pub acquire_us: f64,
        pub hold_us: f64,
    }

    static RECORDING: AtomicBool = AtomicBool::new(false);
    static SAMPLES: Mutex<Vec<PublishSample>> = Mutex::new(Vec::new());

    #[inline]
    pub(crate) fn is_recording() -> bool {
        RECORDING.load(Ordering::Relaxed)
    }

    pub(crate) fn record_publish(acquire: Duration, hold: Duration) {
        SAMPLES.lock().push(PublishSample {
            acquire_us: acquire.as_secs_f64() * 1e6,
            hold_us: hold.as_secs_f64() * 1e6,
        });
    }

    /// Clears previous samples and starts recording every `Worker::publish` call.
    pub fn start_publish_recording() {
        let mut guard = SAMPLES.lock();
        guard.clear();
        if guard.capacity() < 4096 {
            guard.reserve(4096);
        }
        drop(guard);
        RECORDING.store(true, Ordering::Release);
    }

    /// Stops recording and returns all `Worker::publish` samples collected.
    pub fn stop_publish_recording() -> Vec<PublishSample> {
        RECORDING.store(false, Ordering::Release);
        std::mem::take(&mut *SAMPLES.lock())
    }
}

struct RuntimeCacheEntry {
    addr: usize,
    state: std::sync::Weak<RwLock<ViewState>>,
    cache_dir: PathBuf,
}

/// Authoritative `cache_dir` registered per live [`Runtime`] instance, keyed by
/// the pinned heap address of its `ViewState` inside `Arc<RwLock<ViewState>>`
/// alongside a `Weak` guard so dead runtimes are pruned and addresses can never
/// collide across tests or restarts.
static RUNTIME_CACHE_DIRS: parking_lot::Mutex<Vec<RuntimeCacheEntry>> =
    parking_lot::Mutex::new(Vec::new());

fn register_runtime_cache_dir(
    addr: usize,
    state: std::sync::Weak<RwLock<ViewState>>,
    cache_dir: PathBuf,
) {
    let mut map = RUNTIME_CACHE_DIRS.lock();
    map.retain(|e| e.addr != addr && e.state.strong_count() > 0);
    map.push(RuntimeCacheEntry { addr, state, cache_dir });
}

fn unregister_runtime_cache_dir(addr: usize) {
    let mut map = RUNTIME_CACHE_DIRS.lock();
    map.retain(|e| e.addr != addr && e.state.strong_count() > 0);
}

fn runtime_cache_dir_for(addr: usize) -> Option<PathBuf> {
    let mut map = RUNTIME_CACHE_DIRS.lock();
    map.retain(|e| e.state.strong_count() > 0);
    map.iter()
        .find(|e| e.addr == addr && e.state.strong_count() > 0)
        .map(|e| e.cache_dir.clone())
}

impl RuntimeHandle {
    /// Authoritative ephemeral cache directory (`stems/`, `updates/`, `covers/`,
    /// `stems-upload/`) configured for this runtime once the worker has
    /// initialized, or `None` before worker startup finishes.
    pub fn cache_dir(&self) -> Option<PathBuf> {
        let addr = {
            let guard = self.state();
            std::ptr::from_ref(&*guard) as usize
        };
        runtime_cache_dir_for(addr)
    }

    /// Authoritative karaoke stems cache directory (`<cache_dir>/stems`)
    /// configured for this runtime once the worker has initialized.
    pub fn stems_dir(&self) -> Option<PathBuf> {
        self.cache_dir().map(|d| d.join("stems"))
    }
}

/// Safety margin kept free on disk beyond an immediate write size (64 MiB).
pub const DISK_HEADROOM_MARGIN: u64 = 64 * 1024 * 1024;

/// Returns `true` when the filesystem holding `path` (walking up to the
/// nearest existing ancestor) has at least `need_bytes + DISK_HEADROOM_MARGIN`
/// free, or when the OS cannot report free space for `path`.
pub fn has_disk_headroom(path: &std::path::Path, need_bytes: u64) -> bool {
    let mut cur = Some(path);
    while let Some(p) = cur {
        if p.exists() {
            return match storage::free_bytes(p) {
                Some(free) => free >= need_bytes.saturating_add(DISK_HEADROOM_MARGIN),
                None => true,
            };
        }
        cur = p.parent().filter(|parent| !parent.as_os_str().is_empty());
    }
    true
}
pub use import::ImportSetup;
pub use lyrics::memory as lyrics_memory;
pub use nikgob_sources::khinsider::PageBrowser;
pub use recs::{
    HomePreview, ModelPreview, PreviewTile, preview_home, preview_home_with, preview_ready_tiles, preview_replay, preview_replay_with,
    preview_tile_days,
};
pub use nikgob_import::ImportConfig;
pub use nikgob_metadata::{Metadata, MetadataConfig};
pub use streams::{KeptDiscography, SOUNDCLOUD_WINDOW_HINT, StreamSchedule, WINDOW_HINT, WebLogin, WebLoginError, kept_discography, window_hint};
use import::{IMPORT_ID, ImportService, Internal};
use playback::Heard;
use queue::{Entry, Queue};

/// How many of the tracks before the current one the queue view lists.
const HISTORY_SHOWN: usize = 50;
/// The entries kept with who added or picked them before those gone from
/// the queue are let go.
const ENTRY_ACTORS_KEPT: usize = 64;

/// A turn of the worker's loop longer than this is logged: while it lasts
/// no command is answered and no playback event is seen.
const SLOW_TURN: Duration = Duration::from_millis(250);

/// One turn of the worker's loop, timed (see [`SLOW_TURN`]).
#[derive(Default)]
struct Turn {
    began: Option<(Instant, String)>,
    laps: Vec<(&'static str, Instant)>,
}

impl Turn {
    fn begin(&mut self, what: impl FnOnce() -> String) {
        self.began = Some((Instant::now(), what()));
    }

    /// A part of the turn ends here.
    fn lap(&mut self, part: &'static str) {
        self.laps.push((part, Instant::now()));
    }

    fn end(self) {
        let Some((at, what)) = self.began else { return };
        let took = at.elapsed();
        if took < SLOW_TURN {
            return;
        }
        let mut from = at;
        let parts: Vec<String> = self
            .laps
            .iter()
            .map(|(part, to)| {
                let ms = to.duration_since(from).as_millis();
                from = *to;
                format!("{part} {ms} ms")
            })
            .collect();
        let parts = if parts.is_empty() { String::new() } else { format!(" ({})", parts.join(", ")) };
        log::warn!("the player's loop was held for {} ms by {what}{parts}", took.as_millis());
    }
}

/// The first word of a value's `Debug` (an enum's variant), without
/// writing out the rest.
fn head_of(value: &impl std::fmt::Debug) -> String {
    struct Head(String);
    impl std::fmt::Write for Head {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            for c in s.chars() {
                if !(c.is_alphanumeric() || c == '_') || self.0.len() >= 40 {
                    return Err(std::fmt::Error);
                }
                self.0.push(c);
            }
            Ok(())
        }
    }
    let mut head = Head(String::new());
    let _ = std::fmt::write(&mut head, format_args!("{value:?}"));
    head.0
}

/// A toast no snackbar took away is dropped after this long.
const TOAST_KEPT: Duration = Duration::from_secs(60);

/// After we move the position ourselves (seek, start), a report the engine
/// sent before it heard about that can still be on its way: such a far-off
/// report is ignored for this long.
const POSITION_SETTLE: Duration = Duration::from_millis(500);

struct Worker {
    lib: Library,
    res: Resolver,
    playback: engine::Engine,
    state: Arc<RwLock<ViewState>>,
    enrichment_ready: tokio::sync::watch::Sender<bool>,
    wake: Arc<dyn Fn() + Send + Sync>,
    queue: Queue,
    /// What the backend is playing (entry id) and since when.
    playing: Option<Entry>,
    /// The entry we just handed to `playback.play()`: the backend reports
    /// that start too (as `Started` or `TrackChanged`), and it must not be
    /// mistaken for a gapless repeat-one loop of the same entry.
    restarted: Option<u64>,
    status: Status,
    transport: playback::TransportSync,
    position: Duration,
    position_at: Instant,
    /// How fast `position` moves from `position_at` (1 normal; a little off
    /// while it meets the heard position, 0 while the sound stalls).
    rate: f64,
    /// How fast the position of the playing track moves when all is well:
    /// its speed (1 as recorded).
    speed: f64,
    /// The version the playing entry was handed to the engine as, and
    /// whether it keeps its timbre.
    playing_fx: (nikgob_view::SpeedVariant, bool),
    /// The engine's last position report, to tell a stall.
    reported: Option<(u64, Duration)>,
    /// When we last moved `position` ourselves (see [`POSITION_SETTLE`]).
    jumped_at: Instant,
    volume: f32,
    muted: bool,
    /// The queue came back from the last run, paused here; nothing is
    /// loaded in the backend until play (see [`session`]).
    resume_at: Option<Duration>,
    /// The source of the playing entry failed mid-track (entry id, where it
    /// got to): the next one starts there, not from the top.
    failover: Option<(u64, Duration)>,
    /// The entry whose YouTube stream was opened once more after its URLs
    /// kept being refused mid-track (once per entry).
    stream_retried: Option<u64>,
    /// The entry whose DRM-only SoundCloud source went to SoundCloud's own
    /// player (once per entry, see [`OFFICIAL_PLAYER_ROUTE`]).
    official_player_tried: Option<u64>,
    /// Queue generation and entry ids that failed asynchronously since the
    /// last confirmed playback or manual action, bounding error-driven
    /// `skip_forward()` loops under Repeat All / Repeat One.
    async_failures: (u64, std::collections::HashSet<u64>),
    /// `session.json` (volume and queue between runs) and what was last
    /// written to it.
    session_path: Option<PathBuf>,
    session_saved: session::Saver,
    /// Editions of one album found last time (see [`editions`]).
    editions: Vec<nikgob_import::EditionGroup>,
    services: Vec<Box<dyn Service>>,
    toast_id: u64,
    /// What «Очистить» last took out of the queue, for its «Отменить»: the
    /// entry playing then, what was before it and what came after it.
    cleared_queue: Option<(Option<u64>, Vec<TrackId>, Vec<TrackId>)>,
    revision: u64,
    play_context: EventContext,
    /// What the queue plays (`release:<id>`, `playlist:<id>`, a mix, a
    /// radio's seed): the history's `context_id`.
    play_context_id: Option<String>,
    /// The page of the queue the last run left (`release:<id>`…, see
    /// [`context_page`]) and the queue generation it came back in: the
    /// header's link while that queue plays.
    restored_page: Option<(u64, String)>,
    /// Who chose the next start, when the command that starts it knows.
    next_origin: Option<EventOrigin>,
    /// Who started the queue that plays: an API request's token (the voice
    /// assistant, an agent, a guest), `None` the owner. Recorded with each
    /// play of it…
    queue_actor: Option<nikgob_core::settings::ApiActor>,
    /// …but an entry added or picked by someone else plays as them (a
    /// guest's song in the owner's queue is the guest's, the next one the
    /// owner's again)…
    entry_actor: std::collections::HashMap<u64, Option<nikgob_core::settings::ApiActor>>,
    /// …and the playing entry's, from its start.
    play_actor: Option<nikgob_core::settings::ApiActor>,
    /// The queue generation of the last start: a start in another queue
    /// is the user's choice.
    origin_gen: Option<u64>,
    /// The playing entry's end is recorded already.
    ended: bool,
    /// How the playing entry is heard so far (its end's attention and
    /// volume).
    heard: Heard,
    /// Entries «Автовоспроизведение» added to continue an album's world…
    autoplay_entries: std::collections::HashSet<u64>,
    /// …in the queue of this generation (saved with the queue).
    autoplay_gen: Option<u64>,
    /// The prefs changed in a way that is written at the next tick (and at
    /// the end) rather than at once (the shuffle button's rule), or a write
    /// of them failed: written again at the next tick and at the end, until
    /// one succeeds.
    prefs_unsaved: bool,
    /// True while a background `prefs.json` write is in flight.
    prefs_writing: bool,
    /// The last write of the prefs failed (its error was said once).
    prefs_failing: bool,
    prefs_saver: prefs_ops::PrefsSaver,
    prefs_path: Option<PathBuf>,
    settings_path: Option<PathBuf>,
    log_dir: Option<PathBuf>,
    data_dir: PathBuf,
    cache_dir: PathBuf,
    exported_rev: u64,
    last_export: Instant,
    /// Coalescing background userdata exporter (`prefs_ops::UserdataExporter`).
    userdata_exporter: prefs_ops::UserdataExporter,
    /// FIFO background playback event writer (`playback::EventWriter`).
    event_writer: playback::EventWriter,
    /// Monotonic counter for off-thread release tag reads (`library_ops`).
    release_facts_seq: u64,
    /// Monotonic counter for off-thread recording-albums reads (`same_audio`).
    recordings_seq: u64,
    /// Monotonic counter for off-thread listening statistics loads (`stats`).
    stats_seq: u64,
    /// Period currently being loaded by the single active `stats-load` thread.
    stats_in_flight: Option<nikgob_view::StatsPeriod>,
    /// Next stats period coalesced while a `stats-load` thread is already running.
    stats_pending: Option<nikgob_view::StatsPeriod>,
    /// Monotonic counter for off-thread listening history loads (`stats`).
    history_seq: u64,
    /// Whether a `history-load` thread is currently running.
    history_in_flight: bool,
    /// Whether another history load was requested while one was in flight.
    history_pending: bool,
    /// Hard offline switch (tests / forced offline); runtime offline state also
    /// considers `ViewState::network_offline` and `Prefs::offline_mode`.
    offline: bool,
    /// Monotonic counter for off-thread export archive previews (`streams::cold`).
    export_preview_seq: u64,
    import: Option<ImportService>,
    /// Registered streaming services (see [`RuntimeConfig::streams`]).
    streams: Vec<Arc<dyn StreamService>>,
    /// Sources of the playing entry that failed to open, and the one asked
    /// for last (see [`Worker::request`]).
    tried: Vec<SourceId>,
    playing_source: Option<(SourceId, SourceKind)>,
    /// What recent stream items really are, by item id (see
    /// [`PlaybackEvent::Quality`]; the preloaded next one opens early).
    qualities: Vec<(u64, QualityLabel)>,
    indexer: Option<Arc<dyn nikgob_core::indexer::Indexer>>,
    /// Download sources other than the indexer's torrents (khinsider, the
    /// free services, Soulseek), whether on or not.
    sources: Vec<Arc<dyn nikgob_core::source::Source>>,
    /// khinsider, so a webview can be given to it after start.
    khinsider: Option<Arc<nikgob_sources::khinsider::Khinsider>>,
    /// Qobuz, Tidal and Monochrome, so `sources.toml` can change their lists.
    qobuz: Option<Arc<nikgob_sources::qobuz::Qobuz>>,
    tidal: Option<Arc<nikgob_sources::tidal::Tidal>>,
    monochrome: Option<Arc<nikgob_sources::monochrome::Monochrome>>,
    /// «Барахолка», so `sources.toml` can change its sites.
    junkyard: Option<Arc<nikgob_sources::junkyard::Junkyard>>,
    /// `sources.toml`'s mtime when it was last read.
    sources_mtime: Option<SystemTime>,
    /// Last time `sources.toml` was checked for changes (15 s cadence).
    sources_checked: Instant,
    /// True while a `sources.toml` metadata/read task is in flight.
    sources_reloading: bool,
    /// Shared metadata HTTP client pool when `ImportService` is unavailable or
    /// queried with a different contact string.
    metadata_http: Option<(String, nikgob_metadata::Http)>,
    /// True when a remote next track's gapless handover is deferred until the
    /// playing track is active and past the start window (or near its end).
    deferred_next: bool,
    playing_duration: Option<Duration>,
    candidates: Vec<nikgob_core::indexer::Candidate>,
    torrents: torrents::Torrents,
    /// Accounts, stream search and pages, likes sync, wishlist, sharing.
    streaming: streams::Streams,
    /// The background sound analysis and the vector index it fills.
    analysis: analysis::FileAnalysis,
    /// The background spectrum check of the files (fake lossless).
    quality: quality::QualityJob,
    /// Files that hold another song's audio: the background check, the
    /// pairs in «Подтверди», «В файле другая песня».
    same_audio: same_audio::SameAudioJob,
    /// Mixes, radio, discovery (stage 4).
    recs: recs::RecsState,
    /// Albums whose larger cover was looked up in this run.
    hd_asked: hd_covers::Asked,
    /// Albums whose «Обновить обложку» runs.
    cover_refresh: cover_refresh::Busy,
    /// Albums and clips whose real art was looked up in this run.
    better_asked: better_covers::Asked,
    /// Real art of the stream tracks' video thumbnails on screen.
    stream_covers: stream_covers::StreamCovers,
    /// Shared single-permit gate serializing library-wide background enrichment
    /// sweeps (`backfill_lyrics`, `run_photos`, `run_names`, `kick_better_covers`)
    /// so desktop startup does not run 4 network sweeps concurrently.
    enrich_gate: Arc<tokio::sync::Semaphore>,
    /// Deferred online metadata/lyrics/cover fan-out for the currently shown
    /// track, cancelled automatically on rapid Next/Previous skips.
    track_settle: Option<(TrackId, Instant)>,
    /// The album the queue plays (and the queue's generation then, and
    /// whether it plays whole): its tracks the services add later join the
    /// queue when it plays whole; playing the user's songs of it, only a
    /// new one of them does.
    album_queue: Option<(nikgob_core::model::ReleaseId, u64, bool)>,
    /// The Soulseek source (settings.toml `[soulseek]`).
    soulseek: soulseek::SoulseekService,
    /// «Загрузки → Раздача»: speeds and what was given away.
    sharing: sharing::Sharing,
    /// The lyrics aligner's thread.
    align: align::AlignService,
    /// Where its models are downloaded.
    models_dir: Option<PathBuf>,
    align_was_playing: bool,
    /// Session-only karaoke («Караоке») state and stem separation worker.
    karaoke: stems::KaraokeState,
    /// New likes of a large import that wait for their wishlist items
    /// ([`Worker::wish_for_likes`]), and how many items they made so far.
    wishes_later: std::collections::VecDeque<(TrackId, nikgob_core::model::WishlistOrigin)>,
    wishes_made: usize,
    /// The worker's own inbox (for threads started later).
    internal_tx: Sender<Internal>,
    /// The turn of the loop going on, timed: its parts are marked with
    /// [`Turn::lap`] wherever they are ([`SLOW_TURN`]).
    turn: Turn,
    /// The home page's builder thread ([`home_build`]).
    home_build: home_build::HomeBuild,
    /// Work background threads hand back to the loop ([`Later`]).
    later_tx: Sender<Later>,
    later_rx: Receiver<Later>,
    /// The file of the next track whose tags are read off the loop
    /// ([`Worker::read_facts_ahead`]).
    reading_ahead: Option<PathBuf>,
    /// Files' tags read off the loop ([`gain`]).
    facts_reads: gain::FactsReads,
    /// The playing track whose details wait for its file's tags, and that
    /// file ([`Worker::details_after_read`]).
    details_waiting: Option<(PathBuf, TrackId)>,
    /// The library's part of the search, read off the loop ([`library_search`]).
    library_search: library_search::LibrarySearch,
    /// The library's pages, read off the loop ([`library_load`]).
    library_load: library_load::LibraryLoad,
    /// «Таймер сна» ([`sleep`]).
    sleep: sleep::Sleep,
    /// How much the music takes («Загрузки», [`storage`]).
    storage: storage::Storage,
    /// The day's copy of the database next to the masters.
    db_copies: db_copy::DbCopies,
    /// The heavy background passes run ([`RuntimeOptions::background_compute`]).
    compute: bool,
    /// The user data is exported next to the library ([`RuntimeOptions::userdata_export`]).
    /// Export user data to `.musiclib/userdata` (off on headless devices).
    userdata_export: bool,
    /// Deferred cold `--autostart` mode: heavy startup builds, disk scans, and
    /// background compute wait until the window opens or playback/commands wake it.
    autostart_deferred: bool,
    /// Mobile/Android stream-only download mode ([`RuntimeOptions::stream_only_downloads`]):
    /// no FLAC/lossless web sources, torrents, Soulseek, Prowlarr, or quality upgrades.
    pub(crate) stream_only_downloads: bool,
    /// True when hosted by headless `nikgobd` (no GUI views to keep warm).
    pub(crate) headless_daemon: bool,
    /// The sound lowered for a while ([`duck`]).
    duck: duck::DuckState,
    /// The local API's settings and the tokens' uses ([`api`]).
    api: api::ApiKeep,
    /// The owner's devices as kept here ([`mesh`]).
    mesh: mesh::MeshKeep,
    /// Playing on another device ([`connect`]).
    connect: connect::ConnectKeep,
    /// The masters that may go once the devices hold copies ([`replica`]).
    replica: replica::ReplicaKeep,
    /// Native safe-Rust Discord Rich Presence IPC handle.
    discord: discord::DiscordRpc,
    /// ListenBrainz & Last.fm scrobbler and pending offline retry queue.
    scrobble: scrobble::Scrobbler,
    /// GitHub Releases background update checker and asset downloader.
    updater: update::Updater,
    /// Cloud backup worker for lossless FLAC masters ([`cloud_backup`]).
    cloud: cloud_backup::CloudBackupKeep,
    /// Monotonic generation bumped on every user playback intent so stale
    /// asynchronous open-link resolutions never hijack newer choices.
    play_intent_gen: u64,
    /// Monotonic generation for Quick Connect TV pairing requests.
    tv_pair_gen: u64,
    /// Currently running Quick Connect TV pairing task (aborted on cancel or superseding attempt).
    tv_pair_task: Option<tokio::task::JoinHandle<()>>,
    /// Registration key for [`RUNTIME_CACHE_DIRS`], removed on worker drop.
    state_addr: usize,
}

impl Drop for Worker {
    fn drop(&mut self) {
        if let Some(handle) = self.tv_pair_task.take() {
            handle.abort();
        }
        unregister_runtime_cache_dir(self.state_addr);
    }
}

/// Work a background thread hands back to the worker's loop: what it is
/// (a slow turn names it) and what it does there.
pub(crate) struct Later {
    what: &'static str,
    run: Box<dyn FnOnce(&mut Worker) + Send>,
}

impl Later {
    pub(crate) fn new(what: &'static str, run: impl FnOnce(&mut Worker) + Send + 'static) -> Self {
        Self { what, run: Box::new(run) }
    }
}

/// The command changes what comes next in the queue (not a new queue).
fn edits_queue(c: &Command) -> bool {
    matches!(
        c,
        Command::PlayNext(_)
            | Command::Enqueue(_)
            | Command::PlayReleaseNext(_)
            | Command::EnqueueRelease(_)
            | Command::PlayPlaylistNext(_)
            | Command::EnqueuePlaylist(_)
            | Command::PlayArtistNext(_)
            | Command::EnqueueArtist(_)
            | Command::RemoveFromQueue(_)
            | Command::MoveInQueue { .. }
            | Command::ClearQueue
            | Command::UndoClearQueue
            | Command::ToggleShuffle
            | Command::PlayStreamNext(_)
            | Command::EnqueueStream(_)
            | Command::PlayStreamAlbumNext(_)
            | Command::EnqueueStreamAlbum(_)
            | Command::PlayStreamPlaylistNext(_)
            | Command::EnqueueStreamPlaylist(_)
            | Command::PlayStreamArtistNext(_)
            | Command::EnqueueStreamArtist(_)
            | Command::PlayMixNext { .. }
            | Command::EnqueueMix { .. }
    )
}

/// Whether `c` adds songs to the queue that plays (after the current one
/// or at its end), its own entries for who added them
/// ([`Worker::entry_actor`]).
fn adds_to_queue(c: &Command) -> bool {
    matches!(
        c,
        Command::PlayNext(_)
            | Command::Enqueue(_)
            | Command::PlayReleaseNext(_)
            | Command::EnqueueRelease(_)
            | Command::PlayPlaylistNext(_)
            | Command::EnqueuePlaylist(_)
            | Command::PlayArtistNext(_)
            | Command::EnqueueArtist(_)
            | Command::PlayStreamNext(_)
            | Command::EnqueueStream(_)
            | Command::PlayStreamAlbumNext(_)
            | Command::EnqueueStreamAlbum(_)
            | Command::PlayStreamPlaylistNext(_)
            | Command::EnqueueStreamPlaylist(_)
            | Command::PlayStreamArtistNext(_)
            | Command::EnqueueStreamArtist(_)
            | Command::PlayMixNext { .. }
            | Command::EnqueueMix { .. }
    )
}

pub(crate) type StemLink = Arc<dyn Fn(StemOffloadAction) -> bool + Send + Sync>;

enum Msg {
    Cmd(Command),
    Service(Box<dyn Service>),
    Indexer(Arc<dyn nikgob_core::indexer::Indexer>),
    Source(Arc<dyn nikgob_core::source::Source>),
    ShareBase(String),
    GraphMetadata(Box<nikgob_metadata::Metadata>),
    WebLogin(StreamKind, Arc<dyn WebLogin>),
    KhinsiderBrowser(Arc<dyn nikgob_sources::khinsider::PageBrowser>),
    /// The mesh service takes the network commands from now on.
    MeshLink(Arc<dyn Fn(Command) + Send + Sync>),
    /// The forgets still waiting for their snackbar go to the mesh service
    /// now; answered once they are passed on (the mesh is about to stop).
    MeshFlush(Sender<()>),
    /// The mesh service does the network part of playing on another device
    /// from now on.
    ConnectLink(connect::ConnectLink),
    /// The mesh service handles karaoke stem offload jobs from now on.
    StemLink(StemLink),
    Shutdown,
    /// The kind of device this runs on ([`Runtime::set_device_kind`]).
    DeviceKind(nikgob_view::MeshKind),
}

impl Worker {
    #[cfg(test)]
    fn new(
        config: RuntimeConfig,
        playback: Box<dyn Playback>,
        state: Arc<RwLock<ViewState>>,
        wake: Arc<dyn Fn() + Send + Sync>,
        internal: Sender<Internal>,
    ) -> Self {
        Self::new_with(config, playback, state, wake, internal, RuntimeOptions::default())
    }

    fn new_with(
        config: RuntimeConfig,
        playback: Box<dyn Playback>,
        state: Arc<RwLock<ViewState>>,
        wake: Arc<dyn Fn() + Send + Sync>,
        internal: Sender<Internal>,
        options: RuntimeOptions,
    ) -> Self {
        let stream_only_downloads = options.stream_only_downloads;
        let headless_daemon = options.headless_daemon;
        let (torrent_state, torrent_offline) = config
            .import
            .as_ref()
            .map(|i| (i.torrent_state_dir.clone(), i.torrent_offline))
            .unwrap_or_default();
        let slsk_state = config.import.as_ref().map(|i| i.torrent_state_dir.with_file_name("soulseek"));
        let sharing = sharing::Sharing::new(config.import.as_ref().and_then(|i| i.torrent_state_dir.parent()));
        let soulseek = soulseek::SoulseekService::new(config.library_dir.clone(), slsk_state)
            .with_downloads_dir(config.import.as_ref().map(|i| i.config.downloads_dir.clone()));
        let streaming = streams::Streams::new(internal.clone());
        let analysis = analysis::FileAnalysis::new(internal.clone());
        let quality = quality::QualityJob::new(internal.clone());
        let same_audio = same_audio::SameAudioJob::new(internal.clone());
        let recs = recs::RecsState::new(internal.clone());
        let models_dir = config.import.as_ref().and_then(|i| i.models_dir.clone());
        let data_dir = options
            .data_dir
            .clone()
            .unwrap_or_else(|| config.library_dir.join(".musiclib"));
        let cache_dir = options
            .cache_dir
            .clone()
            .unwrap_or_else(|| data_dir.join("cache"));
        let state_addr = {
            let guard = state.read();
            std::ptr::from_ref(&*guard) as usize
        };
        register_runtime_cache_dir(state_addr, Arc::downgrade(&state), cache_dir.clone());
        let karaoke_models_dir = models_dir.clone().unwrap_or_else(|| data_dir.join("models"));
        let updates_dir = cache_dir.join("updates");
        let home_keep_path = if options.cache_dir.is_some() || config.prefs_path.is_some() {
            Some(cache_dir.join("home.json"))
        } else {
            None
        };
        let stems_dir = cache_dir.join("stems");
        if let Some(config_dir) = config.prefs_path.as_deref().and_then(std::path::Path::parent)
            && config_dir != data_dir
            && config_dir != cache_dir
        {
            migrate_legacy_config_caches(config_dir, &stems_dir, &updates_dir, home_keep_path.as_deref());
        }
        // Clean up any stale RustyPipe debug dump folder from earlier versions.
        let stale_rp_reports = data_dir.join("youtube").join("rustypipe_reports");
        if stale_rp_reports.is_dir() {
            let _ = std::fs::remove_dir_all(&stale_rp_reports);
        }
        let (upd_etag, upd_skipped) = update::load_updater_meta(&config.library);
        let updater = update::Updater::new(
            updates_dir, upd_etag, upd_skipped, options.headless_daemon, config.prefs.auto_update,
        );
        let internal_tx = internal.clone();
        let import_online = {
            let s = state.read();
            !s.network_metered && config.prefs.allow_bg_enrichment() && !config.prefs.offline_mode && !s.network_offline
        };
        let import = config
            .import
            .and_then(|setup| ImportService::start(setup, config.library.clone(), internal, import_online));
        let mut playback = playback;
        nikgob_core::i18n::apply_pref(config.prefs.language);
        let session_path = config.prefs_path.as_ref().map(|p| p.with_file_name("session.json"));
        let saved = session_path.as_deref().map(session::Session::load).unwrap_or_default();
        let max_vol = config.prefs.volume_boost.max_volume();
        let volume = saved.volume.unwrap_or(0.8).clamp(0.0, max_vol);
        playback.set_volume(if saved.muted { 0.0 } else { volume });
        playback.configure(crossfade(&config.prefs), config.prefs.normalization);
        playback.set_equalizer(config.prefs.eq_on, config.prefs.eq_gains);
        playback.set_vocal_level(1.0);
        playback.set_vocal_solo(false);
        let karaoke = stems::KaraokeState::new(stems_dir, karaoke_models_dir, internal_tx.clone());
        {
            // The versions chosen for tracks («Скорость»).
            let chosen: std::collections::HashMap<TrackId, nikgob_view::SpeedVariant> = config
                .library
                .track_fx()
                .unwrap_or_else(|e| {
                    log::warn!("the speeds of the tracks could not be read: {e}");
                    Vec::new()
                })
                .into_iter()
                .filter_map(|(track, key)| Some((track, nikgob_view::SpeedVariant::from_key(&key)?)))
                .collect();
            // Their names, for «Не нравится и скорость».
            let names: std::collections::HashMap<TrackId, nikgob_view::DislikedTrack> =
                chosen.keys().filter_map(|t| speed_name(&config.library, *t).map(|n| (*t, n))).collect();
            let mut st = state.write();
            let enabled = st.prefs.speed_enabled;
            st.speeds = nikgob_view::TrackSpeeds { enabled, chosen: Arc::new(chosen) };
            st.speed_names = Arc::new(names);
            st.karaoke = karaoke.view();

        }
        config.library.set_album_likes_tracks(config.prefs.album_like_tracks);
        let skip_download_sources = stream_only_downloads || (headless_daemon && import.is_none());
        let web = if skip_download_sources {
            nikgob_sources::WebSources::empty()
        } else {
            search::web_sources_from(config.settings_path.as_deref())
        };
        let sources_mtime = if skip_download_sources {
            None
        } else {
            config.settings_path.as_ref().and_then(|p| {
                std::fs::metadata(nikgob_sources::config::beside(p)).and_then(|m| m.modified()).ok()
            })
        };
        let indexer = if skip_download_sources {
            None
        } else {
            search::indexer_from(config.settings_path.as_deref())
        };
        let (later_tx, later_rx) = crossbeam_channel::unbounded();
        let mut res = Resolver::new(config.library.clone(), config.library_dir);
        res.notify_collages(later_tx.clone());
        let home_build = home_build::HomeBuild::start(&res, home_keep_path);
        let library_search = library_search::LibrarySearch::start(&res, later_tx.clone());
        let library_load = library_load::LibraryLoad::start(&res, later_tx.clone());
        Self {
            res,
            lib: config.library,
            playback: engine::Engine::new(playback),
            state,
            enrichment_ready: tokio::sync::watch::channel(false).0,
            wake,
            queue: Queue::default(),
            playing: None,
            restarted: None,
            status: Status::Stopped,
            transport: playback::TransportSync::default(),
            position: Duration::ZERO,
            position_at: Instant::now(),
            rate: 1.0,
            speed: 1.0,
            playing_fx: (nikgob_view::SpeedVariant::Normal, false),
            reported: None,
            jumped_at: Instant::now(),
            volume,
            muted: saved.muted,
            resume_at: None,
            failover: None,
            stream_retried: None,
            official_player_tried: None,
            async_failures: (0, std::collections::HashSet::new()),
            session_path,
            session_saved: session::Saver::default(),
            editions: Vec::new(),
            services: Vec::new(),
            toast_id: 0,
            cleared_queue: None,
            revision: 0,
            play_context: EventContext::Other,
            play_context_id: None,
            restored_page: None,
            next_origin: None,
            queue_actor: None,
            entry_actor: std::collections::HashMap::new(),
            play_actor: None,
            origin_gen: None,
            ended: true,
            heard: Heard::default(),
            autoplay_entries: Default::default(),
            autoplay_gen: None,
            prefs_unsaved: false,
            prefs_writing: false,
            prefs_failing: false,
            prefs_saver: prefs_ops::PrefsSaver::default(),
            prefs_path: config.prefs_path,
            settings_path: config.settings_path.clone(),
            log_dir: options.log_dir,
            data_dir,
            cache_dir,
            exported_rev: 0,
            last_export: Instant::now(),
            userdata_exporter: prefs_ops::UserdataExporter::default(),
            event_writer: playback::EventWriter::default(),
            release_facts_seq: 0,
            recordings_seq: 0,
            stats_seq: 0,
            stats_in_flight: None,
            stats_pending: None,
            history_seq: 0,
            history_in_flight: false,
            history_pending: false,
            offline: false,
            export_preview_seq: 0,
            indexer,
            sources: web.list,
            khinsider: web.khinsider,
            qobuz: web.qobuz,
            tidal: web.tidal,
            monochrome: web.monochrome,
            junkyard: web.junkyard,
            sources_mtime,
            sources_checked: Instant::now(),
            sources_reloading: false,
            metadata_http: None,
            deferred_next: false,
            playing_duration: None,
            candidates: Vec::new(),
            torrents: torrents::Torrents::new(torrent_state, torrent_offline),
            import,
            streams: config.streams,
            tried: Vec::new(),
            playing_source: None,
            qualities: Vec::new(),
            streaming,
            analysis,
            quality,
            same_audio,
            hd_asked: Default::default(),
            cover_refresh: Default::default(),
            better_asked: Default::default(),
            stream_covers: Default::default(),
            enrich_gate: Arc::new(tokio::sync::Semaphore::new(1)),
            track_settle: None,
            album_queue: None,
            recs,
            soulseek,
            sharing,
            align: Default::default(),
            models_dir,
            align_was_playing: false,
            karaoke,
            wishes_later: Default::default(),
            wishes_made: 0,
            internal_tx,
            turn: Turn::default(),
            home_build,
            later_tx,
            later_rx,
            reading_ahead: None,
            facts_reads: gain::FactsReads::default(),
            details_waiting: None,
            library_search,
            library_load,
            sleep: Default::default(),
            storage: Default::default(),
            db_copies: Default::default(),
            compute: options.background_compute,
            userdata_export: options.userdata_export,
            autostart_deferred: options.autostart,
            stream_only_downloads,
            headless_daemon,
            duck: Default::default(),
            api: Default::default(),
            mesh: Default::default(),
            connect: Default::default(),
            replica: Default::default(),
            discord: Default::default(),
            scrobble: Default::default(),
            updater,
            cloud: cloud_backup::CloudBackupKeep::default(),
            play_intent_gen: 0,
            tv_pair_gen: 0,
            tv_pair_task: None,
            state_addr,
        }
    }

    pub(crate) fn bump_play_intent(&mut self) -> u64 {
        self.play_intent_gen = self.play_intent_gen.wrapping_add(1);
        self.play_intent_gen
    }

    /// The user, the host or the operating system has disabled network access.
    pub(crate) fn effective_offline(&self) -> bool {
        if self.offline {
            return true;
        }
        let s = self.state.read();
        s.network_offline || s.prefs.offline_mode
    }

    /// Data Saver preference OR an OS-reported metered/cellular network.
    pub(crate) fn effective_low_bandwidth(&self) -> bool {
        let s = self.state.read();
        s.prefs.is_low_bandwidth() || s.network_metered
    }

    pub(crate) fn allow_bg_recs(&self) -> bool {
        let s = self.state.read();
        !s.network_metered && s.prefs.allow_bg_recs()
    }

    pub(crate) fn allow_bg_enrichment(&self) -> bool {
        let s = self.state.read();
        !s.network_metered && s.prefs.allow_bg_enrichment()
    }

    pub(crate) fn allow_bg_upgrades(&self) -> bool {
        let s = self.state.read();
        !s.network_metered && s.prefs.allow_bg_upgrades()
    }

    pub(crate) fn allow_bg_previews(&self) -> bool {
        let s = self.state.read();
        !s.network_metered && s.prefs.allow_bg_previews()
    }

    fn background_ready(&self) -> bool {
        !self.autostart_deferred && !self.effective_offline() && self.status != Status::Buffering
    }

    fn background_recs(&self) -> bool {
        !self.stream_only_downloads && self.background_ready() && self.allow_bg_recs()
    }

    fn background_enrichment(&self) -> bool {
        if self.autostart_deferred
            || self.offline
            || self.status == Status::Buffering
            || !self.window_visible()
        {
            return false;
        }
        let s = self.state.read();
        !s.network_offline
            && !s.prefs.offline_mode
            && !s.network_metered
            && s.prefs.allow_bg_enrichment()
    }

    pub(crate) fn update_enrichment(&self) {
        let ready = self.background_enrichment();
        self.enrichment_ready.send_if_modified(|previous| {
            let changed = *previous != ready;
            *previous = ready;
            changed
        });
    }

    fn background_upgrades(&self) -> bool {
        self.background_ready() && self.allow_bg_upgrades()
    }

    fn background_sync(&self) -> bool {
        self.background_ready() && !self.effective_low_bandwidth()
    }

    /// Recheck delayed work against the latest published state before sending.
    fn sync_allowed(s: &ViewState) -> bool {
        !s.prefs.low_bandwidth
            && !s.network_metered
            && !s.prefs.offline_mode
            && !s.network_offline
            && s.player.status != Status::Buffering
    }

    /// Schedules online per-track enrichment after a short settle delay so
    /// rapid Next/Previous skipping does not fire lyrics/cover/metadata storms.
    pub(crate) fn schedule_track_settle(&mut self, track: TrackId) {
        const SKIP_SETTLE: Duration = Duration::from_millis(1500);
        self.track_settle = Some((track, Instant::now() + SKIP_SETTLE));
    }

    pub(crate) fn clear_track_settle(&mut self) {
        self.track_settle = None;
    }

    pub(crate) fn track_settle_pending(&self, track: TrackId) -> bool {
        self.track_settle.is_some_and(|(t, _)| t == track)
    }

    pub(crate) fn run_track_settle(&mut self) {
        let Some((track, _)) = self.track_settle.take() else {
            return;
        };
        if self.state.read().player.current.as_ref().map(|r| r.id) != Some(track) {
            return;
        }
        self.start_settled_lyrics(track);
        self.kick_better_covers(Some(track));
        self.complete_playing(track);
        if self.status == Status::Playing {
            self.complete_next();
        }
    }

    fn run(&mut self, rx: Receiver<Msg>, pb: Receiver<PlaybackEvent>, internal: Receiver<Internal>) {
        let ticker = tick(self.streaming.schedule.tick);
        let fast = tick(Duration::from_secs(1));
        let homes = self.home_build.done.clone();
        let later = self.later_rx.clone();
        // The last run's home page at once from `home.json`; fresh home/library
        // loads arrive via `Command::LoadLibrary` + `Command::LoadHome` on
        // interactive startup, or wait until wake on cold `--autostart`.
        if !self.headless_daemon {
            self.show_kept_home();
        }
        // Once each, after a backup: doubles of a song, an artist or an
        // album become one, and every album has a line per place it counts.
        self.lib.repair_catalog();
        // Once: the videos that are no music an old import left in its
        // playlists go from them (entries only).
        match self.lib.drop_imported_non_music(streams::music_video_title) {
            Ok(0) => {}
            Ok(n) => log::info!("library: repair of imported non-music entries: {n}"),
            Err(e) => log::warn!("library: repair of imported non-music entries: {e}"),
        }
        if !self.autostart_deferred {
            self.export_if_stale();
        }
        if !self.stream_only_downloads {
            self.load_torrent_history();
        }
        self.publish_downloads();
        if !self.stream_only_downloads {
            self.resume_torrents();
            self.soulseek_apply();
        }
        self.update_enrichment();
        if !self.autostart_deferred {
            self.start_enrich();
        }
        self.restore_session();
        self.offer_editions();
        self.wish_restart();
        self.publish_sources();
        if !self.stream_only_downloads {
            self.wake_for_new_builtin_sources();
        }
        self.api_load();
        self.mesh_load();
        self.logs_export_load();
        if !self.stream_only_downloads {
            self.cloud_backup_load();
        }
        self.init_updater_state();
        self.start_streams();
        if self.autostart_deferred {
            log::info!("autostart: deferring home/library builds, background compute, and enrichment until wake");
        } else {
            self.start_background_compute();
        }
        self.dislikes_load(false);
        self.discord_sync_prefs();
        self.karaoke_startup();
        loop {
            // What this turn of the loop does, for [`SLOW_TURN`].
            self.turn = Turn::default();
            // The duck's end, to the millisecond rather than at a poll.
            let duck_end = match self.duck.deadline() {
                Some(at) => crossbeam_channel::at(at),
                None => crossbeam_channel::never(),
            };
            let mesh_reload = self.mesh.reload_at.map_or_else(crossbeam_channel::never, crossbeam_channel::at);
            let transport_due = self.transport.deadline().map_or_else(crossbeam_channel::never, crossbeam_channel::at);
            let track_settle_due = self
                .track_settle
                .map_or_else(crossbeam_channel::never, |(_, at)| crossbeam_channel::at(at));
            let karaoke_poll_due = self
                .karaoke
                .poll_deadline()
                .map_or_else(crossbeam_channel::never, crossbeam_channel::at);
            select! {
                recv(transport_due) -> _ => {
                    self.turn.begin(|| "transport reconcile".to_owned());
                    self.reconcile_transport();
                },
                recv(track_settle_due) -> _ => {
                    self.turn.begin(|| "track settle".to_owned());
                    self.run_track_settle();
                },
                recv(karaoke_poll_due) -> _ => {
                    self.turn.begin(|| "karaoke buffer poll".to_owned());
                    self.karaoke_poll_buffer();
                },
                recv(mesh_reload) -> _ => {
                    self.turn.begin(|| "mesh refresh".to_owned());
                    self.mesh_reload();
                },
                recv(rx) -> m => match m {
                    Ok(Msg::Cmd(c)) => {
                        self.turn.begin(|| format!("command {}", head_of(&c)));
                        self.user_command(c);
                    }
                    Ok(Msg::Service(s)) => self.services.push(s),
                    Ok(Msg::Indexer(i)) => {
                        if !self.stream_only_downloads {
                            self.turn.begin(|| "the indexer".to_owned());
                            self.indexer = Some(i);
                            self.publish_sources();
                            self.wish_sources_ready();
                            self.wish_tick();
                        }
                    }
                    Ok(Msg::Source(s)) => {
                        if !self.stream_only_downloads {
                            self.turn.begin(|| "a source".to_owned());
                            // One per kind: a new one of a kind replaces the old.
                            self.sources.retain(|x| x.key() != s.key());
                            self.sources.push(s);
                            self.publish_sources();
                            self.wish_sources_ready();
                            self.wish_tick();
                        }
                    }
                    Ok(Msg::ShareBase(base)) => self.set_share_base(&base),
                    Ok(Msg::GraphMetadata(m)) => self.set_graph_metadata(*m),
                    Ok(Msg::WebLogin(service, login)) => self.set_web_login(service, login),
                    Ok(Msg::KhinsiderBrowser(browser)) => {
                        if let Some(k) = &self.khinsider {
                            k.set_browser(browser);
                        }
                    }
                    Ok(Msg::MeshLink(f)) => self.mesh.link = Some(f),
                    Ok(Msg::ConnectLink(f)) => self.connect.link = Some(f),
                    Ok(Msg::StemLink(f)) => self.karaoke.set_stem_link(f),
                    Ok(Msg::MeshFlush(done)) => {
                        self.mesh_flush_now();
                        let _ = done.send(());
                    }
                    Ok(Msg::DeviceKind(kind)) => {
                        if recs::set_own_kind(kind) {
                            log::info!("recs: this is a {} device", kind.key());
                            self.recs_dirty(Duration::ZERO);
                        }
                    }
                    Ok(Msg::Shutdown) | Err(_) => {
                        self.record_closed();
                        break;
                    }
                },
                recv(pb) -> e => if let Ok(e) = e {
                    self.turn.begin(|| format!("playback {}", head_of(&e)));
                    self.playback_event(e);
                },
                recv(internal) -> m => if let Ok(m) = m {
                    self.turn.begin(|| m.turn_name());
                    self.internal(m);
                },
                recv(homes) -> m => if let Ok(done) = m {
                    self.turn.begin(|| "a home page came".to_owned());
                    self.home_built(done);
                },
                recv(later) -> m => if let Ok(l) = m {
                    let what = l.what;
                    self.turn.begin(|| what.to_owned());
                    (l.run)(self);
                },
                recv(duck_end) -> _ => {
                    self.turn.begin(|| "the duck's end".to_owned());
                    self.duck_due();
                },
                recv(fast) -> _ => {
                    self.turn.begin(|| "the second's poll".to_owned());
                    self.updater_playback_poll();
                    self.soloist_poll();
                    self.turn.lap("soloist");
                    if !self.stream_only_downloads {
                        self.poll_torrents();
                        self.turn.lap("torrents");
                        self.poll_share();
                        self.turn.lap("sharing");
                    }
                    self.wish_poll_direct();
                    self.turn.lap("wishes");
                    self.maybe_prepare_deferred_next();
                    self.sleep_poll();
                    self.scrobble_poll();
                    self.storage_poll();
                    if !self.stream_only_downloads {
                        self.db_copy_poll();
                    }
                    self.turn.lap("sleep and storage");
                },
                recv(ticker) -> _ => {
                    self.turn.begin(|| "the tick".to_owned());
                    self.expire_toasts();
                    self.maybe_export(false);
                    self.turn.lap("export");
                    self.save_prefs_due();
                    if !self.headless_daemon {
                        self.keep_home_due();
                    }
                    self.turn.lap("session");
                    self.stream_tick();
                    self.turn.lap("streams");
                    self.recs_tick();
                    self.turn.lap("recs");
                    self.api_tick();
                    self.turn.lap("api");
                    self.mesh_tick();
                    self.turn.lap("mesh");
                    self.replica_tick();
                    self.turn.lap("replica");
                    if !self.stream_only_downloads && !self.headless_daemon {
                        self.reload_sources_file();
                    }
                    self.scrobble_retry_due();
                    self.updater_tick();
                    if !self.stream_only_downloads {
                        self.cloud_backup_tick();
                    }
                }
            }
            self.update_enrichment();
            self.save_session(false);
            std::mem::take(&mut self.turn).end();
            self.analysis.set_playing(matches!(self.status, Status::Playing | Status::Buffering));
            self.updater_on_status(self.status);
            self.quality.set_playing(matches!(self.status, Status::Playing | Status::Buffering));
            self.same_audio.set_playing(matches!(self.status, Status::Playing | Status::Buffering));
            self.align_playing(matches!(self.status, Status::Playing | Status::Buffering));
        }
        self.event_writer.flush();
        self.save_session(true);
        self.flush_prefs_now();
        self.prefs_saver.shutdown();
        self.api_flush();
        self.abort_tv_pair_task();
        self.mesh_flush();
        self.session_saved.flush();
        self.recs_flush_weights(true);
        self.niche_flush();
        if !self.headless_daemon {
            self.keep_home(true);
        }
        self.maybe_export(true);
        self.playback.stop();
        self.shutdown_torrents();
        self.soulseek.shutdown();
        self.sharing.save(true);
        self.streaming.analysis.shutdown();
        self.analysis.shutdown();
        self.quality.shutdown();
        self.same_audio.shutdown();
        self.align.shutdown();
        self.karaoke.shutdown();
        self.discord.shutdown();
        self.event_writer.shutdown();
    }

    fn start_background_compute(&mut self) {
        if self.compute {
            self.start_analysis();
            self.start_quality();
            self.start_same_audio();
            self.start_align();
        } else {
            log::info!("background compute is off: no sound analysis, lyrics alignment or file checks here");
            // The vectors the other devices made, as the sync brought them.
            let prefs = self.state.read().prefs.clone();
            self.analysis.load_synced(self.lib.clone(), prefs);
        }
    }

    /// Wakes heavy startup work deferred during unattended `--autostart`.
    pub(crate) fn wake_from_autostart(&mut self) {
        self.wake_from_autostart_with(true, true);
    }

    pub(crate) fn wake_from_autostart_with(&mut self, load_library: bool, load_home: bool) {
        if !self.autostart_deferred {
            return;
        }
        self.autostart_deferred = false;
        log::info!("autostart: waking deferred startup tasks");
        if load_library {
            self.load_library();
        }
        if load_home {
            self.load_home();
        }
        self.export_if_stale();
        self.update_enrichment();
        self.start_enrich();
        if !self.effective_offline() {
            self.likes_tick();
        }
        self.start_background_compute();
        self.storage_changed();
    }

    /// Applies `f` under the state's write lock. The UI waits for this lock
    /// every frame, so view values are built before it (the library, the
    /// resolver and files are never touched inside `f`).
    fn publish(&mut self, f: impl FnOnce(&mut ViewState)) {
        {
            #[cfg(feature = "perf-bench")]
            let record = bench_hooks::is_recording();
            #[cfg(feature = "perf-bench")]
            let t0 = record.then(Instant::now);
            let mut st = self.state.write();
            #[cfg(feature = "perf-bench")]
            let t_held = record.then(Instant::now);
            f(&mut st);
            self.revision += 1;
            st.revision = self.revision;
            drop(st);
            #[cfg(feature = "perf-bench")]
            if let (Some(t0), Some(t_held)) = (t0, t_held) {
                let hold = t_held.elapsed();
                let acquire = t_held.saturating_duration_since(t0);
                bench_hooks::record_publish(acquire, hold);
            }
        }
        (self.wake)();
    }

    /// Applies a lightweight playback-clock-only update (`position`/`at`/`rate`)
    /// under the write lock without bumping `st.revision`, so UI caches keyed on
    /// `state.revision` (Home, Library albums, pinned covers, prefetch keys) are
    /// never invalidated by periodic position ticks. Only wakes the UI when
    /// `wake` is true (skipped while paused or hidden/cloaked).
    pub(crate) fn publish_clock_only(&mut self, f: impl FnOnce(&mut ViewState), wake: bool) {
        {
            #[cfg(feature = "perf-bench")]
            let record = bench_hooks::is_recording();
            #[cfg(feature = "perf-bench")]
            let t0 = record.then(Instant::now);
            let mut st = self.state.write();
            #[cfg(feature = "perf-bench")]
            let t_held = record.then(Instant::now);
            f(&mut st);
            st.clock_revision = st.clock_revision.wrapping_add(1);
            drop(st);
            #[cfg(feature = "perf-bench")]
            if let (Some(t0), Some(t_held)) = (t0, t_held) {
                let hold = t_held.elapsed();
                let acquire = t_held.saturating_duration_since(t0);
                bench_hooks::record_publish(acquire, hold);
            }
        }
        if wake {
            (self.wake)();
        }
    }

    pub(crate) fn locale(&self) -> nikgob_core::i18n::Locale {
        self.state.read().prefs.resolved_locale()
    }

    pub(crate) fn undo_label(&self) -> String {
        nikgob_core::i18n::common_in(self.locale()).undo.to_owned()
    }

    pub(crate) fn undo_action(&self, cmd: Command) -> (String, Command) {
        (self.undo_label(), cmd)
    }

    pub(crate) fn toast_nothing_to_play(&mut self) {
        let msg = nikgob_core::i18n::errors_in(self.locale()).nothing_to_play;
        self.toast_err(msg, None);
    }

    pub(crate) fn toast_failed_save_prefs(&mut self) {
        let msg = nikgob_core::i18n::errors_in(self.locale()).failed_save_prefs;
        self.toast_err(msg, None);
    }

    pub(crate) fn toast_info(&mut self, text: impl Into<String>, action: Option<(String, Command)>) {
        self.push_toast(nikgob_view::ToastKind::Info, text.into(), action, None, false);
    }

    pub(crate) fn toast_ok(&mut self, text: impl Into<String>, action: Option<(String, Command)>) {
        self.push_toast(nikgob_view::ToastKind::Success, text.into(), action, None, false);
    }

    pub(crate) fn toast_err(&mut self, text: impl Into<String>, action: Option<(String, Command)>) {
        self.push_toast(nikgob_view::ToastKind::Error, text.into(), action, None, false);
    }

    pub(crate) fn toast_work(&mut self, text: impl Into<String>, action: Option<(String, Command)>) {
        self.push_toast(nikgob_view::ToastKind::Working, text.into(), action, None, false);
    }

    /// A toast whose button takes the user somewhere ([`nikgob_view::Link`]).
    pub(crate) fn toast_open(
        &mut self,
        kind: nikgob_view::ToastKind,
        text: impl Into<String>,
        label: &str,
        link: nikgob_view::Link,
    ) {
        self.push_toast(kind, text.into(), None, Some((label.to_owned(), link)), false);
    }

    pub(crate) fn push_toast(
        &mut self,
        kind: nikgob_view::ToastKind,
        text: String,
        action: Option<(String, Command)>,
        open: Option<(String, nikgob_view::Link)>,
        long: bool,
    ) -> u64 {
        // A like or unlike makes the undo of the one before on the same
        // thing wrong («Убрано из Любимых · Отменить» after a like again):
        // it is withdrawn, so the snackbar says what the heart shows.
        if let Some((_, Command::Like(target, _))) = &action {
            let stale = |t: &Toast| matches!(&t.action, Some((_, Command::Like(old, _))) if old == target);
            if self.state.read().toasts.iter().any(|t| stale(t) && t.text != text) {
                self.publish(|s| s.toasts.retain(|t| !stale(t) || t.text == text));
            }
        }
        // The same message while it is up: its time starts over.
        let same = self.state.read().toasts.iter().position(|t| t.text == text && t.action == action && t.open == open);
        if let Some(k) = same {
            let mut id = 0;
            self.publish(|s| {
                let t = &mut s.toasts[k];
                t.kind = kind;
                t.at = Instant::now();
                t.long |= long;
                t.again += 1;
                id = t.id;
            });
            return id;
        }
        self.toast_id += 1;
        let id = self.toast_id;
        let t = Toast {
            id,
            kind,
            text,
            action,
            open,
            at: Instant::now(),
            long,
            again: 0,
        };
        self.publish(|s| s.toasts.push(t));
        id
    }

    /// Toasts no snackbar host took away (the window was hidden): the UI
    /// shows one at a time and dismisses each as it ends, a toast waiting
    /// behind an undo too, so this is only the last resort.
    fn expire_toasts(&mut self) {
        let stale = {
            let s = self.state.read();
            // «Пока не закрою»: they stay until the user closes them.
            s.prefs.toast_s != 0 && s.toasts.iter().any(|t| t.at.elapsed() > TOAST_KEPT)
        };
        if stale {
            self.publish(|s| s.toasts.retain(|t| t.at.elapsed() <= TOAST_KEPT));
        }
    }

    fn log_err<T>(&mut self, what: &str, r: Result<T, nikgob_library::LibraryError>) -> Option<T> {
        match r {
            Ok(v) => Some(v),
            Err(e) => {
                log::error!("{what}: {e}");
                let msg = nikgob_core::i18n::ErrorStrings::error_with_in(self.locale(), what);
                self.toast_err(msg, None);
                None
            }
        }
    }
}

/// The page a queue's context id opens (`release:<id>`, `playlist:<id>`,
/// `artist:<id>`); none for the rest (a mix, a radio, a search).
fn context_page(id: &str) -> Option<nikgob_view::Route> {
    use nikgob_view::Route;
    let (kind, id) = id.split_once(':')?;
    match kind {
        "release" => id.parse().ok().map(Route::Release),
        "playlist" => id.parse().ok().map(Route::Playlist),
        "artist" => id.parse().ok().map(Route::Artist),
        _ => None,
    }
}

/// What the library held before an edit of likes or playlists
/// ([`Worker::library_edited`]).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Held {
    /// How many tracks (`None`: unknown).
    Tracks(Option<u32>),
    /// The edit cannot move a track in or out (a playlist created or
    /// renamed, its cover).
    Same,
}

/// Crossfade length from prefs; `None` means gapless back-to-back.
/// The name of `track` as «Не нравится и скорость» lists it.
fn speed_name(lib: &Library, track: TrackId) -> Option<nikgob_view::DislikedTrack> {
    let t = lib.get_track(track).ok().flatten()?;
    Some(nikgob_view::DislikedTrack { id: track, title: t.title, artist: t.artist_credit.display() })
}

fn crossfade(p: &nikgob_view::Prefs) -> Option<Duration> {
    (p.crossfade_s > 0.0).then(|| Duration::from_secs_f32(p.crossfade_s))
}

/// One-time best-effort migration of caches that older versions accidentally
/// wrote inside `config/` (`config/cache/stems`, `config/updates`, `config/home.json`).
fn migrate_legacy_config_caches(
    config_dir: &std::path::Path,
    new_stems_dir: &std::path::Path,
    new_updates_dir: &std::path::Path,
    new_home_path: Option<&std::path::Path>,
) {
    let old_stems = config_dir.join("cache").join("stems");
    if old_stems != new_stems_dir && old_stems.is_dir() {
        if !new_stems_dir.exists() {
            if let Some(parent) = new_stems_dir.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Err(e) = std::fs::rename(&old_stems, new_stems_dir) {
                log::debug!("cache migration: could not move {} -> {}: {e}", old_stems.display(), new_stems_dir.display());
            }
        }
        let _ = std::fs::remove_dir(config_dir.join("cache"));
    }
    let old_updates = config_dir.join("updates");
    if old_updates != new_updates_dir && old_updates.is_dir() && !new_updates_dir.exists() {
        if let Some(parent) = new_updates_dir.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::rename(&old_updates, new_updates_dir);
    }
    let old_home = config_dir.join("home.json");
    if let Some(new_home) = new_home_path
        && old_home != new_home
        && old_home.is_file()
    {
        if !new_home.exists() {
            if let Some(parent) = new_home.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if std::fs::rename(&old_home, new_home).is_err() {
                let _ = std::fs::remove_file(&old_home);
            }
        } else {
            let _ = std::fs::remove_file(&old_home);
        }
        let _ = std::fs::remove_file(config_dir.join("home.json.tmp"));
    }
}

/// Which tracks the library lists ([`nikgob_view::Prefs::library_only_downloaded`]).
fn track_filter(only_local: bool) -> nikgob_library::TrackFilter {
    if only_local {
        nikgob_library::TrackFilter::LocalOnly
    } else {
        nikgob_library::TrackFilter::All
    }
}
