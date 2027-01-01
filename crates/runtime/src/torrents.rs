//! Torrent downloads: the embedded client starts only when there is
//! something to download or seed, finished payloads go through the importer,
//! and the seed policy decides when payloads leave `Downloads/`. Lossless
//! masters among them move to `.musiclib/masters/` instead of being deleted,
//! since nothing is backed up yet.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, UNIX_EPOCH};

use nikgob_core::indexer::TorrentPayload;
use nikgob_core::model::{Download, DownloadStatus, SeedPolicy, SourceOrigin, WishlistId};
use nikgob_torrent::{TorrentClient, TorrentConfig, TorrentState, TorrentStatus};
pub(crate) use nikgob_torrent::TorrentMeta;
use nikgob_view::{self as v, Command};

use crate::Worker;
use crate::import::Internal;

/// A request waiting for the client to start.
pub(crate) type Op = Box<dyn FnOnce(&mut Worker, TorrentClient) + Send>;

/// A torrent the client took.
pub(crate) struct Added {
    hash: String,
    name: String,
    files: Option<Vec<usize>>,
    magnet: Option<String>,
    /// The wishlist item it was added for.
    wish: Option<WishlistId>,
    /// The staged Inbox .torrent it came from ([`crate::inbox_torrents`]).
    consume: Option<std::path::PathBuf>,
}

/// A torrent the client did not take, the staged Inbox file it came from, and
/// the wishlist item it was added for (if any).
pub(crate) type NotAdded = (String, Option<std::path::PathBuf>, Option<WishlistId>);

/// How long an active (unpaused) wishlist torrent may make zero byte progress
/// before it is dropped and the wishlist advances to the next candidate.
pub(crate) const TORRENT_STALL_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// Poll interval when no torrents are actively downloading and Downloads UI is hidden.
const IDLE_POLL_INTERVAL: Duration = Duration::from_secs(5);
/// Shut down the embedded torrent session promptly once zero torrents or pending work remain
/// so DHT/UDP sockets do not stay open while idle.
const IDLE_SHUTDOWN: Duration = Duration::from_secs(30);

/// Tracks per-torrent byte progress to detect stalled wishlist torrents
/// (e.g. stuck in `Initializing` or 0 peers with zero byte progress).
#[derive(Default)]
pub(crate) struct TorrentStallTracker {
    seen: HashMap<String, (u64, Instant)>,
}

impl TorrentStallTracker {
    /// Updates progress for active incomplete wishlist torrents and returns
    /// `(info_hash, wish_id)` pairs that made zero byte progress for at least
    /// `timeout`. Paused torrents reset their timer; torrents not in `active`
    /// are pruned.
    pub(crate) fn check(
        &mut self,
        active: &[(&TorrentStatus, WishlistId)],
        now: Instant,
        timeout: Duration,
    ) -> Vec<(String, WishlistId)> {
        let mut live: HashSet<&str> = HashSet::with_capacity(active.len());
        let mut stalled = Vec::new();
        for &(t, wish_id) in active {
            live.insert(t.info_hash.as_str());
            if t.state == TorrentState::Paused {
                // User-paused time never counts toward stall timeout.
                self.seen.insert(t.info_hash.clone(), (t.downloaded, now));
                continue;
            }
            match self.seen.get_mut(&t.info_hash) {
                Some((last_bytes, last_at)) => {
                    if t.downloaded > *last_bytes || t.down_bps > 0 {
                        *last_bytes = t.downloaded;
                        *last_at = now;
                    } else if now.saturating_duration_since(*last_at) >= timeout {
                        stalled.push((t.info_hash.clone(), wish_id));
                    }
                }
                None => {
                    self.seen.insert(t.info_hash.clone(), (t.downloaded, now));
                }
            }
        }
        self.seen.retain(|h, _| live.contains(h.as_str()));
        for (h, _) in &stalled {
            self.seen.remove(h);
        }
        stalled
    }

    /// Resets all stall timers (e.g. while offline so network outages do not
    /// stall-kill torrents).
    pub(crate) fn pause_all(&mut self, now: Instant) {
        for (_, last_at) in self.seen.values_mut() {
            *last_at = now;
        }
    }

    pub(crate) fn forget(&mut self, info_hash: &str) {
        self.seen.remove(info_hash);
    }
}

pub(crate) struct Torrents {
    client: Option<TorrentClient>,
    starting: bool,
    shutting_down: bool,
    state_dir: PathBuf,
    offline: bool,
    pending: Vec<Op>,
    /// Payloads fetched for search results, by candidate id (so "Выбрать
    /// файлы…" then "Скачать" fetch once).
    payloads: HashMap<String, TorrentPayload>,
    /// Torrents whose files were handed to the importer this session.
    imported: HashSet<String>,
    /// Finished torrents whose payload waits for the importer to go idle.
    cleanup: Vec<(String, Vec<PathBuf>)>,
    /// A cleanup job runs ([`Worker::run_cleanup`]).
    pub(crate) cleaning: bool,
    /// Payload files a cleanup could not take, for a later one.
    cleanup_retry: Vec<(String, Vec<PathBuf>)>,
    /// Cleanup jobs in a row that left files behind.
    cleanup_failures: u32,
    /// `cleanup_retry` waits for this.
    cleanup_after: Option<Instant>,
    /// Imports asked for while a cleanup or a move of the masters folder
    /// ran: started once both are over.
    pub(crate) imports_after: Vec<crate::import::LaterImport>,
    /// A move of the masters folder asked for while a cleanup ran.
    pub(crate) move_after: Option<PathBuf>,
    history: VecDeque<v::Job>,
    last_policy: Instant,
    last_poll: Option<Instant>,
    last_had_active: bool,
    idle_since: Option<Instant>,
    last_view: Option<(Vec<v::Job>, Vec<v::SeedRow>)>,
    /// `last_view` without what changes every second (bytes, rates,
    /// progress, ETAs).
    last_shape: Option<(Vec<v::Job>, Vec<v::SeedRow>)>,
    /// «Загрузки» is shown ([`Command::DownloadsShown`](nikgob_view::Command::DownloadsShown)).
    pub(crate) shown: bool,
    /// The Inbox .torrent files on their way to the client.
    pub(crate) inbox: crate::inbox_torrents::InboxTorrents,
    /// Progress watchdog for active wishlist torrents.
    stalls: TorrentStallTracker,
    /// In-flight `add_payload_inner` calls for wishlist items (refcounted).
    pending_adds: HashMap<WishlistId, u32>,
    /// All in-flight `c.add()` calls (wishlist, manual magnets, Inbox `.torrent`s).
    in_flight_adds: usize,
    /// In-flight async `c.remove()` calls from `drop_torrent`.
    in_flight_removals: usize,
}

impl Torrents {
    pub(crate) fn new(state_dir: PathBuf, offline: bool) -> Self {
        Self {
            client: None,
            starting: false,
            shutting_down: false,
            state_dir,
            offline,
            pending: Vec::new(),
            payloads: HashMap::new(),
            imported: HashSet::new(),
            cleanup: Vec::new(),
            cleaning: false,
            cleanup_retry: Vec::new(),
            cleanup_failures: 0,
            imports_after: Vec::new(),
            move_after: None,
            cleanup_after: None,
            history: VecDeque::new(),
            last_policy: Instant::now(),
            last_poll: None,
            last_had_active: false,
            idle_since: None,
            last_view: None,
            last_shape: None,
            shown: false,
            inbox: Default::default(),
            stalls: TorrentStallTracker::default(),
            pending_adds: HashMap::new(),
            in_flight_adds: 0,
            in_flight_removals: 0,
        }
    }

    pub(crate) fn is_starting(&self) -> bool {
        self.starting
    }

    pub(crate) fn has_pending_add(&self, id: WishlistId) -> bool {
        self.pending_adds.get(&id).is_some_and(|n| *n > 0)
    }

    fn dec_pending_add(&mut self, id: WishlistId) {
        if let Some(n) = self.pending_adds.get_mut(&id) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                self.pending_adds.remove(&id);
            }
        }
    }

    /// Returns `Some((live_hashes, all_hashes))` when the torrent client is
    /// running, or `None` when it is stopped. `live_hashes` contains torrents
    /// that can still deliver a file (incomplete, or completed and not yet
    /// handed to the importer).
    pub(crate) fn live_torrent_hashes(
        &self,
        downloads: &HashMap<String, Download>,
    ) -> Option<(HashSet<String>, HashSet<String>)> {
        let c = self.client.as_ref()?;
        let mut live = HashSet::new();
        let mut all = HashSet::new();
        for t in c.list() {
            let still_delivering = !complete(&t)
                || (!self.imported.contains(&t.info_hash)
                    && downloads
                        .get(&t.info_hash)
                        .is_some_and(|d| d.status == DownloadStatus::Downloading));
            if still_delivering {
                live.insert(t.info_hash.clone());
            }
            all.insert(t.info_hash);
        }
        Some((live, all))
    }
}

/// A torrent view without the numbers that move every second.
fn shape(active: &[v::Job], seeding: &[v::SeedRow]) -> (Vec<v::Job>, Vec<v::SeedRow>) {
    let active = active
        .iter()
        .map(|j| v::Job {
            subtitle: String::new(),
            progress: j.progress.map(|_| 0.0),
            rate: None,
            eta: None,
            ..j.clone()
        })
        .collect();
    let seeding = seeding
        .iter()
        .map(|r| v::SeedRow { uploaded_bytes: 0, downloaded_bytes: 0, up_bps: 0, down_bps: 0, peers: 0, ..r.clone() })
        .collect();
    (active, seeding)
}

fn config(p: &v::Prefs, downloads: &Path, state: &Path) -> TorrentConfig {
    TorrentConfig {
        downloads_dir: downloads.to_owned(),
        state_dir: state.to_owned(),
        no_seed: p.no_seed,
        seed_ratio: p.seed_ratio,
        seed_days: p.seed_days,
        seed_limit_gb: p.seed_limit_gb,
        max_active_seeds: nikgob_torrent::DEFAULT_MAX_ACTIVE_SEEDS,
        download_limit_kbps: p.download_limit_kbps,
        upload_limit_kbps: p.upload_limit_kbps,
    }
}

fn complete(t: &TorrentStatus) -> bool {
    t.completed_at.is_some()
}

/// Where a torrent is: the one [`v::Transfer`] its row and its wished
/// item's line both show.
fn transfer(t: &TorrentStatus) -> v::Transfer {
    let phase = match t.state {
        TorrentState::Paused => v::TransferPhase::Paused,
        TorrentState::Initializing => v::TransferPhase::Connecting,
        _ if t.total == 0 => v::TransferPhase::Starting,
        _ => v::TransferPhase::Going,
    };
    v::Transfer { phase, done: t.downloaded, total: (t.total > 0).then_some(t.total), bps: t.down_bps }
}

fn job(t: &TorrentStatus, loc: nikgob_core::i18n::Locale) -> v::Job {
    let mut job = transfer(t).job_in(loc, t.id, t.name.clone(), None, None, true, true);
    if let TorrentState::Error(e) = &t.state {
        job.error = Some(e.clone());
    }
    job
}

impl Worker {
    fn torrent_config(&self) -> Option<TorrentConfig> {
        let svc = self.import.as_ref()?;
        let prefs = self.state.read().prefs.clone();
        Some(config(&prefs, &svc.config().downloads_dir, &self.torrents.state_dir))
    }

    /// Runs `op` with the client, starting it first if needed.
    pub(crate) fn with_client(&mut self, op: Op) {
        self.torrents.last_poll = None;
        self.torrents.idle_since = None;
        if let Some(c) = self.torrents.client.clone() {
            op(self, c);
            return;
        }
        self.torrents.pending.push(op);
        self.start_torrents();
    }

    /// Starts the client if there are downloads or seeds left from before.
    pub(crate) fn resume_torrents(&mut self) {
        if self.stream_only_downloads {
            return;
        }
        // Inbox torrents a cut run left staged go back under their names.
        if let Some(svc) = &self.import {
            crate::inbox_torrents::give_back_leftovers(&svc.config().inbox_dir);
        }
        self.resume_online_torrents();
        // Reconcile any wishlist items left in `Downloading` whose download
        // rows are already terminal (`Done`/`Failed`) from a previous run.
        let _ = self.reconcile_orphaned_downloading();
    }

    pub(crate) fn resume_online_torrents(&mut self) {
        if self.stream_only_downloads || self.effective_offline() {
            return;
        }
        let low_bandwidth = self.effective_low_bandwidth();
        let no_seed = self.state.read().prefs.no_seed;
        if low_bandwidth {
            return;
        }
        let should_resume = self
            .lib
            .list_downloads()
            .unwrap_or_default()
            .iter()
            .any(|d| match d.status {
                DownloadStatus::Queued | DownloadStatus::Downloading => true,
                DownloadStatus::Seeding => !no_seed,
                DownloadStatus::Done | DownloadStatus::Paused | DownloadStatus::Failed => false,
            });
        if should_resume {
            self.start_torrents();
        }
    }

    /// Shuts down the embedded torrent session immediately when entering
    /// Data Saver or offline mode if no active incomplete downloads are in
    /// progress, stopping background DHT/seeding UDP activity right away.
    pub(crate) fn quiet_torrents_if_not_downloading(&mut self) {
        if self.torrents.shutting_down
            || !self.torrents.pending.is_empty()
            || !self.torrents.pending_adds.is_empty()
            || self.torrents.in_flight_adds > 0
            || self.torrents.in_flight_removals > 0
            || !self.torrents.cleanup.is_empty()
            || self.torrents.cleaning
            || !self.torrents.cleanup_retry.is_empty()
        {
            return;
        }
        let Some(client) = self.torrents.client.as_ref() else {
            return;
        };
        let has_incomplete = client.list().iter().any(|t| !complete(t));
        if has_incomplete {
            return;
        }
        if self.import.is_some()
            && let Some(client) = self.torrents.client.take()
        {
            log::info!("torrents: shutting down idle/seeding client for quiet network mode");
            self.torrents.shutting_down = true;
            self.torrents.idle_since = None;
            self.torrents.last_poll = None;
            self.torrents.last_had_active = false;
            self.torrents.last_view = None;
            self.torrents.last_shape = None;
            self.share_no_torrents();
            let mut old_seeding = None;
            self.publish(|s| {
                old_seeding = Some(std::mem::take(&mut s.downloads.seeding));
                s.downloads.seeded_bytes = 0;
            });
            drop(old_seeding);
            let later = self.later_tx.clone();
            if let Some(svc) = self.import.as_ref() {
                svc.spawn(async move {
                    client.shutdown().await;
                    let _ = later.send(crate::Later::new("torrent quiet shutdown", |w| {
                        w.torrent_idle_shutdown_done();
                    }));
                });
            }
        }
    }

    fn start_torrents(&mut self) {
        if self.stream_only_downloads
            || self.torrents.starting
            || self.torrents.shutting_down
            || self.torrents.client.is_some()
        {
            return;
        }
        let (Some(cfg), Some(svc)) = (self.torrent_config(), self.import.as_ref()) else {
            self.toast_err(nikgob_core::i18n::errors_in(self.locale()).torrents_unavailable, None);
            self.torrents.pending.clear();
            let failed_wishes: Vec<WishlistId> = self.torrents.pending_adds.drain().map(|(id, _)| id).collect();
            for id in failed_wishes {
                self.wish_torrent_failed(id, None);
            }
            self.inbox_torrents_not_started(false);
            return;
        };
        self.torrents.starting = true;
        let offline = self.torrents.offline || self.effective_offline();
        let low_bandwidth = self.effective_low_bandwidth();
        let no_seed = self.state.read().prefs.no_seed;
        let tx = svc.internal();
        svc.spawn(async move {
            let net = nikgob_torrent::NetOptions::for_session(offline, low_bandwidth, no_seed);
            let r = TorrentClient::start_with(cfg, net).await.map_err(|e| e.to_string());
            let _ = tx.send(Internal::TorrentStarted(r));
        });
    }

    pub(crate) fn torrent_started(&mut self, r: Result<TorrentClient, String>) {
        self.torrents.starting = false;
        match r {
            Ok(c) => {
                log::info!("torrent client started");
                self.torrents.client = Some(c.clone());
                self.torrents.last_poll = None;
                self.torrents.idle_since = None;
                for op in std::mem::take(&mut self.torrents.pending) {
                    op(self, c.clone());
                }
                self.poll_torrents();
                if self.reconcile_orphaned_downloading() {
                    self.publish_wishlist();
                    self.wish_tick();
                }
            }
            Err(e) => {
                log::error!("torrent client: {e}");
                self.torrents.pending.clear();
                self.torrents.in_flight_adds = 0;
                let failed_wishes: Vec<WishlistId> = self.torrents.pending_adds.drain().map(|(id, _)| id).collect();
                for id in failed_wishes {
                    self.wish_torrent_failed(id, None);
                }
                self.toast_err(nikgob_core::i18n::errors_in(self.locale()).torrent_client_failed, None);
                self.inbox_torrents_not_started(true);
            }
        }
    }

    // ------------------------------------------------------------- commands

    pub(crate) fn torrent_command(&mut self, c: Command) {
        // Direct stream downloads and import jobs share `PauseJob` / `CancelJob`
        // with torrents and must remain controllable even in stream-only mode.
        match c {
            Command::PauseJob(id, _) if crate::running::job_kind(id) == crate::running::JobKind::Direct => return,
            Command::CancelJob(id) if crate::running::job_kind(id) == crate::running::JobKind::Direct => {
                self.cancel_run(id);
                return;
            }
            Command::PauseJob(id, _) if id & crate::IMPORT_ID != 0 => {
                self.toast_info(nikgob_core::i18n::errors_in(self.locale()).import_no_pause, None);
                return;
            }
            Command::CancelJob(id) if id & crate::IMPORT_ID != 0 => {
                self.cancel_import(id & !crate::IMPORT_ID);
                return;
            }
            _ => {}
        }
        if self.stream_only_downloads {
            return;
        }
        match c {
            Command::DownloadTorrent { result, files } => self.download_result(result, files),
            Command::ListTorrentFiles(result) => self.list_files(result),
            Command::CloseTorrentFiles => self.publish(|s| s.downloads.files = None),
            // A .torrent dropped into the Inbox is staged and consumed once
            // the client took it (see `inbox_torrents`).
            Command::AddTorrentFile(path)
                if self.import.as_ref().is_some_and(|svc| path.starts_with(&svc.config().inbox_dir)) =>
            {
                self.add_inbox_torrent(path);
            }
            Command::AddTorrentFile(path) => match std::fs::read(&path) {
                Ok(bytes) => self.add_payload(TorrentPayload::TorrentFile(bytes), None, None),
                Err(e) => {
                    log::warn!("{}: {e}", path.display());
                    self.toast_err(nikgob_core::i18n::errors_in(self.locale()).could_not_read_torrent, None);
                }
            },
            Command::AddMagnet(m) => {
                let m = m.trim().to_owned();
                if m.starts_with("magnet:") {
                    self.add_payload(TorrentPayload::Magnet(m.clone()), None, Some(m));
                } else {
                    self.toast_err(nikgob_core::i18n::errors_in(self.locale()).not_a_magnet, None);
                }
            }
            Command::PauseJob(id, pause) => self.with_client(Box::new(move |w, c| {
                w.spawn_torrent_op(async move {
                    if pause { c.pause(id).await } else { c.resume(id).await }.map_err(|e| e.to_string())
                });
            })),
            Command::CancelJob(id) => self.with_client(Box::new(move |w, c| {
                let hash = c.list().into_iter().find(|t| t.id == id).map(|t| t.info_hash);
                // A torrent of a «Хочу скачать» item: its item is cancelled
                // with it, not left «качается» for ever.
                let item = hash.as_deref().and_then(|h| w.lib.get_download(h).ok().flatten()).and_then(|d| d.wishlist_id);
                // Its files go once nothing needs them (a cancelled import
                // took back what it added, masters of the library moved out).
                match &hash {
                    Some(h) => w.drop_torrent(&c, h),
                    None => w.spawn_torrent_op(async move { c.remove(id, true).await.map_err(|e| e.to_string()) }),
                }
                if let Some(item) = item
                    && w
                        .lib
                        .get_wishlist_item(item)
                        .ok()
                        .flatten()
                        .is_some_and(|i| i.status != nikgob_core::model::WishlistStatus::Done)
                {
                    w.wish_dismiss(&[item]);
                }
            })),
            Command::CleanSeeding => self.with_client(Box::new(|w, c| {
                let done: Vec<TorrentStatus> = c.list().into_iter().filter(complete).collect();
                let tx = w.import.as_ref().map(|s| s.internal());
                if let (Some(svc), Some(tx)) = (w.import.as_ref(), tx) {
                    svc.spawn(async move {
                        let mut stopped = Vec::new();
                        for t in done {
                            if c.remove(t.id, false).await.is_ok() {
                                stopped.push(t);
                            }
                        }
                        let _ = tx.send(Internal::SeedStopped(stopped));
                    });
                }
            })),
            _ => {}
        }
    }

    /// Runs a client call; a failure becomes a toast.
    pub(crate) fn spawn_torrent_op<F>(&self, f: F)
    where
        F: std::future::Future<Output = Result<(), String>> + Send + 'static,
    {
        let Some(svc) = &self.import else { return };
        let tx = svc.internal();
        svc.spawn(async move {
            if let Err(e) = f.await {
                let _ = tx.send(Internal::TorrentError(e));
            }
        });
    }

    /// The payload of a search result, fetched once.
    fn fetch_payload(&mut self, result: usize, then: impl FnOnce(&mut Worker, TorrentPayload) + Send + 'static) {
        // The cache is keyed by the candidate, not by its index: a new search
        // reuses the same indices for other releases.
        if let Some(p) = self
            .candidates
            .get(result)
            .and_then(|c| self.torrents.payloads.get(&c.id))
            .cloned()
        {
            then(self, p);
            return;
        }
        let (Some(c), Some(indexer), Some(svc)) =
            (self.candidates.get(result).cloned(), self.indexer.clone(), self.import.as_ref())
        else {
            self.toast_err(nikgob_core::i18n::errors_in(self.locale()).search_stale, None);
            return;
        };
        let cid = c.id.clone();
        let no_torrent = nikgob_core::i18n::errors_in(self.locale()).prowlarr_no_torrent.to_owned();
        let then = move |w: &mut Worker, p: TorrentPayload| {
            w.torrents.payloads.insert(cid, p.clone());
            then(w, p);
        };
        let tx = svc.internal();
        svc.spawn(async move {
            let r = tokio::time::timeout(Duration::from_secs(60), indexer.fetch_torrent(&c))
                .await
                .map_err(|_| no_torrent)
                .and_then(|r| r.map_err(|e| e.to_string()));
            let _ = tx.send(Internal::PayloadFetched(result, r, Box::new(then)));
        });
    }

    pub(crate) fn payload_fetched(
        &mut self,
        result: usize,
        r: Result<TorrentPayload, String>,
        then: Box<dyn FnOnce(&mut Worker, TorrentPayload) + Send>,
    ) {
        match r {
            Ok(p) => then(self, p),
            Err(e) => {
                log::warn!("fetching torrent: {e}");
                let loc = self.locale();
                self.toast_err(nikgob_core::i18n::ErrorStrings::fmt_could_not_fetch_torrent_in(loc, &e), None);
                self.publish(|s| {
                    if let Some(f) = s.downloads.files.as_mut().filter(|f| f.result == Some(result)) {
                        f.loading = false;
                        f.error = Some(e);
                    }
                });
            }
        }
    }

    fn download_result(&mut self, result: usize, files: Option<Vec<usize>>) {
        self.publish(|s| s.downloads.files = None);
        self.toast_work(nikgob_core::i18n::errors_in(self.locale()).adding_torrent, None);
        self.fetch_payload(result, move |w, p| {
            let magnet = match &p {
                TorrentPayload::Magnet(m) => Some(m.clone()),
                TorrentPayload::TorrentFile(_) => None,
            };
            w.add_payload(p, files, magnet);
        });
    }

    fn list_files(&mut self, result: usize) {
        let name = self
            .candidates
            .get(result)
            .map(|c| c.title.clone())
            .unwrap_or_default();
        self.publish(|s| {
            s.downloads.files = Some(v::TorrentFiles {
                result: Some(result),
                name,
                loading: true,
                ..Default::default()
            });
        });
        self.fetch_payload(result, move |w, p| {
            w.with_client(Box::new(move |w, c| {
                let Some(svc) = &w.import else { return };
                let tx = svc.internal();
                svc.spawn(async move {
                    let r = c.inspect(p).await.map_err(|e| e.to_string());
                    let _ = tx.send(Internal::TorrentFilesListed(result, r));
                });
            }));
        });
    }

    pub(crate) fn files_listed(&mut self, result: usize, r: Result<TorrentMeta, String>) {
        self.publish(|s| {
            let Some(f) = s.downloads.files.as_mut().filter(|f| f.result == Some(result)) else {
                return;
            };
            f.loading = false;
            match r {
                Ok(meta) => {
                    f.name = meta.name;
                    f.files = meta.files.into_iter().map(|x| (x.index, x.path, x.size)).collect();
                }
                Err(e) => f.error = Some(e),
            }
        });
    }

    fn add_payload(&mut self, p: TorrentPayload, files: Option<Vec<usize>>, magnet: Option<String>) {
        self.add_payload_for(p, files, magnet, None);
    }

    /// Adds a torrent; `wish` = the wishlist item it is downloaded for (its
    /// files are then imported as that item's tracks).
    pub(crate) fn add_payload_for(
        &mut self,
        p: TorrentPayload,
        files: Option<Vec<usize>>,
        magnet: Option<String>,
        wish: Option<WishlistId>,
    ) {
        self.add_payload_inner(p, files, magnet, wish, None);
    }

    /// [`Self::add_payload_for`]; `consume` = a file removed once the
    /// client has the torrent (never when adding failed).
    pub(crate) fn add_payload_inner(
        &mut self,
        p: TorrentPayload,
        files: Option<Vec<usize>>,
        magnet: Option<String>,
        wish: Option<WishlistId>,
        consume: Option<std::path::PathBuf>,
    ) {
        self.torrents.in_flight_adds = self.torrents.in_flight_adds.saturating_add(1);
        if let Some(id) = wish {
            *self.torrents.pending_adds.entry(id).or_default() += 1;
        }
        self.with_client(Box::new(move |w, c| {
            let Some(svc) = &w.import else {
                w.torrents.in_flight_adds = w.torrents.in_flight_adds.saturating_sub(1);
                if let Some(id) = wish {
                    w.torrents.dec_pending_add(id);
                }
                return;
            };
            let tx = svc.internal();
            let gone = nikgob_core::i18n::errors_in(w.locale()).torrent_gone.to_owned();
            svc.spawn(async move {
                let r = match c.add(p, files.clone()).await {
                    Ok(id) => {
                        let st = c.list().into_iter().find(|t| t.id == id);
                        let back = consume.clone();
                        st.map(|t| Added {
                            hash: t.info_hash,
                            name: t.name,
                            files,
                            magnet,
                            wish,
                            consume,
                        })
                        .ok_or_else(|| (gone, back, wish))
                    }
                    Err(e) => Err((e.to_string(), consume, wish)),
                };
                let _ = tx.send(Internal::TorrentAdded(r));
            });
        }));
    }

    pub(crate) fn torrent_added(&mut self, r: Result<Added, NotAdded>) {
        self.torrents.in_flight_adds = self.torrents.in_flight_adds.saturating_sub(1);
        match r {
            Ok(Added {
                hash,
                name,
                files,
                magnet,
                wish,
                consume,
            }) => {
                if let Some(id) = wish {
                    self.torrents.dec_pending_add(id);
                }
                if let Some(staging) = consume {
                    self.inbox_torrent_answered(&staging, true);
                }
                let now = std::time::SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |d| d.as_millis() as i64);
                let prefs = self.state.read().prefs.clone();
                let d = Download {
                    info_hash: hash,
                    magnet,
                    torrent_file: None,
                    selected_files: files
                        .unwrap_or_default()
                        .iter()
                        .map(ToString::to_string)
                        .collect(),
                    status: DownloadStatus::Downloading,
                    seed_policy: if prefs.no_seed {
                        SeedPolicy::NoSeed
                    } else {
                        SeedPolicy::Standard
                    },
                    bytes_up: 0,
                    bytes_down: 0,
                    wishlist_id: wish,
                    created_at: now,
                    updated_at: now,
                };
                // A torrent known already keeps the item it was added for.
                let known = self.lib.get_download(&d.info_hash).ok().flatten();
                let d = Download {
                    wishlist_id: d.wishlist_id.or(known.and_then(|k| k.wishlist_id)),
                    ..d
                };
                if let Err(e) = self.lib.put_download(&d) {
                    log::warn!("saving download: {e}");
                }
                if self.state.read().prefs.download_toasts {
                    let msg = nikgob_core::i18n::ErrorStrings::fmt_downloading_named_in(self.locale(), &name);
                    self.toast_work(msg, None);
                }
                self.poll_torrents();
            }
            Err((e, consume, wish)) => {
                log::warn!("adding torrent: {e}");
                if let Some(staging) = consume {
                    self.inbox_torrent_answered(&staging, false);
                }
                if let Some(id) = wish {
                    self.torrents.dec_pending_add(id);
                    self.wish_torrent_failed(id, None);
                }
                let msg = nikgob_core::i18n::ErrorStrings::fmt_could_not_add_torrent_in(self.locale(), &e);
                self.toast_err(msg, None);
            }
        }
    }

    // ------------------------------------------------------------- polling

    /// Periodically while the client runs: progress, finished payloads,
    /// seed policy, cleanup. Polls every 5 s when idle and shuts the client
    /// down after 5 min with zero torrents or pending work.
    pub(crate) fn poll_torrents(&mut self) {
        let Some(c) = self.torrents.client.clone() else {
            self.share_no_torrents();
            return;
        };
        let now = Instant::now();
        let active_watch = self.torrents.last_had_active
            || !self.torrents.pending.is_empty()
            || !self.torrents.pending_adds.is_empty()
            || self.torrents.in_flight_adds > 0
            || self.torrents.in_flight_removals > 0
            || (self.torrents.shown && self.window_visible());
        if !active_watch
            && self
                .torrents
                .last_poll
                .is_some_and(|t| now.saturating_duration_since(t) < IDLE_POLL_INTERVAL)
        {
            return;
        }
        self.torrents.last_poll = Some(now);

        let list = c.list();
        self.torrents.last_had_active = list.iter().any(|t| !complete(t));
        self.share_torrents(&list);
        let downloads: HashMap<String, Download> = if list.is_empty() {
            HashMap::new()
        } else {
            list.iter()
                .filter_map(|t| {
                    self.lib
                        .get_download(&t.info_hash)
                        .ok()
                        .flatten()
                        .map(|d| (t.info_hash.clone(), d))
                })
                .collect()
        };

        for t in list.iter().filter(|t| complete(t)) {
            let row = downloads.get(&t.info_hash);
            let imported = self.torrents.imported.contains(&t.info_hash)
                || row.is_some_and(|d| matches!(d.status, DownloadStatus::Seeding | DownloadStatus::Done));
            if imported {
                continue;
            }
            self.torrents.imported.insert(t.info_hash.clone());
            if row.is_some() {
                let _ = self.lib.update_download_progress(
                    &t.info_hash,
                    DownloadStatus::Seeding,
                    t.uploaded,
                    t.downloaded,
                );
            }
            self.import_torrent(t);
        }
        // Finished before the history was kept (or its line got lost):
        // log it now, so it stays in "История" after seeding is over.
        for t in list.iter().filter(|t| complete(t)) {
            let done = downloads
                .get(&t.info_hash)
                .is_some_and(|d| matches!(d.status, DownloadStatus::Seeding | DownloadStatus::Done));
            if done && !t.name.is_empty() && !self.torrents.history.iter().any(|j| j.title == t.name) {
                let subtitle = nikgob_core::i18n::status::StoredLine::Downloaded { size: t.total, importing: false }.encode();
                if let Err(e) = self.lib.log_job("torrent", &t.name, &subtitle, None) {
                    log::warn!("job log: {e}");
                }
                self.torrents.history.push_back(v::Job {
                    id: t.id,
                    title: t.name.clone(),
                    subtitle,
                    progress: Some(1.0),
                    rate: None,
                    eta: None,
                    paused: false,
                    queued: false,
                    controllable: false,
                    pausable: false,
                    error: None,
                    at: t.completed_at.and_then(|at| at.duration_since(UNIX_EPOCH).ok()).map_or_else(nikgob_library::now_ms, |d| d.as_millis() as i64),
                });
                self.torrents.last_view = None;
            }
        }

        // Drop wishlist torrents that make zero byte progress past
        // TORRENT_STALL_TIMEOUT (paused torrents and offline periods do not
        // count; manual user torrents are left alone).
        let now = Instant::now();
        let stalled: Vec<(String, WishlistId)> = if self.effective_offline() {
            self.torrents.stalls.pause_all(now);
            Vec::new()
        } else {
            let active_wishes: Vec<(&TorrentStatus, WishlistId)> = list
                .iter()
                .filter(|t| !complete(t))
                .filter_map(|t| Some((t, downloads.get(&t.info_hash)?.wishlist_id?)))
                .collect();
            self.torrents.stalls.check(&active_wishes, now, TORRENT_STALL_TIMEOUT)
        };
        let mut dropped_hashes: HashSet<String> = HashSet::new();
        for (hash, wish_id) in stalled {
            if let Some(t) = list.iter().find(|t| t.info_hash == hash) {
                log::warn!(
                    "wishlist: torrent {} ({hash}) for {wish_id} stalled for {}s ({:?}, {}/{} bytes), dropping",
                    t.name,
                    TORRENT_STALL_TIMEOUT.as_secs(),
                    t.state,
                    t.downloaded,
                    t.total,
                );
            }
            dropped_hashes.insert(hash.clone());
            self.drop_torrent(&c, &hash);
            self.wish_torrent_failed(wish_id, Some(&hash));
        }
        if !dropped_hashes.is_empty() {
            self.torrents.last_view = None;
        }

        // Where the torrents of wishlist items are, for their lines (put
        // out with the other sources' at the second's poll).
        self.streaming.wish.torrent_transfers = list
            .iter()
            .filter(|t| !complete(t) && !dropped_hashes.contains(&t.info_hash))
            .filter_map(|t| Some((downloads.get(&t.info_hash)?.wishlist_id?, transfer(t))))
            .collect();

        let seed_days = self.state.read().prefs.seed_days;
        let seed_loc = self.locale();
        let active: Vec<v::Job> = list
            .iter()
            .filter(|t| !complete(t) && !dropped_hashes.contains(&t.info_hash))
            .map(|t| job(t, seed_loc))
            .collect();
        let seeding: Vec<v::SeedRow> = list
            .iter()
            .filter(|t| complete(t))
            .map(|t| v::SeedRow {
                id: t.id,
                title: t.name.clone(),
                uploaded_bytes: t.uploaded,
                downloaded_bytes: t.downloaded,
                expires: (seed_days > 0)
                    .then(|| t.completed_at)
                    .flatten()
                    .map(|at| {
                        let end = at + Duration::from_secs(u64::from(seed_days) * 86_400);
                        let left = end
                            .duration_since(std::time::SystemTime::now())
                            .unwrap_or_default()
                            .as_secs();
                        nikgob_core::i18n::status::fmt_seeding_cleanup_in(seed_loc, left.div_ceil(86_400))
                    }),
                up_bps: t.up_bps,
                down_bps: t.down_bps,
                peers: t.peers,
                size_bytes: t.total,
            })
            .collect();
        let seeded: u64 = list.iter().map(|t| t.uploaded).sum();
        let view = (active.clone(), seeding.clone());
        // Off «Загрузки» (or with the window hidden) only a change of what
        // is there is published: a torrent added, finished, paused or gone;
        // its numbers catch up once the page is shown.
        let live = self.torrents.shown && self.window_visible();
        let moved = self.torrents.last_view.as_ref() != Some(&view);
        let changed = moved && (live || {
            let shape = shape(&active, &seeding);
            self.torrents.last_shape.as_ref() != Some(&shape)
        });
        if changed {
            self.torrents.last_shape = Some(shape(&active, &seeding));
            self.torrents.last_view = Some(view);
            let loc = self.locale();
            let history: Vec<v::Job> = self.torrents.history.iter().map(|j| crate::import::shown_job_in(loc, j)).collect();
            let (next_active, next_history) = {
                let s = self.state.read();
                let mut a = s.downloads.active.clone();
                crate::running::put_jobs(&mut a, crate::running::JobKind::Torrent, active);
                let mut h = history;
                h.extend(s.downloads.history.iter().filter(|j| j.id & crate::IMPORT_ID != 0).cloned());
                crate::import::sort_history(&mut h);
                (a, h)
            };
            let mut old = None;
            self.publish(|s| {
                let oa = std::mem::replace(&mut s.downloads.active, next_active);
                let os = std::mem::replace(&mut s.downloads.seeding, seeding);
                s.downloads.seeded_bytes = seeded;
                let oh = std::mem::replace(&mut s.downloads.history, next_history);
                old = Some((oa, os, oh));
            });
            drop(old);
        }

        if !list.is_empty() && self.torrents.last_policy.elapsed() > Duration::from_secs(60) {
            self.torrents.last_policy = Instant::now();
            if let Some(svc) = &self.import {
                let tx = svc.internal();
                svc.spawn(async move {
                    let stopped = c.enforce_seed_policy().await;
                    if !stopped.is_empty() {
                        let _ = tx.send(Internal::SeedStopped(stopped));
                    }
                });
            }
        }
        self.run_cleanup();

        let idle = list.is_empty()
            && self.torrents.pending.is_empty()
            && self.torrents.pending_adds.is_empty()
            && self.torrents.in_flight_adds == 0
            && self.torrents.in_flight_removals == 0
            && self.torrents.cleanup.is_empty()
            && !self.torrents.cleaning
            && self.torrents.cleanup_retry.is_empty()
            && self.state.read().downloads.files.is_none();
        if idle {
            let since = *self.torrents.idle_since.get_or_insert(now);
            if now.saturating_duration_since(since) >= IDLE_SHUTDOWN
                && let (Some(client), Some(svc)) = (self.torrents.client.take(), self.import.as_ref())
            {
                log::info!("torrents: idle for {}s, shutting down client", IDLE_SHUTDOWN.as_secs());
                self.torrents.shutting_down = true;
                self.torrents.idle_since = None;
                self.torrents.last_poll = None;
                self.torrents.last_had_active = false;
                let later = self.later_tx.clone();
                svc.spawn(async move {
                    client.shutdown().await;
                    let _ = later.send(crate::Later::new("torrent idle shutdown", |w| {
                        w.torrent_idle_shutdown_done();
                    }));
                });
            }
        } else {
            self.torrents.idle_since = None;
        }
    }

    fn torrent_idle_shutdown_done(&mut self) {
        self.torrents.shutting_down = false;
        if !self.torrents.pending.is_empty() {
            self.start_torrents();
        }
    }

    /// The rows in the UI's new language: what was published is forgotten,
    /// so the next poll puts them out again even when nothing else changed.
    pub(crate) fn relocalize_torrents(&mut self) {
        self.torrents.last_view = None;
        self.torrents.last_shape = None;
        self.torrents.last_poll = None;
        self.poll_torrents();
    }

    /// Finished downloads of earlier sessions ("Загрузки → История").
    pub(crate) fn load_torrent_history(&mut self) {
        let logged: Vec<v::Job> = self
            .lib
            .job_log(Some("torrent"), 100)
            .unwrap_or_default()
            .iter()
            .map(|e| crate::import::logged_job(e, 0))
            .collect();
        self.torrents.history.extend(logged.iter().cloned());
        let loc = self.locale();
        let shown: Vec<v::Job> = logged.iter().map(|j| crate::import::shown_job_in(loc, j)).collect();
        self.publish(|s| {
            s.downloads.history.extend(shown);
            crate::import::sort_history(&mut s.downloads.history);
        });
    }

    fn import_torrent(&mut self, t: &TorrentStatus) {
        let files: Vec<PathBuf> = t.selected_files.iter().filter(|p| p.is_file()).cloned().collect();
        let loc = self.locale();
        let subtitle = nikgob_core::i18n::status::StoredLine::Downloaded { size: t.total, importing: true }.encode();
        if let Err(e) = self.lib.log_job("torrent", &t.name, &subtitle, None) {
            log::warn!("job log: {e}");
        }
        self.torrents.history.push_front(v::Job {
            id: t.id,
            title: t.name.clone(),
            subtitle,
            progress: Some(1.0),
            rate: None,
            eta: None,
            paused: false,
            queued: false,
            controllable: false,
            pausable: false,
            error: None,
            at: nikgob_library::now_ms(),
        });
        self.torrents.history.truncate(100);
        self.torrents.last_view = None;
        if self.state.read().prefs.download_toasts {
            self.toast_ok(nikgob_core::i18n::ErrorStrings::fmt_downloaded_named_in(loc, &t.name), None);
        }
        // Downloaded for a wishlist item: its files become the item's tracks.
        let item = self.lib.get_download(&t.info_hash).ok().flatten().and_then(|d| d.wishlist_id);
        // A better copy the user turned down meanwhile replaces nothing.
        if let Some(i) = item.and_then(|i| self.lib.get_wishlist_item(i).ok().flatten())
            && i.origin == nikgob_core::model::WishlistOrigin::Upgrade
            && i.status == nikgob_core::model::WishlistStatus::Dismissed
        {
            log::info!("{}: its better copy was turned down, nothing imported", t.name);
            return;
        }
        // A better copy of an album asked for by hand: asked about first.
        if let Some(i) = item
            && self.album_better_torrent(i, &files, &t.info_hash)
        {
            return;
        }
        let targets = item.map(|item| self.wish_targets(item)).unwrap_or_default();
        let started = self.import_for(
            files,
            nikgob_core::i18n::status::StoredLine::ImportOf { name: t.name.clone(), count: 1 }.encode(),
            SourceOrigin::Torrent {
                info_hash: t.info_hash.clone(),
                path_in_torrent: String::new(),
            },
            targets,
        );
        if !started
            && let Some(id) = item
        {
            log::warn!("wishlist: torrent {} finished with no importable files for {id}", t.name);
            let _ = self.lib.update_download_progress(
                &t.info_hash,
                DownloadStatus::Done,
                t.uploaded,
                t.downloaded,
            );
            self.wish_torrent_failed(id, Some(&t.info_hash));
        }
    }

    pub(crate) fn seed_stopped(&mut self, stopped: Vec<TorrentStatus>) {
        for t in stopped {
            log::info!("seeding of {} stopped", t.name);
            self.torrents.stalls.forget(&t.info_hash);
            if !self.torrents.imported.contains(&t.info_hash)
                && self
                    .lib
                    .get_download(&t.info_hash)
                    .ok()
                    .flatten()
                    .is_some_and(|d| d.status == DownloadStatus::Downloading)
            {
                self.torrents.imported.insert(t.info_hash.clone());
                self.import_torrent(&t);
            }
            let _ = self.lib.update_download_progress(
                &t.info_hash,
                DownloadStatus::Done,
                t.uploaded,
                t.downloaded,
            );
            self.torrents.cleanup.push((t.info_hash, t.selected_files));
        }
        self.torrents.last_view = None;
        self.poll_torrents();
        if self.reconcile_orphaned_downloading() {
            self.publish_wishlist();
            self.wish_tick();
        }
    }

    /// A torrent whose files nobody wants (its item turned down, a copy not
    /// taken, its «Отменить»): out of the client at once, its files kept
    /// until the stopped payloads' cleanup ([`Self::run_cleanup`]) takes
    /// them, once the importer is quiet: an import cancelled with it has
    /// taken back what it added by then, and a master of the library among
    /// them is moved out, never deleted.
    pub(crate) fn drop_torrent(&mut self, c: &TorrentClient, hash: &str) {
        self.torrents.stalls.forget(hash);
        let _ = self.lib.delete_download(hash);
        let Some(t) = c.list().into_iter().find(|t| t.info_hash == hash) else { return };
        log::info!("{}: leaves the client, its files go once nothing needs them", t.name);
        let (tid, info_hash, selected_files, c) = (t.id, t.info_hash, t.selected_files, c.clone());
        let Some(svc) = &self.import else { return };
        self.torrents.in_flight_removals = self.torrents.in_flight_removals.saturating_add(1);
        let later = self.later_tx.clone();
        let tx = svc.internal();
        svc.spawn(async move {
            let res = c.remove(tid, false).await.map_err(|e| e.to_string());
            let _ = later.send(crate::Later::new("torrent removed", move |w| {
                w.torrents.in_flight_removals = w.torrents.in_flight_removals.saturating_sub(1);
                match res {
                    Ok(()) => {
                        w.torrents.cleanup.push((info_hash, selected_files));
                        w.run_cleanup();
                    }
                    Err(e) => {
                        let _ = tx.send(Internal::TorrentError(e));
                    }
                }
            }));
        });
    }

    /// Deletes stopped payloads once the importer has taken what it wants:
    /// one blocking job at a time ([`clean_payloads`]), never on the player
    /// loop, since a master among them (a whole-disc image) is copied and
    /// hashed. What the job could not take comes back
    /// ([`Self::torrent_cleanup_done`]) and is tried again later.
    fn run_cleanup(&mut self) {
        let due = self.torrents.cleanup_after.is_none_or(|at| Instant::now() >= at);
        if (self.torrents.cleanup.is_empty() && !(due && !self.torrents.cleanup_retry.is_empty()))
            || self.torrents.cleaning
            || !self.torrents.imports_after.is_empty()
            || !self.import.as_ref().is_some_and(|s| s.quiet())
        {
            return;
        }
        let mut entries = std::mem::take(&mut self.torrents.cleanup);
        if due {
            entries.append(&mut self.torrents.cleanup_retry);
        }
        let mut held = Vec::new();
        let mut go = Vec::new();
        for (hash, files) in entries {
            // Files of a better copy that wait for «Заменить»: kept.
            if self.album_better_holds(&hash) {
                held.push((hash, files));
            } else {
                go.push((hash, files));
            }
        }
        self.torrents.cleanup = held;
        let Some(svc) = self.import.as_ref().filter(|_| !go.is_empty()) else { return };
        let (cfg, tx, lib) = (svc.config().clone(), svc.internal(), self.lib.clone());
        self.torrents.cleaning = true;
        svc.spawn_blocking(move || {
            let left = clean_payloads(&lib, &cfg, go);
            let _ = tx.send(Internal::TorrentCleanupDone(left));
        });
    }

    /// A cleanup job ended: what it left is tried again later, the later
    /// the more often it failed (a disc image that keeps failing is not
    /// copied again every second); new payloads do not wait for it.
    pub(crate) fn torrent_cleanup_done(&mut self, left: Vec<(String, Vec<PathBuf>)>) {
        self.torrents.cleaning = false;
        if !left.is_empty() {
            self.torrents.cleanup_failures = self.torrents.cleanup_failures.saturating_add(1);
            self.torrents.cleanup_after = Some(Instant::now() + cleanup_retry_delay(self.torrents.cleanup_failures));
            self.torrents.cleanup_retry.extend(left);
        } else if self.torrents.cleanup_retry.is_empty() {
            self.torrents.cleanup_failures = 0;
            self.torrents.cleanup_after = None;
        }
        // What waited for it: the move of the masters folder first (its
        // imports then wait for it in turn), then the imports.
        if let Some(dir) = self.torrents.move_after.take() {
            self.move_masters_dir(dir);
        }
        self.start_later_imports();
    }

    pub(crate) fn torrent_prefs(&mut self, p: &v::Prefs) {
        let (Some(c), Some(svc)) = (self.torrents.client.as_ref(), self.import.as_ref()) else { return };
        c.set_config(config(p, &svc.config().downloads_dir, &self.torrents.state_dir));
    }

    pub(crate) fn shutdown_torrents(&mut self) {
        self.give_back_inbox_torrents();
        if let (Some(c), Some(svc)) = (self.torrents.client.take(), self.import.as_ref()) {
            svc.block_on(async move { c.shutdown().await });
        }
    }
}

/// How long a cleanup that left files waits before trying again: a minute,
/// doubling with each failure in a row, at most a day.
fn cleanup_retry_delay(failures: u32) -> Duration {
    let mins = 1u64 << failures.saturating_sub(1).min(11);
    Duration::from_secs(60 * mins).min(Duration::from_secs(86_400))
}

/// The files of stopped torrents leave `Downloads/`: a lossless master of the
/// library among them is copied into the masters folder and verified (size
/// and hash), the masters' rows are pointed at the copy, and only then is the
/// payload file deleted; a master an earlier try repointed is known by its
/// hash and checked the same way; a cue sheet goes only when its image's
/// copy of it is the same ([`sheet_kept`]); every other file is deleted.
/// Runs on a blocking thread, holding the masters folder
/// ([`nikgob_import::master_writes`]); no import and no move of the masters
/// folder starts while it runs ([`Worker::file_jobs_busy`]). Returns, per
/// torrent, the files that stay for a later try (masters not read, a master
/// not copied or not repointed, a sheet without its copy, a file that could
/// not be read or deleted).
pub(crate) fn clean_payloads(
    lib: &nikgob_library::Library,
    cfg: &nikgob_import::ImportConfig,
    entries: Vec<(String, Vec<PathBuf>)>,
) -> Vec<(String, Vec<PathBuf>)> {
    let _writes = nikgob_import::master_writes();
    let mut left = Vec::new();
    for (hash, files) in entries {
        // Which files are masters must be known before any goes.
        let masters = match lib.masters_of_torrent(&hash) {
            Ok(m) => m,
            Err(e) => {
                log::warn!("the masters of torrent {hash} are not read, its files stay for now: {e}");
                left.push((hash, files));
                continue;
            }
        };
        // Masters an earlier try pointed at their copy (its payload could
        // not be deleted then): known again by their hash, never taken for
        // a file nobody needs.
        let repointed: Vec<&nikgob_core::model::Master> = masters
            .iter()
            .filter(|m| matches!(&m.origin, Some(SourceOrigin::Torrent { path_in_torrent, .. }) if Path::new(path_in_torrent).is_absolute()))
            .collect();
        let mut kept = Vec::new();
        for f in files {
            let rel = f
                .strip_prefix(&cfg.downloads_dir)
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default();
            // Every track of a single-file rip has the image as its master.
            let mut of_file: Vec<_> = masters
                .iter()
                .filter(|m| {
                    matches!(&m.origin, Some(SourceOrigin::Torrent { path_in_torrent, .. }) if *path_in_torrent == rel)
                })
                .collect();
            let is_sheet = f.extension().is_some_and(|e| e.eq_ignore_ascii_case("cue"));
            if of_file.is_empty() && !is_sheet && !repointed.is_empty() {
                match nikgob_import::fsutil::hash_file(&f) {
                    Ok(h) => of_file = repointed.iter().copied().filter(|m| m.file_hash == h).collect(),
                    Err(_) if !f.exists() => {}
                    Err(e) => {
                        log::warn!("{} is not read, it stays: {e}", f.display());
                        kept.push(f);
                        continue;
                    }
                }
            }
            let gone = match of_file.first() {
                // The master of one track goes into the masters folder under
                // its name; a disc image (known by its kept sheet, however
                // many of its tracks came) and one an earlier try put there
                // the older way stay flat.
                Some(m) if of_file.len() == 1 && !kept_flat(m) => keep_named(lib, cfg, &f, m),
                Some(m) => {
                    let ext = f.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
                    let dest = cfg.masters_dir().join(format!("{}.{ext}", m.file_hash));
                    let tracks: Vec<_> = of_file.iter().map(|m| m.track_id).collect();
                    keep_master(lib, &f, &dest, &m.file_hash, &tracks)
                }
                None if is_sheet && !sheet_kept(&f, &cfg.masters_dir(), &masters) => {
                    log::warn!("the cue sheet {} has no verified copy with its image, it stays", f.display());
                    false
                }
                None => match std::fs::remove_file(&f) {
                    Ok(()) => true,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
                    Err(e) => {
                        log::warn!("cannot delete {}: {e}", f.display());
                        false
                    }
                },
            };
            if gone {
                if let Some(dir) = f.parent() {
                    remove_empty_up(dir, &cfg.downloads_dir);
                }
            } else {
                kept.push(f);
            }
        }
        if !kept.is_empty() {
            left.push((hash, kept));
        }
    }
    left
}

/// A cue sheet of the payload may go: the torrent has no disc image among
/// its masters (an image is the master of two tracks or more, or one whose
/// sheet or sidecar the masters folder keeps: a partly imported image has
/// one row), or the sheet kept with one of its images (`<masters>/<hash>.cue`)
/// is this very sheet, byte for byte. A sheet whose copy failed or differs
/// stays: it can be the only copy of the image's track boundaries.
fn sheet_kept(sheet: &Path, masters_dir: &Path, masters: &[nikgob_core::model::Master]) -> bool {
    let mut count: HashMap<&str, usize> = HashMap::new();
    for m in masters {
        *count.entry(m.file_hash.as_str()).or_default() += 1;
    }
    let images: Vec<&str> = count
        .into_iter()
        .filter(|(h, n)| *n >= 2 || nikgob_import::master_files::is_image_master(masters_dir, h))
        .map(|(h, _)| h)
        .collect();
    if images.is_empty() {
        return true;
    }
    let bytes = match std::fs::read(sheet) {
        Ok(b) => b,
        Err(e) => return e.kind() == std::io::ErrorKind::NotFound,
    };
    images.iter().any(|h| std::fs::read(masters_dir.join(format!("{h}.cue"))).is_ok_and(|kept| kept == bytes))
}

/// A payload file that is the master of `tracks` goes to `dest`: copied and
/// verified, the rows repointed, then the payload deleted. False (the
/// payload kept) at the first step that fails; a verified copy already at
/// `dest` (an earlier try) is not written again.
fn keep_master(
    lib: &nikgob_library::Library,
    from: &Path,
    dest: &Path,
    hash: &str,
    tracks: &[nikgob_core::model::TrackId],
) -> bool {
    if !from.exists() {
        // Gone already: nothing here to keep or delete.
        return true;
    }
    if let Err(e) = nikgob_import::fsutil::copy_file_verified(from, dest, Some(hash)) {
        log::warn!("master {} not copied to {}, it stays: {e}", from.display(), dest.display());
        return false;
    }
    let at = dest.to_string_lossy();
    for &t in tracks {
        if let Err(e) = lib.set_master_origin_path(t, &at) {
            log::warn!("master of track {t} not pointed at {}, {} stays: {e}", dest.display(), from.display());
            return false;
        }
    }
    match std::fs::remove_file(from) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
        Err(e) => {
            log::warn!("cannot delete {} (its master is kept at {}): {e}", from.display(), dest.display());
            false
        }
    }
}

/// An earlier try copied the master the older way (`{file_hash}.<ext>`,
/// its row pointed there) and could not delete its payload then.
fn kept_flat(m: &nikgob_core::model::Master) -> bool {
    m.file_path.is_none()
        && matches!(&m.origin, Some(SourceOrigin::Torrent { path_in_torrent, .. }) if Path::new(path_in_torrent).is_absolute())
}

/// A payload file that is the master of one track goes into the masters
/// folder under its name ([`nikgob_import::master_files::keep_torrent_master`]:
/// copied and checked, never over another file, the row pointed there),
/// then the payload is deleted. A track the library cannot name it by
/// keeps it the older way ([`keep_master`]). False (the payload kept) at
/// the first step that fails.
fn keep_named(
    lib: &nikgob_library::Library,
    cfg: &nikgob_import::ImportConfig,
    from: &Path,
    m: &nikgob_core::model::Master,
) -> bool {
    if !from.exists() {
        return true;
    }
    let at = match nikgob_import::master_files::keep_torrent_master(lib, cfg, from, m) {
        Ok(Some(at)) => at,
        Ok(None) => {
            let ext = from.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
            let dest = cfg.masters_dir().join(format!("{}.{ext}", m.file_hash));
            return keep_master(lib, from, &dest, &m.file_hash, &[m.track_id]);
        }
        Err(e) => {
            log::warn!("master {} not kept in the masters folder, it stays: {e}", from.display());
            return false;
        }
    };
    match std::fs::remove_file(from) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
        Err(e) => {
            log::warn!("cannot delete {} (its master is kept at {}): {e}", from.display(), at.display());
            false
        }
    }
}

/// Removes `dir` and its parents while empty, stopping at `stop`.
fn remove_empty_up(dir: &Path, stop: &Path) {
    let mut d = dir.to_path_buf();
    while d.starts_with(stop) && d != stop {
        if std::fs::remove_dir(&d).is_err() {
            break;
        }
        if !d.pop() {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use nikgob_core::model::{Codec, Master, TrackId};
    use nikgob_import::ImportConfig;
    use nikgob_library::Library;

    use super::*;

    fn master_of(lib: &Library, hash: &str, file_hash: &str, rel: &str) -> TrackId {
        let track = TrackId::new();
        lib.put_master(&Master {
            track_id: track,
            codec: Codec::Flac,
            file_hash: file_hash.to_owned(),
            size_bytes: 1,
            origin: Some(SourceOrigin::Torrent { info_hash: hash.to_owned(), path_in_torrent: rel.to_owned() }),
            file_path: None,
            replicas: Vec::new(),
        })
        .unwrap();
        track
    }

    fn origin_path(lib: &Library, track: TrackId) -> String {
        match lib.get_master(track).unwrap().unwrap().origin {
            Some(SourceOrigin::Torrent { path_in_torrent, .. }) => path_in_torrent,
            o => panic!("{o:?}"),
        }
    }

    /// A disc image is the master of every track cut out of it: copied out
    /// of Downloads, verified, every row pointed at the copy, and only then
    /// deleted, with the rest of the payload and its empty folder.
    #[test]
    fn a_master_leaves_downloads_verified_and_the_rest_goes() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = ImportConfig::with_root(dir.path());
        let album = cfg.downloads_dir.join("Album");
        std::fs::create_dir_all(&album).unwrap();
        let image = album.join("CDImage.flac");
        std::fs::write(&image, b"the whole disc").unwrap();
        std::fs::write(album.join("CDImage.cue"), b"FILE").unwrap();
        let hash = nikgob_import::fsutil::hash_file(&image).unwrap();
        let lib = Library::open_in_memory().unwrap();
        let tracks = [master_of(&lib, "ih", &hash, "Album/CDImage.flac"), master_of(&lib, "ih", &hash, "Album/CDImage.flac")];
        // The import kept its sheet with it.
        std::fs::create_dir_all(cfg.masters_dir()).unwrap();
        std::fs::write(cfg.masters_dir().join(format!("{hash}.cue")), b"FILE").unwrap();

        let left = clean_payloads(&lib, &cfg, vec![("ih".into(), vec![image.clone(), album.join("CDImage.cue")])]);
        assert!(left.is_empty(), "{left:?}");
        let dest = cfg.masters_dir().join(format!("{hash}.flac"));
        assert_eq!(std::fs::read(&dest).unwrap(), b"the whole disc");
        for t in tracks {
            assert_eq!(origin_path(&lib, t), dest.to_string_lossy());
        }
        assert!(!album.exists(), "the payload and its folder are gone");
    }

    /// The master of one track leaves Downloads under its name (album
    /// artist, album, number and title, the album's cover beside it), never
    /// over another file there; a later try after the payload stayed takes
    /// that copy as it is.
    #[test]
    fn a_track_s_master_leaves_downloads_under_its_name() {
        use nikgob_core::model::{ArtistCredit, Release, Track};
        let dir = tempfile::tempdir().unwrap();
        let cfg = ImportConfig::with_root(dir.path());
        let album = cfg.downloads_dir.join("Album");
        std::fs::create_dir_all(&album).unwrap();
        let payload = album.join("03 - song.flac");
        std::fs::write(&payload, b"the song").unwrap();
        let hash = nikgob_import::fsutil::hash_file(&payload).unwrap();
        let lib = Library::open_in_memory().unwrap();
        let mut release = Release::new("Группа крови", ArtistCredit::single("Кино", None));
        release.year = Some(1988);
        release.cover_ref = Some("Кино/1988 - Группа крови/cover.jpg".into());
        let release = lib.upsert_release(&release).unwrap();
        let mut track = Track::new("Закрой за мной дверь", ArtistCredit::single("Кино", None));
        track.release_id = Some(release.id);
        track.track_no = 3;
        let track = lib.upsert_track(&track).unwrap();
        let cover = cfg.library_dir.join("Кино").join("1988 - Группа крови").join("cover.jpg");
        std::fs::create_dir_all(cover.parent().unwrap()).unwrap();
        std::fs::write(&cover, b"jpeg").unwrap();
        lib.put_master(&Master {
            track_id: track.id,
            codec: Codec::Flac,
            file_hash: hash.clone(),
            size_bytes: 8,
            origin: Some(SourceOrigin::Torrent { info_hash: "ih".into(), path_in_torrent: "Album/03 - song.flac".into() }),
            file_path: None,
            replicas: Vec::new(),
        })
        .unwrap();
        // Another file holds the name already.
        let folder = cfg.masters_dir().join("Кино").join("1988 - Группа крови");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("03 - Закрой за мной дверь.flac"), b"another file").unwrap();

        let left = clean_payloads(&lib, &cfg, vec![("ih".into(), vec![payload.clone()])]);
        assert!(left.is_empty(), "{left:?}");
        let dest = folder.join("03 - Закрой за мной дверь (2).flac");
        assert_eq!(std::fs::read(&dest).unwrap(), b"the song");
        assert_eq!(std::fs::read(folder.join("03 - Закрой за мной дверь.flac")).unwrap(), b"another file");
        assert_eq!(std::fs::read(folder.join("cover.jpg")).unwrap(), b"jpeg");
        let m = lib.get_master(track.id).unwrap().unwrap();
        assert_eq!(m.file_path.as_deref(), Some(&*dest.to_string_lossy()));
        assert_eq!(origin_path(&lib, track.id), dest.to_string_lossy());
        assert!(!album.exists());

        // The payload stayed last time: the copy is taken, none written again.
        std::fs::create_dir_all(&album).unwrap();
        std::fs::write(&payload, b"the song").unwrap();
        assert!(clean_payloads(&lib, &cfg, vec![("ih".into(), vec![payload.clone()])]).is_empty());
        assert!(!payload.exists());
        let mut names: Vec<_> = std::fs::read_dir(&folder).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        assert_eq!(names, vec!["03 - Закрой за мной дверь (2).flac", "03 - Закрой за мной дверь.flac", "cover.jpg"]);
    }

    /// A disc image only one of whose tracks the library has is still an
    /// image: it leaves Downloads as `{hash}.<ext>` beside its kept sheet,
    /// never under a track's name.
    #[test]
    fn a_partly_imported_disc_image_stays_flat() {
        use nikgob_core::model::{ArtistCredit, Track};
        let dir = tempfile::tempdir().unwrap();
        let cfg = ImportConfig::with_root(dir.path());
        let album = cfg.downloads_dir.join("Album");
        std::fs::create_dir_all(&album).unwrap();
        let image = album.join("CDImage.flac");
        std::fs::write(&image, b"the whole disc").unwrap();
        let hash = nikgob_import::fsutil::hash_file(&image).unwrap();
        let lib = Library::open_in_memory().unwrap();
        let track = lib.upsert_track(&Track::new("Одна песня", ArtistCredit::single("Кино", None))).unwrap();
        lib.put_master(&Master {
            track_id: track.id,
            codec: Codec::Flac,
            file_hash: hash.clone(),
            size_bytes: 14,
            origin: Some(SourceOrigin::Torrent { info_hash: "ih".into(), path_in_torrent: "Album/CDImage.flac".into() }),
            file_path: None,
            replicas: Vec::new(),
        })
        .unwrap();
        std::fs::create_dir_all(cfg.masters_dir()).unwrap();
        std::fs::write(cfg.masters_dir().join(format!("{hash}.cue")), b"FILE").unwrap();

        assert!(clean_payloads(&lib, &cfg, vec![("ih".into(), vec![image.clone()])]).is_empty());
        let dest = cfg.masters_dir().join(format!("{hash}.flac"));
        assert_eq!(std::fs::read(&dest).unwrap(), b"the whole disc");
        assert_eq!(origin_path(&lib, track.id), dest.to_string_lossy());
        assert_eq!(lib.get_master(track.id).unwrap().unwrap().file_path, None);
        assert!(!cfg.masters_dir().join("Кино").exists(), "no folder by name");
    }

    /// The cue sheet of a disc image of which one track came stays in
    /// Downloads while the masters folder has no copy of it (its sidecar
    /// names a sheet the copy of which failed); it goes once its very copy
    /// is kept, and a torrent without an image lets its sheet go.
    #[test]
    fn the_sheet_of_a_one_track_image_stays_until_its_copy_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let masters = dir.path().join("m");
        std::fs::create_dir_all(&masters).unwrap();
        let sheet = dir.path().join("disc.cue");
        std::fs::write(&sheet, b"FILE \"CDImage.flac\" WAVE").unwrap();
        let one = |hash: &str| Master {
            track_id: TrackId::new(),
            codec: Codec::Flac,
            file_hash: hash.into(),
            size_bytes: 1,
            origin: None,
            file_path: None,
            replicas: Vec::new(),
        };
        let masters_rows = vec![one("img")];
        std::fs::write(masters.join("img.json"), br#"{"track_id":"x","cue":"disc.cue"}"#).unwrap();
        assert!(!sheet_kept(&sheet, &masters, &masters_rows), "no copy of the sheet: it stays");
        std::fs::write(masters.join("img.cue"), b"another sheet").unwrap();
        assert!(!sheet_kept(&sheet, &masters, &masters_rows), "a different copy: it stays");
        std::fs::write(masters.join("img.cue"), std::fs::read(&sheet).unwrap()).unwrap();
        assert!(sheet_kept(&sheet, &masters, &masters_rows), "its very copy is kept");
        assert!(sheet_kept(&sheet, &masters, &[one("track")]), "no image: the sheet may go");
    }

    /// A master whose copy does not verify stays where it is, with its row,
    /// and comes back for a later try; nothing half-copied is left behind.
    #[test]
    fn a_master_that_does_not_verify_stays_for_a_retry() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = ImportConfig::with_root(dir.path());
        let album = cfg.downloads_dir.join("Album");
        std::fs::create_dir_all(&album).unwrap();
        let image = album.join("CDImage.flac");
        std::fs::write(&image, b"changed since its import").unwrap();
        let log = album.join("rip.log");
        std::fs::write(&log, b"log").unwrap();
        let lib = Library::open_in_memory().unwrap();
        let track = master_of(&lib, "ih", "0000", "Album/CDImage.flac");

        let left = clean_payloads(&lib, &cfg, vec![("ih".into(), vec![image.clone(), log.clone()])]);
        assert_eq!(left, vec![("ih".to_owned(), vec![image.clone()])]);
        assert!(image.is_file());
        assert!(!log.exists());
        assert_eq!(origin_path(&lib, track), "Album/CDImage.flac");
        let in_masters: Vec<_> = std::fs::read_dir(cfg.masters_dir()).map(|d| d.flatten().collect()).unwrap_or_default();
        assert!(in_masters.is_empty(), "{in_masters:?}");
        // Later tries wait longer, up to a day.
        assert_eq!(cleanup_retry_delay(1), Duration::from_secs(60));
        assert_eq!(cleanup_retry_delay(2), Duration::from_secs(120));
        assert_eq!(cleanup_retry_delay(40), Duration::from_secs(86_400));
    }

    /// A master an earlier try copied and repointed but could not delete:
    /// known again by its hash, its copy checked again before the payload
    /// goes (copied again when the copy went missing or went bad); kept
    /// when the masters folder cannot take it.
    #[test]
    fn a_repointed_master_is_checked_again_before_it_goes() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = ImportConfig::with_root(dir.path());
        let album = cfg.downloads_dir.join("Album");
        std::fs::create_dir_all(&album).unwrap();
        let image = album.join("CDImage.flac");
        std::fs::write(&image, b"the whole disc").unwrap();
        let hash = nikgob_import::fsutil::hash_file(&image).unwrap();
        let dest = cfg.masters_dir().join(format!("{hash}.flac"));
        let lib = Library::open_in_memory().unwrap();
        let tracks = [master_of(&lib, "ih", &hash, "Album/CDImage.flac"), master_of(&lib, "ih", &hash, "Album/CDImage.flac")];
        for t in tracks {
            lib.set_master_origin_path(t, &dest.to_string_lossy()).unwrap();
        }

        // The masters folder cannot be made (a file is in its way): kept.
        std::fs::create_dir_all(cfg.masters_dir().parent().unwrap()).unwrap();
        std::fs::write(cfg.masters_dir(), b"in the way").unwrap();
        let left = clean_payloads(&lib, &cfg, vec![("ih".into(), vec![image.clone()])]);
        assert_eq!(left, vec![("ih".to_owned(), vec![image.clone()])]);
        assert!(image.is_file());
        std::fs::remove_file(cfg.masters_dir()).unwrap();

        // The copy went bad: written again from the payload, then it goes.
        std::fs::create_dir_all(cfg.masters_dir()).unwrap();
        std::fs::write(&dest, b"damaged").unwrap();
        let left = clean_payloads(&lib, &cfg, vec![("ih".into(), vec![image.clone()])]);
        assert!(left.is_empty(), "{left:?}");
        assert_eq!(std::fs::read(&dest).unwrap(), b"the whole disc");
        assert!(!image.exists());
        for t in tracks {
            assert_eq!(origin_path(&lib, t), dest.to_string_lossy());
        }

        // The copy is gone: copied again.
        std::fs::create_dir_all(&album).unwrap();
        std::fs::write(&image, b"the whole disc").unwrap();
        std::fs::remove_file(&dest).unwrap();
        assert!(clean_payloads(&lib, &cfg, vec![("ih".into(), vec![image.clone()])]).is_empty());
        assert_eq!(std::fs::read(&dest).unwrap(), b"the whole disc");
    }

    /// The cue sheet of a disc image goes only when the copy kept with the
    /// image is the same sheet; a sheet of a torrent without an image goes.
    #[test]
    fn a_cue_sheet_goes_only_with_its_kept_copy() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = ImportConfig::with_root(dir.path());
        let album = cfg.downloads_dir.join("Album");
        std::fs::create_dir_all(&album).unwrap();
        let image = album.join("CDImage.flac");
        std::fs::write(&image, b"the whole disc").unwrap();
        let cue = album.join("CDImage.cue");
        std::fs::write(&cue, b"FILE CDImage.flac").unwrap();
        let hash = nikgob_import::fsutil::hash_file(&image).unwrap();
        let lib = Library::open_in_memory().unwrap();
        master_of(&lib, "ih", &hash, "Album/CDImage.flac");
        master_of(&lib, "ih", &hash, "Album/CDImage.flac");

        // Its copy was not kept: the sheet stays, the image goes.
        let left = clean_payloads(&lib, &cfg, vec![("ih".into(), vec![image.clone(), cue.clone()])]);
        assert_eq!(left, vec![("ih".to_owned(), vec![cue.clone()])]);
        assert!(cue.is_file() && !image.exists());
        // A different sheet kept under its name: still stays.
        std::fs::write(cfg.masters_dir().join(format!("{hash}.cue")), b"another sheet").unwrap();
        assert_eq!(clean_payloads(&lib, &cfg, vec![("ih".into(), vec![cue.clone()])]).len(), 1);
        assert!(cue.is_file());
        // The same sheet kept: it goes.
        std::fs::write(cfg.masters_dir().join(format!("{hash}.cue")), b"FILE CDImage.flac").unwrap();
        assert!(clean_payloads(&lib, &cfg, vec![("ih".into(), vec![cue.clone()])]).is_empty());
        assert!(!album.exists());

        // Track files with a sheet, no image among the masters: it goes.
        let other = cfg.downloads_dir.join("Other");
        std::fs::create_dir_all(&other).unwrap();
        let sheet = other.join("Album.cue");
        std::fs::write(&sheet, b"FILE 01.flac").unwrap();
        assert!(clean_payloads(&lib, &cfg, vec![("ih2".into(), vec![sheet.clone()])]).is_empty());
        assert!(!sheet.exists());
    }

    /// The cleanup writes the masters folder only while no one else does
    /// (an import placing a master, a move of the folder).
    #[test]
    fn the_cleanup_waits_for_other_master_writes() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = ImportConfig::with_root(dir.path());
        std::fs::create_dir_all(&cfg.downloads_dir).unwrap();
        let file = cfg.downloads_dir.join("a.log");
        std::fs::write(&file, b"x").unwrap();
        let lib = Library::open_in_memory().unwrap();
        let held = nikgob_import::master_writes();
        let (tx, rx) = mpsc::channel();
        let job = {
            let (lib, cfg, file) = (lib.clone(), cfg.clone(), file.clone());
            std::thread::spawn(move || tx.send(clean_payloads(&lib, &cfg, vec![("ih".into(), vec![file])])).unwrap())
        };
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err(), "ran while the masters folder was held");
        assert!(file.exists());
        drop(held);
        assert!(rx.recv_timeout(Duration::from_secs(10)).unwrap().is_empty());
        job.join().unwrap();
        assert!(!file.exists());
    }

    fn status(hash: &str, state: TorrentState, downloaded: u64, down_bps: u64) -> TorrentStatus {
        TorrentStatus {
            id: 1,
            info_hash: hash.to_owned(),
            name: "Album".to_owned(),
            state,
            progress: 0.0,
            down_bps,
            up_bps: 0,
            downloaded,
            uploaded: 0,
            total: 1_000_000,
            eta: None,
            completed_at: None,
            selected_files: Vec::new(),
            peers: 0,
        }
    }

    #[test]
    fn torrent_stall_triggers_after_zero_progress_past_threshold() {
        let mut tracker = TorrentStallTracker::default();
        let wish = WishlistId::new();
        let t0 = Instant::now();
        let init = status("aa", TorrentState::Initializing, 0, 0);

        assert!(tracker.check(&[(&init, wish)], t0, TORRENT_STALL_TIMEOUT).is_empty());
        assert!(
            tracker
                .check(&[(&init, wish)], t0 + TORRENT_STALL_TIMEOUT - Duration::from_secs(1), TORRENT_STALL_TIMEOUT)
                .is_empty(),
            "not yet past threshold"
        );
        assert_eq!(
            tracker.check(&[(&init, wish)], t0 + TORRENT_STALL_TIMEOUT, TORRENT_STALL_TIMEOUT),
            vec![("aa".to_owned(), wish)],
            "zero progress past threshold triggers stall"
        );
    }

    #[test]
    fn torrent_stall_resets_on_bytes_rate_pause_and_offline() {
        let mut tracker = TorrentStallTracker::default();
        let wish = WishlistId::new();
        let t0 = Instant::now();
        let dl0 = status("bb", TorrentState::Downloading, 100, 0);
        assert!(tracker.check(&[(&dl0, wish)], t0, TORRENT_STALL_TIMEOUT).is_empty());

        // Byte progress resets the timer.
        let t1 = t0 + Duration::from_secs(4 * 60);
        let dl1 = status("bb", TorrentState::Downloading, 200, 0);
        assert!(tracker.check(&[(&dl1, wish)], t1, TORRENT_STALL_TIMEOUT).is_empty());
        assert!(tracker.check(&[(&dl1, wish)], t0 + TORRENT_STALL_TIMEOUT, TORRENT_STALL_TIMEOUT).is_empty());

        // Active download rate resets the timer even before total bytes update.
        let t2 = t1 + Duration::from_secs(4 * 60);
        let dl_rate = status("bb", TorrentState::Downloading, 200, 512);
        assert!(tracker.check(&[(&dl_rate, wish)], t2, TORRENT_STALL_TIMEOUT).is_empty());

        // User-paused torrent never accumulates stall time.
        let paused = status("bb", TorrentState::Paused, 200, 0);
        let t3 = t2 + Duration::from_secs(10 * 60);
        assert!(tracker.check(&[(&paused, wish)], t3, TORRENT_STALL_TIMEOUT).is_empty());
        let resumed = status("bb", TorrentState::Downloading, 200, 0);
        assert!(
            tracker.check(&[(&resumed, wish)], t3 + Duration::from_secs(60), TORRENT_STALL_TIMEOUT).is_empty(),
            "fresh budget after resume"
        );

        // Offline pause resets all tracked timers.
        let t4 = t3 + Duration::from_secs(4 * 60);
        tracker.pause_all(t4);
        assert!(tracker.check(&[(&resumed, wish)], t3 + TORRENT_STALL_TIMEOUT, TORRENT_STALL_TIMEOUT).is_empty());

        // Past threshold from t4: stalls now.
        assert_eq!(
            tracker.check(&[(&resumed, wish)], t4 + TORRENT_STALL_TIMEOUT, TORRENT_STALL_TIMEOUT),
            vec![("bb".to_owned(), wish)]
        );
    }
}
