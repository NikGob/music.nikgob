//! Import, Inbox, the confirmation queue, Trash and lyrics: the parts of the
//! runtime that run on tokio. Results come back to the worker as [`Internal`]
//! messages, so the worker stays the only writer of the view state.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crossbeam_channel::Sender;
use nikgob_core::lyrics::LyricsSource;
use nikgob_core::i18n::status::StoredLine;
use nikgob_core::model::{SourceOrigin, TrackId, WishlistId};
#[cfg(feature = "watch")]
use nikgob_import::InboxWatcher;
use nikgob_import::{ImportConfig, ImportEvent, Importer, ItemId, Stage};
use nikgob_metadata::{Http, Metadata, MetadataConfig};
use nikgob_view::{self as v, Command};

use crate::Worker;

/// What the app hands the runtime to enable importing.
pub struct ImportSetup {
    pub config: ImportConfig,
    /// None = offline: identification from tags only, no lyrics lookups.
    pub metadata: Option<MetadataConfig>,
    /// Watch `Inbox/` for dropped files.
    pub watch_inbox: bool,
    /// Where the torrent client keeps its session.
    pub torrent_state_dir: std::path::PathBuf,
    /// No DHT, listeners, UPnP or local discovery (tests).
    pub torrent_offline: bool,
    /// Where the lyrics models are downloaded;
    /// None = no aligner.
    pub models_dir: Option<std::path::PathBuf>,
}

impl Internal {
    /// What the worker's loop is busy with while it handles this.
    pub(crate) fn turn_name(&self) -> String {
        match self {
            Self::Import(_) => "an import event".into(),
            Self::WishesLater => "the imported likes' wishes".into(),
            Self::Stream(m) => format!("a streaming answer ({})", m.turn_name()),
            Self::Analysis(_) => "the sound analysis".into(),
            Self::Recs(m) => format!("the recommendations ({})", m.turn_name()),
            Self::LyricsFetched(..) | Self::CaptionLanguagesLoaded(..) | Self::LyricsEmbedded(..) | Self::Align(_) => "lyrics".into(),
            Self::Karaoke(_) => "karaoke stems".into(),
            other => format!("a background answer ({:?})", std::mem::discriminant(other)),
        }
    }
}

/// Messages from background tasks to the worker.
pub(crate) enum Internal {
    Import(ImportEvent),
    Resolved {
        item: u64,
        /// The «Хочу скачать» item the file was for.
        wishlist: Option<WishlistId>,
        error: Option<String>,
    },
    LyricsFetched(TrackId, LyricsSource, Result<Option<crate::lyrics::Text>, String>),
    CaptionLanguagesLoaded(TrackId, Vec<v::CaptionTrackInfo>),
    LyricsEmbedded(TrackId, Result<String, String>),
    /// From the lyrics aligner's thread.
    Align(crate::align::Msg),
    /// From the karaoke stem separation thread ([`crate::stems`]).
    Karaoke(crate::stems::Msg),
    Enrich(crate::enrich::Event),
    /// The next likes of a large import take their wishlist items.
    WishesLater,
    TagSuggestions(TrackId, Result<Vec<(String, v::TagEdit)>, String>),
    Retagged(TrackId, Result<(), String>),
    /// An uploader's song took its performer's names.
    Relabeled(TrackId, Result<(), String>),
    /// The file of a track of a wished album followed its new place (its
    /// tags and name): the one-time repair of wished albums' places.
    Placed(TrackId, Result<(), String>),
    TorrentResults(String, Result<Vec<nikgob_core::indexer::Candidate>, String>),
    IndexerChecked(Result<usize, nikgob_core::indexer::IndexerError>),
    #[cfg(feature = "downloads")]
    TorrentStarted(Result<nikgob_torrent::TorrentClient, String>),
    TorrentError(String),
    #[allow(clippy::type_complexity)]
    PayloadFetched(
        usize,
        Result<nikgob_core::indexer::TorrentPayload, String>,
        Box<dyn FnOnce(&mut Worker, nikgob_core::indexer::TorrentPayload) + Send>,
    ),
    #[cfg(feature = "downloads")]
    TorrentFilesListed(usize, Result<nikgob_torrent::TorrentMeta, String>),
    TorrentAdded(Result<crate::torrents::Added, crate::torrents::NotAdded>),
    /// Streaming (stage 3), see [`crate::streams`].
    Stream(crate::streams::Msg),
    /// The background sound analysis, see [`crate::analysis`].
    Analysis(crate::analysis::Msg),
    /// The background spectrum check, see [`crate::quality`].
    Quality(crate::quality::Msg),
    /// Files that hold another song's audio, see [`crate::same_audio`].
    SameAudio(crate::same_audio::Msg),
    /// Recommendations (stage 4), see [`crate::recs`].
    Recs(crate::recs::Msg),
    /// Real art of a stream track's video thumbnail, see
    /// [`crate::stream_covers`].
    StreamCover(crate::stream_covers::Found),
    /// «Обновить обложку» of an album came back, see
    /// [`crate::cover_refresh`].
    CoverRefreshed(nikgob_core::model::ReleaseId, Result<crate::cover_refresh::Refreshed, String>),
    #[cfg(feature = "downloads")]
    SeedStopped(Vec<nikgob_torrent::TorrentStatus>),
    /// A stopped-torrent cleanup job ended: the files it left, by torrent.
    TorrentCleanupDone(Vec<(String, Vec<PathBuf>)>),
    /// A look at Soulseek for «Раздача».
    Sharing(crate::sharing::SlskPoll),
    MastersMoveProgress {
        job: u64,
        done: usize,
        total: usize,
        file: String,
    },
    MastersMoved {
        job: u64,
        old_dir: PathBuf,
        new_dir: PathBuf,
        result: std::result::Result<nikgob_import::RelocateReport, nikgob_import::ImportError>,
    },
    /// The local API's retag wrote these tracks (and failed on `failed`).
    ApiRetagged { done: Vec<TrackId>, failed: usize },
}

/// Bits above this mark ids of import jobs in the shared "Загрузки" lists;
/// torrent jobs use small ids.
pub(crate) const IMPORT_ID: u64 = 1 << 48;

struct Progress {
    title: String,
    files: usize,
    done: usize,
    imported: usize,
    duplicates: usize,
    failed: usize,
    parked: usize,
    current: Option<(String, Stage)>,
    last_error: Option<String>,
    /// Titles of the files that held another song's audio.
    wrong: Vec<String>,
}

/// Ids of history entries loaded from the job log (above any job id of
/// this session).
pub(crate) const LOGGED_ID: u64 = 1 << 40;
/// The bit of the job of a move of the masters folder in `jobs`.
const MOVE_JOB: u64 = 1 << 41;
/// An import that waits ([`Worker::start_later_imports`]): its files, its
/// title, where they came from, what they are for.
pub(crate) type LaterImport = (Vec<PathBuf>, String, SourceOrigin, nikgob_import::ImportTargets);

/// A persisted job as a history row; `kind_bit` is [`IMPORT_ID`] or 0.
/// Its strings are what the job log keeps — the data of the lines (see
/// [`nikgob_core::i18n::status::StoredLine`]) — and [`shown_job_in`] words
/// them when the history is shown.
pub(crate) fn logged_job(e: &nikgob_library::JobLogEntry, kind_bit: u64) -> v::Job {
    v::Job {
        id: kind_bit | LOGGED_ID | e.seq.max(0) as u64,
        title: e.title.clone(),
        subtitle: e.subtitle.clone(),
        progress: Some(1.0),
        rate: None,
        eta: None,
        paused: false,
        queued: false,
        controllable: false,
        pausable: false,
        error: e.error.clone(),
        at: e.at,
    }
}

/// A history row in `loc`'s words: a title, a summary or an error kept as
/// data is said here, and the words a version before wrote are shown as
/// they were read. Logged before it was put in the past tense, the line of
/// files that waited for «Подтверди» still said they wait, and is said as
/// done.
pub(crate) fn shown_job_in(loc: nikgob_core::i18n::Locale, j: &v::Job) -> v::Job {
    let words = |s: &str| nikgob_core::i18n::status::job_line_words_in(loc, s);
    v::Job {
        title: words(&j.title),
        // Old rows are Russian: their «ждут подтверждения» is put in the past
        // tense only in Russian, never spliced into English.
        subtitle: match loc {
            nikgob_core::i18n::Locale::Ru => words(&j.subtitle).replace(LEGACY_PARKED, &parked_in(loc)),
            _ => words(&j.subtitle),
        },
        error: j.error.as_deref().map(words),
        ..j.clone()
    }
}

/// A finished import's files that went to «Подтверди» (a history line, so
/// in the past: they may be long confirmed).
fn parked_in(loc: nikgob_core::i18n::Locale) -> String {
    nikgob_core::i18n::status_in(loc).parked.to_owned()
}

/// What versions before the summaries were translated wrote for
/// [`parked_in`]; only read, never written.
const LEGACY_PARKED: &str = "ждут подтверждения";

/// Collapses whitespace/newlines and truncates an import failure reason to a
/// single concise line for toasts and history entries.
fn concise_error_line(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut prev_space = false;
    for ch in raw.trim().chars() {
        let c = if ch.is_whitespace() { ' ' } else { ch };
        if c == ' ' {
            if prev_space {
                continue;
            }
            prev_space = true;
        } else {
            prev_space = false;
        }
        if out.chars().count() >= max_chars {
            out.push('…');
            break;
        }
        out.push(c);
    }
    out
}

/// Formats a user-facing import failure toast that names the concrete failing
/// file/reason instead of a cryptic `"Import: added 0 · errors 1"`.
fn format_import_error_toast(
    import_label: &str,
    summary: &str,
    imported: usize,
    failed: usize,
    last_error: Option<&str>,
) -> String {
    let detail = last_error
        .map(|e| concise_error_line(e, 140))
        .filter(|s| !s.is_empty());
    match detail {
        Some(detail) if imported == 0 && failed == 1 => format!("{import_label}: {detail}"),
        Some(detail) => format!("{import_label}: {summary} — {detail}"),
        None => format!("{import_label}: {summary}"),
    }
}

/// "История" newest first: the torrents, imports and service imports are
/// kept apart and each part is spliced in on its own.
pub(crate) fn sort_history(history: &mut [v::Job]) {
    history.sort_by_key(|j| std::cmp::Reverse(j.at));
}

/// Job-log kind of the one line of a «Хочу скачать» item: `wish:<id>`.
pub(crate) const WISH_KIND: &str = "wish:";
/// Tracks of «Скачано» loaded at a time.
pub(crate) const DOWNLOADED_PAGE: usize = 500;

pub(crate) fn wish_kind(id: WishlistId) -> String {
    format!("{WISH_KIND}{id}")
}

/// A line older versions wrote for a wished download on every refusal or
/// retry, each its own ("Tidal: … · не дал скачать: ошибка 403 · попробую
/// в 21:48", "Скачано 1 из 10 — остальное попробую в …"). Those versions
/// said the state in words; these are the words they wrote (read, never
/// written now: a wish's line carries its own [`WISH_KIND`]).
const LEGACY_WISH_WORDS: [&str; 4] = ["не дал", "Не дал", "попробую", "поищу снова"];

/// Whether `e` is one of those older lines.
fn old_wish_line(e: &nikgob_library::JobLogEntry) -> bool {
    e.kind == "import"
        && [e.subtitle.as_str(), e.error.as_deref().unwrap_or_default()]
            .iter()
            .any(|t| LEGACY_WISH_WORDS.iter().any(|w| t.contains(*w)))
}

/// What a wish's line is about: its title without the source an older
/// line began with ("Tidal: Eve — Underdog" → "Eve — Underdog"). Those
/// lines are history: written in Russian before the UI could be English,
/// or with the English labels since, so both names of every source are
/// tried, whatever the locale is now.
fn wish_key(title: &str) -> &str {
    nikgob_core::source::SourceKey::ALL
        .iter()
        .flat_map(|k| {
            [k.display_name_in(nikgob_core::i18n::Locale::Ru), k.display_name_in(nikgob_core::i18n::Locale::En)]
        })
        .find_map(|name| title.strip_prefix(name).and_then(|t| t.strip_prefix(": ")))
        .unwrap_or(title)
}

/// The history kept across restarts (newest first), one line per wish: of
/// a wish's lines (its own one, or the many older versions wrote) only the
/// newest stays.
pub(crate) fn kept_history(entries: Vec<nikgob_library::JobLogEntry>) -> Vec<nikgob_library::JobLogEntry> {
    let mut seen: HashSet<String> = HashSet::new();
    entries
        .into_iter()
        .filter(|e| {
            if !e.kind.starts_with(WISH_KIND) && !old_wish_line(e) {
                return true;
            }
            seen.insert(wish_key(&e.title).to_owned())
        })
        .collect()
}

/// How an import job was started, used to decide whether a successful
/// completion emits a user-facing toast.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ImportJobKind {
    /// Explicit manual user import (`Command::ImportFiles` / `ImportFolder`).
    Manual,
    /// Background / automatic import (wishlist, torrent, Soulseek, Inbox watcher).
    Background,
    /// Stream fallback save (`SourceOrigin::Stream`).
    YtFallback,
}

pub(crate) struct ImportService {
    rt: tokio::runtime::Runtime,
    importer: Importer,
    http: Option<(String, Http)>,
    metadata: Option<Metadata>,
    watch_inbox: bool,
    #[cfg(feature = "watch")]
    watcher: Option<InboxWatcher>,
    internal: Sender<Internal>,
    jobs: BTreeMap<u64, Progress>,
    titles: HashMap<u64, String>,
    /// Origin classification of tracked jobs, for completion toast gating.
    job_kinds: HashMap<u64, ImportJobKind>,
    /// Jobs started but whose `Started` event has not reached the worker yet.
    launching: HashMap<u64, Instant>,
    /// Jobs of «Хочу скачать» items: the item settles when its job ends.
    wish_jobs: HashMap<u64, WishlistId>,
    /// Parked items being imported right now (already out of `pending`).
    resolving: usize,
    history: VecDeque<v::Job>,
    /// The history line of each «Хочу скачать» item that has one, by its
    /// job-log kind ([`wish_kind`]): a new state replaces it.
    wish_lines: HashMap<String, u64>,
    dirty: bool,
    last_reload: Instant,
    /// Lyrics lookups on their way: a source is asked once at a time.
    pub(crate) lyrics_asking: HashSet<(TrackId, LyricsSource)>,
    /// Background lyrics backfill and artist photos.
    pub(crate) enrich: crate::enrich::Enrich,
    pub(crate) lyrics_cache: HashMap<TrackId, crate::lyrics::TrackLyrics>,
    /// `lyrics_cache` keys, least recently stored first.
    pub(crate) lyrics_order: VecDeque<TrackId>,
    /// Lyrics to write into files that were playing (or preloaded) when the
    /// text settled: rewriting a file under the decoder shifts its pages.
    pub(crate) embed_later: HashSet<TrackId>,
    /// New settings, applied once nothing is importing.
    reconfigure: Option<ImportConfig>,
    import_online: bool,
    next_move_id: u64,
}

impl ImportService {
    pub(crate) fn start(
        setup: ImportSetup,
        library: nikgob_library::Library,
        internal: Sender<Internal>,
        import_online: bool,
    ) -> Option<Self> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("nikgob-import")
            .enable_all()
            .build()
            .map_err(|e| log::error!("import runtime: {e}"))
            .ok()?;
        let (http, metadata) = match setup.metadata.as_ref() {
            Some(c) => match Http::new(c) {
                Ok(h) => {
                    let meta = Metadata::from_http(h.clone(), c)
                        .map_err(|e| log::warn!("online metadata disabled: {e}"))
                        .ok();
                    (Some((c.contact.clone(), h)), meta)
                }
                Err(e) => {
                    log::warn!("online metadata disabled: {e}");
                    (None, None)
                }
            },
            None => (None, None),
        };
        if let Some(meta) = &metadata {
            crate::lyrics::restore_pauses(meta, &library);
        }
        // Albums imported before folders were imported as a whole may be in pieces.
        match nikgob_import::merge_split_releases(&library) {
            Ok(0) => {}
            Ok(n) => log::info!("merged {n} split releases"),
            Err(e) => log::warn!("merging split releases: {e}"),
        }
        let clients = if import_online { metadata.clone() } else { None };
        let importer = Importer::new(setup.config, library.clone(), clients);
        // Once: albums a torrent brought in pieces (each file under a
        // stranger) go back together, files moved with them.
        match importer.repair_torrent_identities(true) {
            Ok(r) if !r.moved.is_empty() || !r.folded.is_empty() => log::info!(
                "torrent albums repaired: {} tracks back, {} releases folded, {} files moved",
                r.moved.len(),
                r.folded.len(),
                r.files_moved
            ),
            Ok(_) => {}
            Err(e) => log::warn!("repairing torrent albums: {e}"),
        }
        // Once: the composers and guests the first rule of that repair
        // replaced with the album artist get their own names back.
        match importer.repair_torrent_artists(true) {
            Ok(b) if !b.is_empty() => log::info!("torrent tracks given their own artist back: {}", b.len()),
            Ok(_) => {}
            Err(e) => log::warn!("giving torrent tracks their artists back: {e}"),
        }
        // Finished imports survive a restart ("Загрузки → История"), and
        // so does the latest line of each wished download.
        let mut kept = kept_history(library.job_log_with("import", WISH_KIND, 200).unwrap_or_default());
        kept.truncate(100);
        let wish_lines: HashMap<String, u64> = kept
            .iter()
            .filter(|e| e.kind.starts_with(WISH_KIND))
            .map(|e| (e.kind.clone(), logged_job(e, IMPORT_ID).id))
            .collect();
        let mut svc = Self {
            rt,
            importer,
            http,
            metadata,
            watch_inbox: setup.watch_inbox,
            #[cfg(feature = "watch")]
            watcher: None,
            internal,
            jobs: BTreeMap::new(),
            titles: HashMap::new(),
            job_kinds: HashMap::new(),
            launching: HashMap::new(),
            wish_jobs: HashMap::new(),
            resolving: 0,
            history: kept.iter().map(|e| logged_job(e, IMPORT_ID)).collect(),
            wish_lines,
            dirty: false,
            last_reload: Instant::now(),
            lyrics_asking: HashSet::new(),
            enrich: Default::default(),
            lyrics_cache: HashMap::new(),
            lyrics_order: VecDeque::new(),
            embed_later: HashSet::new(),
            reconfigure: None,
            import_online,
            next_move_id: 0,
        };
        svc.attach();

        // Trash older than 30 days goes for good, once per start: deleted
        // tracks first (with their files and masters), then replaced files.
        let lib = library;
        let cfg = svc.config().clone();
        svc.rt.spawn_blocking(move || {
            match nikgob_import::purge_deleted_tracks(&lib, &cfg, nikgob_import::TRASH_DAYS) {
                Ok(r) if r.rows > 0 => log::info!("deleted tracks purge: {r:?}"),
                Ok(_) => {}
                Err(e) => log::warn!("deleted tracks purge: {e}"),
            }
            match nikgob_import::trash_purge(&lib, nikgob_import::TRASH_DAYS) {
                Ok(r) if r.rows > 0 => log::info!("trash purge: {r:?}"),
                Ok(_) => {}
                Err(e) => log::warn!("trash purge: {e}"),
            }
            // Masters on their way to the Trash when the player stopped:
            // finished or undone first, from what can be verified (kept on
            // their way otherwise).
            match nikgob_import::trash::recover_master_moves(&lib, &cfg.trash_dir) {
                Ok(n) if n > 0 => log::info!("master moves settled: {n}"),
                Ok(_) => {}
                Err(e) => log::warn!("master moves not settled: {e}"),
            }
            // Masters let go of once the devices held copies of them.
            match nikgob_import::trash::purge_trashed_masters(&lib, &cfg.trash_dir, nikgob_import::TRASH_DAYS) {
                Ok(r) if r.rows > 0 => log::info!("trashed masters purge: {r:?}"),
                Ok(_) => {}
                Err(e) => log::warn!("trashed masters purge: {e}"),
            }
        });
        Some(svc)
    }

    /// Forwards the importer's events and starts the Inbox watcher.
    fn attach(&mut self) {
        let mut sub = self.importer.subscribe();
        let tx = self.internal.clone();
        self.rt.spawn(async move {
            use tokio::sync::broadcast::error::RecvError;
            loop {
                match sub.recv().await {
                    Ok(ev) => {
                        if tx.send(Internal::Import(ev)).is_err() {
                            break;
                        }
                    }
                    Err(RecvError::Lagged(n)) => log::warn!("import events lagged by {n}"),
                    Err(RecvError::Closed) => break,
                }
            }
        });
        #[cfg(feature = "watch")]
        if self.watch_inbox {
            let _guard = self.rt.enter();
            self.watcher = self
                .importer
                .watch_inbox()
                .map_err(|e| log::warn!("Inbox watcher: {e}"))
                .ok();
        }
    }

    pub(crate) fn importer(&self) -> &Importer {
        &self.importer
    }

    pub(crate) fn metadata(&self) -> Option<Metadata> {
        self.metadata.clone()
    }

    pub(crate) fn http(&self) -> Option<Http> {
        self.http.as_ref().map(|(_, h)| h.clone())
    }

    pub(crate) fn http_for(&self, contact: &str) -> Option<Http> {
        self.http
            .as_ref()
            .filter(|(c, _)| c == contact)
            .map(|(_, h)| h.clone())
    }

    pub(crate) fn internal(&self) -> Sender<Internal> {
        self.internal.clone()
    }

    pub(crate) fn spawn<F>(&self, f: F)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        self.rt.spawn(f);
    }

    pub(crate) fn spawn_blocking(&self, f: impl FnOnce() + Send + 'static) {
        self.rt.spawn_blocking(f);
    }

    pub(crate) fn config(&self) -> &ImportConfig {
        self.importer.config()
    }

    pub(crate) fn block_on<F: std::future::Future>(&self, f: F) -> F::Output {
        self.rt.block_on(f)
    }

    /// A move of the masters folder runs (its job is in `jobs` until its
    /// end is handled).
    pub(crate) fn moving_masters(&self) -> bool {
        self.jobs.keys().any(|id| id & MOVE_JOB != 0)
    }

    pub(crate) fn idle(&self) -> bool {
        self.jobs.is_empty()
            && self.importer.pending().is_empty()
            && self.resolving == 0
            && self.launching.is_empty()
    }

    /// Nothing is reading files: no job, no item waiting for the user, and no
    /// work in the gaps between those (a job whose `Started` has not arrived
    /// yet, a parked item being resolved). Payload cleanup waits for this;
    /// deleting a file the importer is about to read would lose it, and with
    /// it a lossless master.
    pub(crate) fn quiet(&self) -> bool {
        let stale = Duration::from_secs(300);
        self.idle()
            && self.resolving == 0
            && self.launching.values().all(|at| at.elapsed() > stale)
    }

    fn apply_reconfigure(&mut self) {
        if !self.idle() {
            return;
        }
        let Some(cfg) = self.reconfigure.take() else { return };
        #[cfg(feature = "watch")]
        {
            self.watcher = None;
        }
        let lib = self.importer.library().clone();
        let clients = if self.import_online { self.metadata.clone() } else { None };
        self.importer = Importer::new(cfg, lib, clients);
        self.attach();
        log::info!("importer reconfigured");
    }

    /// Files waiting in «Подтверди».
    pub(crate) fn pending(&self) -> Vec<nikgob_import::ConfirmItem> {
        self.importer.pending()
    }

    fn view_in(&self, loc: nikgob_core::i18n::Locale) -> (Vec<v::Job>, Vec<v::Confirm>, Vec<v::Job>) {
        let strings = nikgob_core::i18n::status_in(loc);
        let active = self
            .jobs
            .iter()
            .map(|(&id, p)| {
                let subtitle = match &p.current {
                    Some((file, stage)) => format!("{} · {}", stage_label_in(*stage, loc), file),
                    None => strings.preparing_files.to_owned(),
                };
                v::Job {
                    id: IMPORT_ID | id,
                    title: nikgob_core::i18n::status::fmt_import_title_in(
                        loc,
                        &nikgob_core::i18n::status::job_line_words_in(loc, &p.title),
                        p.done,
                        p.files,
                    ),
                    subtitle,
                    progress: import_progress(p.done, p.files),
                    rate: None,
                    eta: None,
                    paused: false,
                    queued: false,
                    // Cancelled, what it added goes back; never paused.
                    // Masters relocation jobs cannot be cancelled mid-move.
                    controllable: id & MOVE_JOB == 0,
                    pausable: false,
                    error: p.last_error.clone(),
                    at: 0,
                }
            })
            .collect();
        let confirm = self
            .importer
            .pending()
            .into_iter()
            .map(|item| {
                let file = item
                    .path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let title = match (&item.tag_title, &item.tag_artist) {
                    (Some(t), Some(a)) => format!("{t} — {a}"),
                    (Some(t), None) => t.clone(),
                    _ => file.clone(),
                };
                let mut origin = nikgob_core::i18n::status::fmt_file_origin_in(loc, &file);
                if let Some(ms) = item.duration_ms {
                    origin.push_str(&format!(" · {}", fmt_duration(Duration::from_millis(ms.into()))));
                }
                // What the file really is («FLAC из MP3 ~320»).
                if let Some(q) = &item.quality {
                    origin.push_str(&format!(" · {}", q.words_in(loc)));
                }
                // The file's own tags come first; the best other answer is
                // the one to take.
                let recommended = item
                    .options
                    .iter()
                    .position(|o| o.source != nikgob_import::events::TAGS_OPTION)
                    .unwrap_or(0);
                v::Confirm {
                    yes_no: false,
                    id: IMPORT_ID | item.id.0,
                    title,
                    origin,
                    options: item
                        .options
                        .iter()
                        .enumerate()
                        .map(|(i, o)| {
                            let mut detail = Vec::new();
                            if let Some(a) = &o.album {
                                detail.push(match o.year {
                                    Some(y) => format!("{a} ({y})"),
                                    None => a.clone(),
                                });
                            } else if let Some(y) = o.year {
                                detail.push(y.to_string());
                            }
                            if let Some(n) = o.track_no {
                                detail.push(format!("№{n}"));
                            }
                            if let Some(ms) = o.duration_ms {
                                detail.push(fmt_duration(Duration::from_millis(ms.into())));
                            }
                            match o.source {
                                nikgob_import::events::TAGS_OPTION => {
                                    detail.push(strings.file_tags.to_owned());
                                }
                                nikgob_import::events::STREAM_OPTION => {
                                    detail.push(strings.liked_stream_track.to_owned());
                                }
                                source => {
                                    detail.push(nikgob_core::i18n::status::fmt_match_in(loc, (o.score * 100.0) as f32));
                                    detail.push(match source {
                                        "musicbrainz" => "MusicBrainz".to_owned(),
                                        "deezer" => "Deezer".to_owned(),
                                        other => other.to_owned(),
                                    });
                                }
                            }
                            let artist = if o.artist.is_empty() { strings.unknown_artist } else { o.artist.as_str() };
                            v::ConfirmOption {
                                label: format!("{} — {artist}", o.title),
                                detail: detail.join(" · "),
                                recommended: i == recommended,
                            }
                        })
                        .collect(),
                    // The file's own tags are an option of their own.
                    skip_label: String::new(),
                    accept_label: strings.import_button.into(),
                    pick: None,
                    question: strings.which_track.into(),
                }
            })
            .collect();
        (active, confirm, self.history.iter().map(|j| shown_job_in(loc, j)).collect())
    }
}

/// What the import does with a file now, as its row says it.
fn stage_label_in(s: Stage, loc: nikgob_core::i18n::Locale) -> &'static str {
    let strings = nikgob_core::i18n::status_in(loc);
    match s {
        Stage::Probing => strings.stage_probing,
        Stage::Fingerprinting => strings.stage_fingerprinting,
        Stage::Identifying => strings.stage_identifying,
        Stage::QualityCheck => strings.stage_quality,
        Stage::Deciding => strings.stage_deciding,
        Stage::Converting => strings.stage_converting,
        Stage::Tagging => strings.stage_tagging,
        Stage::Placing => strings.stage_placing,
        Stage::Deriving => strings.stage_deriving,
    }
}

/// An import's bar: the files taken of several; one file has no steps to
/// fill (a moving bar, not an empty one).
fn import_progress(done: usize, files: usize) -> Option<f32> {
    (files > 1).then(|| done as f32 / files as f32)
}

fn fmt_duration(d: Duration) -> String {
    let s = d.as_secs();
    format!("{}:{:02}", s / 60, s % 60)
}

fn file_name(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.display().to_string())
}

impl Worker {
    pub(crate) fn publish_downloads(&mut self) {
        let loc = self.state.read().prefs.resolved_locale();
        let Some(svc) = &self.import else { return };
        let (active, confirm, history) = svc.view_in(loc);
        let (next_active, next_confirm, next_history) = {
            let s = self.state.read();
            // Cold-start jobs of the streaming part share the id space.
            let others = |id: u64| id & IMPORT_ID == 0 || id & crate::streams::STREAM_JOB != 0;
            let mut a = s.downloads.active.clone();
            crate::running::put_jobs(&mut a, crate::running::JobKind::Import, active);
            let mut c: Vec<_> = s.downloads.confirm.iter().filter(|x| x.id & IMPORT_ID == 0).cloned().collect();
            c.extend(confirm);
            let mut h: Vec<_> = s.downloads.history.iter().filter(|j| others(j.id)).cloned().collect();
            h.extend(history);
            sort_history(&mut h);
            (a, c, h)
        };
        let mut old = None;
        self.publish(|s| {
            let oa = std::mem::replace(&mut s.downloads.active, next_active);
            let oc = std::mem::replace(&mut s.downloads.confirm, next_confirm);
            let oh = std::mem::replace(&mut s.downloads.history, next_history);
            old = Some((oa, oc, oh));
        });
        drop(old);
    }

    pub(crate) fn import_paths(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        let title = nikgob_core::i18n::status::StoredLine::ImportOf {
            name: file_name(&paths[0]),
            count: paths.len(),
        }
        .encode();
        if self.import_with_origin(paths, title, SourceOrigin::Inbox) {
            self.toast_work(nikgob_core::i18n::errors_in(self.locale()).import_started, None);
        }
    }

    pub(crate) fn import_with_origin(&mut self, paths: Vec<PathBuf>, title: String, origin: SourceOrigin) -> bool {
        self.import_for(paths, title, origin, nikgob_import::ImportTargets::default())
    }

    /// The line of «Загрузки → История» of the wished download `item` (a
    /// source that turned it away, an album that came in part, when it is
    /// tried again): one per item, its latest state replacing the one
    /// before, at the top; kept with the imports' lines over a restart.
    pub(crate) fn wish_line(&mut self, item: WishlistId, title: String, subtitle: String, error: Option<String>) {
        let kind = wish_kind(item);
        let seq = match self.lib.put_job_line(&kind, &title, &subtitle, error.as_deref()) {
            Ok(seq) => seq.max(0) as u64,
            Err(e) => {
                log::warn!("job log: {e}");
                0
            }
        };
        let Some(svc) = &mut self.import else { return };
        let id = IMPORT_ID | LOGGED_ID | seq;
        if let Some(old) = svc.wish_lines.insert(kind, id) {
            svc.history.retain(|j| j.id != old);
        }
        svc.history.push_front(v::Job {
            id,
            title,
            subtitle,
            progress: Some(1.0),
            rate: None,
            eta: None,
            paused: false,
            queued: false,
            controllable: false,
            pausable: false,
            error,
            at: nikgob_library::now_ms(),
        });
        svc.history.truncate(100);
        self.publish_downloads();
    }

    /// The wished download `item` came: its line goes (the import's own
    /// line says what came).
    pub(crate) fn wish_line_drop(&mut self, item: WishlistId) {
        self.invalidate_like_twins();
        let kind = wish_kind(item);
        let Some(svc) = &mut self.import else { return };
        let Some(old) = svc.wish_lines.remove(&kind) else { return };
        svc.history.retain(|j| j.id != old);
        if let Err(e) = self.lib.drop_job_lines(&kind) {
            log::warn!("job log: {e}");
        }
        self.publish_downloads();
    }

    /// A stopped-torrent cleanup ([`crate::torrents`]), a move of the
    /// masters folder, or a pending importer reconfigure runs: no import
    /// starts meanwhile (it could read a payload the cleanup deletes, or put
    /// a master in the old folder before reconfigure finishes).
    pub(crate) fn file_jobs_busy(&self) -> bool {
        self.torrents.cleaning
            || self
                .import
                .as_ref()
                .is_some_and(|svc| svc.moving_masters() || svc.reconfigure.is_some())
    }

    /// Runs any masters-folder relocation deferred while torrent cleanup or
    /// active imports were running, once both are quiet.
    fn maybe_run_deferred_masters_move(&mut self) {
        if self.torrents.cleaning || self.import.as_ref().is_some_and(|svc| !svc.quiet()) {
            return;
        }
        if let Some(chosen) = self.torrents.move_after.take() {
            self.move_masters_dir(chosen);
        }
    }

    /// The imports that waited for [`Self::file_jobs_busy`], once it is over.
    pub(crate) fn start_later_imports(&mut self) {
        if self.file_jobs_busy() {
            return;
        }
        for (paths, title, origin, targets) in std::mem::take(&mut self.torrents.imports_after) {
            self.import_for(paths, title, origin, targets);
        }
    }

    /// An import whose files are meant for `targets` (a wishlist item).
    pub(crate) fn import_for(
        &mut self,
        paths: Vec<PathBuf>,
        title: String,
        origin: SourceOrigin,
        targets: nikgob_import::ImportTargets,
    ) -> bool {
        if self.import.is_none() {
            self.toast_err(nikgob_core::i18n::errors_in(self.locale()).import_unavailable, None);
            return false;
        }
        if paths.is_empty() {
            return false;
        }
        if self.file_jobs_busy() {
            log::info!("import «{title}» waits for the cleanup or the masters move");
            self.torrents.imports_after.push((paths, title, origin, targets));
            return true;
        }
        let Some(svc) = &mut self.import else { return false };
        let wishlist = targets.wishlist;
        let kind = if matches!(origin, SourceOrigin::Stream) {
            ImportJobKind::YtFallback
        } else if wishlist.is_some() || !matches!(origin, SourceOrigin::Inbox) {
            ImportJobKind::Background
        } else {
            ImportJobKind::Manual
        };
        let job = {
            let _guard = svc.rt.enter();
            svc.importer.import_paths_for(paths, origin, targets)
        };
        if let Some(w) = wishlist {
            svc.wish_jobs.insert(job.id.0, w);
        }
        svc.job_kinds.insert(job.id.0, kind);
        svc.titles.insert(job.id.0, title);
        svc.launching.insert(job.id.0, Instant::now());
        // Events arrive through the broadcast subscription; the per-job
        // channel is not needed.
        drop(job);
        true
    }

    /// «Отменить» on an import's row: the importer stops it and takes back
    /// what it added (the files to the Trash, the rows out, a replaced file
    /// back); its line says so once it stopped.
    pub(crate) fn cancel_import(&mut self, job: u64) {
        let Some(svc) = &self.import else { return };
        if !svc.jobs.contains_key(&job) && !svc.launching.contains_key(&job) {
            return;
        }
        svc.importer.cancel(nikgob_import::JobId(job));
        self.toast_work(nikgob_core::i18n::errors_in(self.locale()).import_cancelling, None);
    }

    /// The «Хочу скачать» items whose files are being imported.
    pub(crate) fn importing_wishes(&self) -> std::collections::HashSet<WishlistId> {
        self.import.as_ref().map(|svc| svc.wish_jobs.values().copied().collect()).unwrap_or_default()
    }

    /// The imports running for a «Хочу скачать» item stop and take back
    /// what they added: the item was cancelled.
    pub(crate) fn cancel_imports_of(&mut self, item: WishlistId) {
        let Some(svc) = &self.import else { return };
        for (&job, _) in svc.wish_jobs.iter().filter(|(_, w)| **w == item) {
            log::info!("import {job} of {item} cancelled with its item");
            svc.importer.cancel(nikgob_import::JobId(job));
        }
    }

    pub(crate) fn confirm_choice(&mut self, id: u64, option: Option<usize>) {
        let Some(svc) = &mut self.import else { return };
        let item = id & !IMPORT_ID;
        svc.resolving += 1;
        let importer = svc.importer.clone();
        let wishlist = importer.pending().into_iter().find(|p| p.id.0 == item).and_then(|p| p.wishlist);
        let tx = svc.internal.clone();
        svc.rt.spawn(async move {
            let error = importer
                .resolve(ItemId(item), option)
                .await
                .err()
                .map(|e| e.to_string());
            let _ = tx.send(Internal::Resolved { item, wishlist, error });
        });
    }

    pub(crate) fn internal(&mut self, msg: Internal) {
        match msg {
            Internal::Import(ev) => self.import_event(ev),
            Internal::WishesLater => self.wishes_later_step(),
            Internal::Resolved { item, wishlist, error } => {
                if let Some(svc) = &mut self.import {
                    svc.resolving = svc.resolving.saturating_sub(1);
                    svc.apply_reconfigure();
                }
                if let Some(e) = error {
                    log::warn!("resolving item {item}: {e}");
                    self.toast_err(nikgob_core::i18n::errors_in(self.locale()).import_failed_file, None);
                }
                if let Some(w) = wishlist {
                    self.wish_settle(w);
                }
                self.quality.kick();
                self.reload_after_import();
                self.publish_downloads();
                self.maybe_run_deferred_masters_move();
                self.start_later_imports();
            }
            m @ (Internal::TagSuggestions(..) | Internal::Retagged(..)) => self.tag_result(m),
            Internal::ApiRetagged { done, failed } => self.api_retagged(&done, failed),
            Internal::Relabeled(track, r) => {
                self.quality.kick();
                if let Err(e) = r {
                    log::warn!("relabelling {track}: {e}");
                }
                self.reload_after_import();
            }
            Internal::Placed(track, r) => {
                self.storage_changed();
                self.quality.kick();
                if let Err(e) = r {
                    log::warn!("the file of {track} stays as it was: {e}");
                }
                if let Some(svc) = &mut self.import {
                    svc.dirty = true;
                }
            }
            Internal::TorrentResults(q, r) => self.torrent_results(q, r),
            Internal::IndexerChecked(r) => self.indexer_checked(r),
            #[cfg(feature = "downloads")]
            Internal::TorrentStarted(r) => self.torrent_started(r),
            Internal::TorrentError(e) => {
                log::warn!("torrent: {e}");
                self.toast_err(format!("{}: {e}", nikgob_core::i18n::errors_in(self.locale()).torrent), None);
            }
            Internal::PayloadFetched(i, r, then) => self.payload_fetched(i, r, then),
            #[cfg(feature = "downloads")]
            Internal::TorrentFilesListed(i, r) => self.files_listed(i, r),
            Internal::TorrentAdded(r) => self.torrent_added(r),
            Internal::Stream(m) => self.stream_msg(m),
            Internal::Analysis(m) => self.analysis_msg(m),
            Internal::Quality(m) => self.quality_msg(m),
            Internal::SameAudio(m) => self.same_audio_msg(m),
            Internal::Recs(m) => self.recs_msg(m),
            Internal::StreamCover(f) => self.real_cover_found(f),
            Internal::CoverRefreshed(id, result) => self.release_cover_refreshed(id, result),
            #[cfg(feature = "downloads")]
            Internal::SeedStopped(list) => self.seed_stopped(list),
            Internal::TorrentCleanupDone(left) => self.torrent_cleanup_done(left),
            Internal::MastersMoveProgress {
                job,
                done,
                total,
                file,
            } => {
                if let Some(svc) = &mut self.import
                    && let Some(p) = svc.jobs.get_mut(&job)
                {
                    p.files = total;
                    p.done = done;
                    p.current = Some((file, Stage::Placing));
                }
                self.publish_downloads();
            }
            Internal::MastersMoved {
                job,
                old_dir,
                new_dir,
                result,
            } => {
                if let Some(svc) = &mut self.import {
                    svc.jobs.remove(&job);
                }
                match result {
                    Ok(report) => {
                        let loc = self.locale();
                        if let Some(svc) = &mut self.import {
                            let mut cfg = svc
                                .reconfigure
                                .take()
                                .unwrap_or_else(|| svc.config().clone());
                            cfg.masters_dir = new_dir.clone();
                            svc.reconfigure = Some(cfg);
                            let subtitle = StoredLine::MovedMasters {
                                moved: report.audio_moved,
                                dir: new_dir.display().to_string(),
                            }
                            .encode();
                            svc.history.push_front(v::Job {
                                id: IMPORT_ID | job,
                                title: StoredLine::MovedMastersTitle.encode(),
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
                            svc.history.truncate(100);
                            svc.apply_reconfigure();
                        }
                        self.publish(|s| s.prefs.masters_dir = new_dir.clone());
                        self.storage_changed();
                        self.save_prefs();
                        self.publish_downloads();
                        if report.audio_moved > 0 {
                            self.toast_ok(nikgob_core::i18n::ErrorStrings::fmt_masters_moved_in(loc, report.audio_moved), None);
                        } else {
                            self.toast_ok(nikgob_core::i18n::ErrorStrings::fmt_flac_folder_in(loc, &new_dir.display().to_string()), None);
                        }
                    }
                    Err(err) => {
                        log::error!("moving masters from {} to {}: {err}", old_dir.display(), new_dir.display());
                        if let Some(svc) = &mut self.import {
                            svc.apply_reconfigure();
                        }
                        if self.state.read().prefs.masters_dir != old_dir {
                            self.publish(|s| s.prefs.masters_dir = old_dir);
                            self.save_prefs();
                        }
                        self.publish_downloads();
                        let loc = self.locale();
                        let detail = err.message_in(loc);
                        self.toast_err(nikgob_core::i18n::ErrorStrings::masters_move_failed_in(loc, &detail), None);
                    }
                }
                // Imports asked for while it moved start now, into the
                // folder it moved to.
                self.start_later_imports();
            }
            Internal::Enrich(ev) => self.enrich_event(ev),
            Internal::LyricsFetched(track, source, got) => self.lyrics_fetched(track, source, got),
            Internal::CaptionLanguagesLoaded(track, langs) => self.caption_languages_loaded(track, langs),
            Internal::LyricsEmbedded(track, result) => self.lyrics_embedded(track, result),
            Internal::Align(m) => self.align_msg(m),
            Internal::Karaoke(m) => self.karaoke_msg(m),
            Internal::Sharing(p) => self.share_polled(p),
        }
    }

    fn import_event(&mut self, ev: ImportEvent) {
        // The wishlist hears about every file that landed (or failed).
        match &ev {
            ImportEvent::Imported { track_id, path, .. } => {
                self.storage_changed();
                self.lyrics_imported(*track_id, path);
                self.wish_file_came(*track_id, path);
                self.wish_imported(*track_id, path);
                self.analysis.kick();
                self.quality.kick();
                self.same_audio.kick();
            }
            ImportEvent::Duplicate { job, kept, path, quality } => {
                self.lyrics_imported(*kept, path);
                if let Some(w) = self.import.as_ref().and_then(|s| s.wish_jobs.get(&job.0).copied()) {
                    self.wish_duplicate(w, quality.clone());
                }
                self.wish_imported(*kept, path);
                self.analysis.kick();
            }
            ImportEvent::Failed { path, .. } => {
                self.lyrics_import_failed(path);
                self.wish_import_failed(path);
            }
            ImportEvent::WrongAudio { job, sounds_like, .. } => {
                if let Some(w) = self.import.as_ref().and_then(|s| s.wish_jobs.get(&job.0).copied()) {
                    self.wish_wrong_audio(w, sounds_like.clone());
                }
            }
            _ => {}
        }
        // An import for a better copy says what came of it in plain words.
        let (upgrade_job, dup) = match &ev {
            ImportEvent::Finished { job, .. } => {
                match self.import.as_ref().and_then(|s| s.wish_jobs.get(&job.0).copied()) {
                    Some(w) if self.is_upgrade(w) => (true, self.upgrade_dup(w)),
                    _ => (false, None),
                }
            }
            _ => (false, None),
        };
        let Some(svc) = &mut self.import else { return };
        let mut finished = None;
        let mut parked_for = None;
        match ev {
            ImportEvent::Started { job, files } => {
                svc.launching.remove(&job.0);
                let title = svc
                    .titles
                    .remove(&job.0)
                    .unwrap_or_else(|| StoredLine::ImportFromInbox.encode());
                svc.jobs.insert(
                    job.0,
                    Progress {
                        title,
                        files,
                        done: 0,
                        imported: 0,
                        duplicates: 0,
                        failed: 0,
                        parked: 0,
                        current: None,
                        last_error: None,
                        wrong: Vec::new(),
                    },
                );
            }
            ImportEvent::FileProgress { job, path, stage } => {
                if let Some(p) = svc.jobs.get_mut(&job.0) {
                    p.current = Some((file_name(&path), stage));
                }
            }
            ImportEvent::Imported { job, .. } => {
                if let Some(p) = svc.jobs.get_mut(&job.0) {
                    p.done += 1;
                    p.imported += 1;
                }
                svc.dirty = true;
            }
            ImportEvent::Duplicate { job, .. } => {
                if let Some(p) = svc.jobs.get_mut(&job.0) {
                    p.done += 1;
                    p.duplicates += 1;
                }
            }
            ImportEvent::Failed { job, path, error } => {
                log::warn!("import of {} failed: {error}", path.display());
                if let Some(p) = svc.jobs.get_mut(&job.0) {
                    p.done += 1;
                    p.failed += 1;
                    p.last_error = Some(format!("{}: {error}", file_name(&path)));
                }
            }
            ImportEvent::WrongAudio { job, path, title, sounds_like, .. } => {
                log::warn!("import: {} is not «{title}» (it sounds like {sounds_like:?})", path.display());
                if let Some(p) = svc.jobs.get_mut(&job.0) {
                    p.wrong.push(title);
                }
            }
            ImportEvent::NeedsConfirmation { item } => {
                if let Some(p) = svc.jobs.get_mut(&item.job.0) {
                    p.done += 1;
                    p.parked += 1;
                }
                parked_for = item.wishlist;
            }
            ImportEvent::Finished {
                job,
                imported,
                duplicates,
                failed,
                pending,
                left_out,
                cancelled,
            } => {
                let (title, wrong, last_error) = svc
                    .jobs
                    .remove(&job.0)
                    .map_or_else(
                        || (StoredLine::ImportTitle.encode(), Vec::new(), None),
                        |p| (p.title, p.wrong, p.last_error),
                    );
                let summary = if cancelled {
                    StoredLine::Cancelled
                } else if upgrade_job {
                    StoredLine::UpgradeSummary { imported, duplicates, left_out, failed, pending, dup }
                } else {
                    StoredLine::ImportSummary { imported, duplicates, left_out, failed, pending }
                };
                let error = if !wrong.is_empty() {
                    Some(StoredLine::FailedWords { failed, wrong: wrong.clone() }.encode())
                } else if failed > 0 {
                    last_error
                        .as_deref()
                        .map(|e| concise_error_line(e, 240))
                        .or_else(|| Some(StoredLine::FailedWords { failed, wrong: Vec::new() }.encode()))
                } else {
                    None
                };
                let summary = summary.encode();
                if let Err(e) = self.lib.log_job("import", &title, &summary, error.as_deref()) {
                    log::warn!("job log: {e}");
                }
                svc.history.push_front(v::Job {
                    id: IMPORT_ID | job.0,
                    title,
                    subtitle: summary.clone(),
                    progress: Some(1.0),
                    rate: None,
                    eta: None,
                    paused: false,
                    queued: false,
                    controllable: false,
                    pausable: false,
                    error,
                    at: nikgob_library::now_ms(),
                });
                svc.history.truncate(100);
                let job_kind = svc.job_kinds.remove(&job.0).unwrap_or(ImportJobKind::Background);
                finished = Some((summary, cancelled, imported, failed, last_error, svc.wish_jobs.remove(&job.0), job_kind));
            }
            ImportEvent::TorrentFound(path) => {
                if self.stream_only_downloads {
                    log::info!("import: ignoring torrent in stream-only download mode: {}", path.display());
                    return;
                }
                // Only auto-start torrents dropped into Inbox; stray `.torrent`
                // files found during manual folder imports must never be added.
                let from_inbox = path.starts_with(&svc.config().inbox_dir);
                if from_inbox {
                    self.command(Command::AddTorrentFile(path));
                } else {
                    log::info!("import: ignoring torrent outside inbox: {}", path.display());
                }
                return;
            }
            ImportEvent::MasterRegistered(m) => {
                self.storage_changed();
                log::info!("master registered: {} ({} bytes)", m.file_hash, m.size_bytes);
            }
        }
        if let Some(w) = parked_for {
            self.wish_parked(w);
        }
        if let Some((summary, cancelled, imported, failed, last_error, wishlist, job_kind)) = finished {
            match wishlist {
                // Cancelled: the item does not go on by itself (it can be
                // brought back from the toast).
                Some(w) if cancelled => self.wish_dismiss(&[w]),
                Some(w) => self.wish_settle(w),
                None => {}
            }
            self.reload_after_import();
            self.offer_editions();
            let loc = self.locale();
            let import = nikgob_core::i18n::errors_in(loc).import;
            let summary = nikgob_core::i18n::status::job_line_words_in(loc, &summary);
            if failed > 0 {
                let msg = format_import_error_toast(import, &summary, imported, failed, last_error.as_deref());
                let history_label = nikgob_core::i18n::downloads_in(loc).tab_history;
                self.toast_open(
                    nikgob_view::ToastKind::Error,
                    msg,
                    history_label,
                    nikgob_view::Link::Route(nikgob_view::Route::Downloads(nikgob_view::DownloadsTab::History)),
                );
            } else {
                let show_toast = match job_kind {
                    ImportJobKind::Manual => wishlist.is_none() || self.state.read().prefs.download_toasts,
                    ImportJobKind::YtFallback => self.stream_only_downloads && self.state.read().prefs.download_toasts,
                    ImportJobKind::Background => self.state.read().prefs.download_toasts,
                };
                if show_toast {
                    self.toast_info(format!("{import}: {summary}"), None);
                }
            }
            if let Some(svc) = &mut self.import {
                svc.apply_reconfigure();
            }
            self.maybe_run_deferred_masters_move();
            self.start_later_imports();
        } else if self
            .import
            .as_ref()
            .is_some_and(|s| s.dirty && s.last_reload.elapsed() > Duration::from_secs(3))
        {
            self.reload_after_import();
        }
        self.publish_downloads();
    }

    /// New tracks: drop cached covers, reload what is on screen.
    pub(crate) fn reload_after_import(&mut self) {
        self.storage_changed();
        if let Some(svc) = &mut self.import {
            svc.dirty = false;
            svc.last_reload = Instant::now();
        }
        self.res.invalidate();
        // An import may have replaced a cover the UI holds, and the palette
        // of the playing track's album with it.
        self.publish(|s| s.cover_files += 1);
        self.publish_now_playing();
        self.load_library();
        self.load_home();
        self.start_enrich();
        let (release, artist, playlist) = {
            let s = self.state.read();
            (
                s.release.as_ref().map(|r| r.card.id),
                s.artist.as_ref().map(|a| a.card.id),
                s.playlist.as_ref().map(|p| p.card.id),
            )
        };
        if let Some(id) = release {
            self.load_release(id);
        }
        if let Some(id) = artist {
            self.load_artist(id);
        }
        if let Some(id) = playlist {
            self.load_playlist(id);
        }
        // «Скачано» once opened: the new files on top.
        if !self.state.read().library.downloaded.is_empty() {
            self.load_downloaded(0, self.downloaded_shown().max(DOWNLOADED_PAGE));
        }
    }

    // ------------------------------------------------------------- trash

    /// Deletes tracks: into the Trash (30 days), or for good when the Trash
    /// is off in the settings. File moves run off the main worker thread so
    /// trashing whole albums never stalls UI commands.
    pub(crate) fn delete_tracks(&mut self, tracks: Vec<TrackId>, what: &str) {
        if tracks.is_empty() {
            return;
        }
        if !self.state.read().prefs.use_trash {
            self.purge_tracks(tracks);
            return;
        }
        let Some(svc) = &self.import else {
            self.toast_err(nikgob_core::i18n::errors_in(self.locale()).deleting_unavailable, None);
            return;
        };
        let cfg = svc.config().clone();
        self.release_playback_for_tracks(&tracks);
        let albums = self.wish_drop_deleted(&tracks);
        let trash_all = |lib: &nikgob_library::Library, cfg: &nikgob_import::ImportConfig, tracks: &[TrackId]| {
            let mut failed = 0usize;
            let mut skips = Vec::new();
            for &t in tracks {
                if let Err(e) = nikgob_import::delete_track_to_trash(lib, &cfg.trash_dir, &cfg.library_dir, t) {
                    log::error!("trash {t}: {e}");
                    skips.push(format!("{t} not moved to the Trash: {e}"));
                    failed += 1;
                }
            }
            (failed, skips)
        };
        if self.api.in_run {
            let (failed, skips) = trash_all(&self.lib, &cfg, &tracks);
            self.tracks_deleted(&albums, tracks, what, failed, skips);
            return;
        }
        let Some(svc) = &self.import else { return };
        let (lib, later) = (self.lib.clone(), self.later_tx.clone());
        let what = what.to_owned();
        svc.spawn_blocking(move || {
            let (failed, skips) = trash_all(&lib, &cfg, &tracks);
            let _ = later.send(crate::Later::new("the trash", move |w| {
                w.tracks_deleted(&albums, tracks, &what, failed, skips);
            }));
        });
    }

    /// [`Self::delete_tracks`] is done.
    fn tracks_deleted(
        &mut self,
        albums: &[nikgob_core::model::ReleaseId],
        tracks: Vec<TrackId>,
        what: &str,
        failed: usize,
        skips: Vec<String>,
    ) {
        for msg in skips {
            self.api_skip(msg);
        }
        self.wish_settle_albums(albums);
        let strings = nikgob_core::i18n::errors_in(self.locale());
        if failed == tracks.len() {
            self.toast_err(strings.could_not_delete, None);
        } else {
            let undo = self.undo_action(Command::RestoreTracks(tracks));
            self.toast_ok(nikgob_core::i18n::ErrorStrings::fmt_in_trash_in(self.locale(), what), Some(undo));
        }
        self.after_delete();
    }

    /// Takes deleted tracks back out of the Trash off the main worker thread.
    pub(crate) fn restore_tracks(&mut self, tracks: Vec<TrackId>) {
        if tracks.is_empty() {
            return;
        }
        let Some(svc) = &self.import else {
            self.toast_err(nikgob_core::i18n::errors_in(self.locale()).deleting_unavailable, None);
            return;
        };
        let cfg = svc.config().clone();
        let restore_all = |lib: &nikgob_library::Library, cfg: &nikgob_import::ImportConfig, tracks: &[TrackId]| -> bool {
            let mut ok = true;
            for &t in tracks {
                match nikgob_import::restore_track_in(lib, &cfg.trash_dir, &cfg.library_dir, t) {
                    Ok(r) => ok &= r.files_failed == 0,
                    Err(e) => {
                        log::error!("restore {t}: {e}");
                        ok = false;
                    }
                }
            }
            ok
        };
        if self.api.in_run {
            let ok = restore_all(&self.lib, &cfg, &tracks);
            self.tracks_restored(ok);
            return;
        }
        let (lib, later) = (self.lib.clone(), self.later_tx.clone());
        svc.spawn_blocking(move || {
            let ok = restore_all(&lib, &cfg, &tracks);
            let _ = later.send(crate::Later::new("the restore", move |w| w.tracks_restored(ok)));
        });
    }

    /// [`Self::restore_tracks`] is done.
    fn tracks_restored(&mut self, ok: bool) {
        let strings = nikgob_core::i18n::errors_in(self.locale());
        if ok {
            self.toast_ok(strings.restored, None);
        } else {
            self.toast_err(strings.restore_partly, None);
        }
        self.after_delete();
    }

    /// Releases open playback handles (currently playing track and any
    /// gapless-preloaded next track) that belong to `tracks` before deleting or
    /// purging their files on disk.
    fn release_playback_for_tracks(&mut self, tracks: &[TrackId]) {
        if self.queue.peek_auto_next().is_some_and(|n| tracks.contains(&n.track)) {
            self.reading_ahead = None;
            self.playback.set_next(None);
        }
        if !self.playing.is_some_and(|e| tracks.contains(&e.track)) {
            return;
        }
        let mut target = None;
        let start_id = self.playing.map(|e| e.id);
        let limit = self.queue.upcoming().len() + self.queue.history().len() + 1;
        for _ in 0..limit {
            let Some(next) = self.queue.skip_forward() else {
                break;
            };
            if Some(next.id) == start_id {
                break;
            }
            if !tracks.contains(&next.track) {
                target = Some(next);
                break;
            }
        }
        match target {
            Some(entry) => self.start(entry),
            None => self.stop(),
        }
    }

    /// Deletes tracks for good: files, master, rows. On a blocking thread
    /// (a master is checked by its hash before it goes, and waits for the
    /// masters' lock): the toast and the lists follow when it is done.
    pub(crate) fn purge_tracks(&mut self, tracks: Vec<TrackId>) {
        let Some(svc) = &self.import else {
            self.toast_err(nikgob_core::i18n::errors_in(self.locale()).deleting_unavailable, None);
            return;
        };
        let cfg = svc.config().clone();
        self.release_playback_for_tracks(&tracks);
        let albums = self.wish_drop_deleted(&tracks);
        let Some(svc) = &self.import else { return };
        let (lib, later) = (self.lib.clone(), self.later_tx.clone());
        svc.spawn_blocking(move || {
            let (mut done, mut failed) = (0usize, 0usize);
            for &t in &tracks {
                match nikgob_import::purge_track(&lib, &cfg, t) {
                    Ok(r) => {
                        done += 1;
                        failed += r.files_failed;
                    }
                    Err(e) => {
                        log::error!("purge {t}: {e}");
                        failed += 1;
                    }
                }
            }
            let _ = later.send(crate::Later::new("the purge", move |w| w.tracks_purged(&albums, done, failed)));
        });
    }

    /// [`Self::purge_tracks`] is done.
    fn tracks_purged(&mut self, albums: &[nikgob_core::model::ReleaseId], done: usize, failed: usize) {
        self.wish_settle_albums(albums);
        let loc = self.locale();
        if failed > 0 {
            self.toast_err(nikgob_core::i18n::errors_in(loc).purge_partly, None);
        } else {
            self.toast_ok(nikgob_core::i18n::ErrorStrings::fmt_purged_in(loc, done), None);
        }
        self.after_delete();
    }

    pub(crate) fn empty_trash(&mut self) {
        let ids: Vec<TrackId> = self
            .lib
            .deleted_tracks()
            .unwrap_or_default()
            .into_iter()
            .map(|d| d.track.id)
            .collect();
        if ids.is_empty() {
            return;
        }
        self.purge_tracks(ids);
    }

    /// The "Корзина" list.
    pub(crate) fn load_trash(&mut self) {
        const DAY_MS: i64 = 24 * 60 * 60 * 1000;
        let loc = self.state.read().prefs.resolved_locale();
        let now = nikgob_library::now_ms();
        let rows = self.lib.deleted_tracks().unwrap_or_default();
        let res = &mut self.res;
        let trash = rows
                .iter()
                .map(|d| {
                    let ago = ((now - d.deleted_at).max(0) / DAY_MS) as u32;
                    v::TrashItem {
                        track: res.track_in(&d.track, loc),
                        deleted: nikgob_core::i18n::status::fmt_days_ago_in(loc, ago),
                        days_left: nikgob_import::TRASH_DAYS.saturating_sub(ago),
                    }
                })
                .collect();
        self.publish(|s| s.library.trash = trash);
    }

    /// How many tracks «Скачано» shows now.
    pub(crate) fn downloaded_shown(&self) -> usize {
        self.state.read().library.downloaded.iter().map(|d| d.tracks.len()).sum()
    }

    /// The «Скачано» tab: `limit` files from the `offset`-th on, the latest
    /// first, by the local day they came, and how many there are in all.
    /// Read on a thread of its own; the answer of the newest ask is shown
    /// ([`Self::downloaded_read`]): offset 0 replaces the list, another
    /// adds to it.
    pub(crate) fn load_downloaded(&mut self, offset: usize, limit: usize) {
        self.library_load.downloaded_seq += 1;
        let seq = self.library_load.downloaded_seq;
        let loc = self.state.read().prefs.resolved_locale();
        let (lib, res, later) = (self.lib.clone(), self.res.fork(), self.later_tx.clone());
        let spawned = std::thread::Builder::new().name("nikgob-downloaded".into()).spawn(move || {
            let _ = later.send(read_downloaded(&lib, res, seq, offset, limit, loc));
        });
        if spawned.is_err() {
            // No thread: read here.
            let page = read_downloaded(&self.lib, self.res.fork(), seq, offset, limit, loc);
            (page.run)(self);
        }
    }

    /// A page of «Скачано» came.
    fn downloaded_read(&mut self, seq: u64, offset: usize, days: Vec<v::DownloadedDay>, total: usize) {
        if seq != self.library_load.downloaded_seq {
            return;
        }
        self.publish(|s| {
            let list = &mut s.library.downloaded;
            if offset == 0 {
                *list = days;
            } else {
                for day in days {
                    match list.last_mut() {
                        // The page goes on with the day the last one ended in.
                        Some(last) if last.label == day.label => last.tracks.extend(day.tracks),
                        _ => list.push(day),
                    }
                }
            }
            let shown: usize = list.iter().map(|d| d.tracks.len()).sum();
            s.library.downloaded_total = total.max(shown);
        });
    }

    fn after_delete(&mut self) {
        self.quality.kick();
        self.reload_after_import();
        self.load_trash();
    }


    // ------------------------------------------------------------- settings

    /// Import-related prefs changed: rebuild the importer when it is idle.
    pub(crate) fn import_prefs(&mut self, p: &v::Prefs) {
        let move_to = {
            let Some(svc) = &mut self.import else { return };
            let old = svc.reconfigure.as_ref().unwrap_or(svc.config());
            let mut cfg = old.clone();
            cfg.opus_bitrate_kbps = p.opus_bitrate;
            cfg.skip_masters = p.phone_opus_only || self.stream_only_downloads;
            cfg.stream_downloads_permanent = self.stream_only_downloads;
            cfg.check_fake_lossless = p.check_fake_lossless;
            cfg.convert_fake_lossless = p.convert_fake_lossless && p.fake_flac_auto;
            cfg.fallback_seed_argb = p.fallback_seed;
            if !p.library_dir.as_os_str().is_empty() {
                cfg.library_dir = p.library_dir.clone();
            }
            if !p.inbox_dir.as_os_str().is_empty() {
                cfg.inbox_dir = p.inbox_dir.clone();
            }
            let move_to = if !self.stream_only_downloads && !p.masters_dir.as_os_str().is_empty() {
                let normalized = nikgob_import::normalize_masters_dir(&p.masters_dir, &cfg.library_dir);
                (normalized != old.masters_dir()).then_some(p.masters_dir.clone())
            } else {
                None
            };
            let same = cfg.opus_bitrate_kbps == old.opus_bitrate_kbps
                && cfg.skip_masters == old.skip_masters
                && cfg.stream_downloads_permanent == old.stream_downloads_permanent
                && cfg.check_fake_lossless == old.check_fake_lossless
                && cfg.convert_fake_lossless == old.convert_fake_lossless
                && cfg.fallback_seed_argb == old.fallback_seed_argb
                && cfg.library_dir == old.library_dir
                && cfg.inbox_dir == old.inbox_dir;
            if !same {
                svc.reconfigure = Some(cfg);
                svc.apply_reconfigure();
            }
            move_to
        };
        if let Some(dir) = move_to {
            self.move_masters_dir(dir);
        }
    }

    pub(crate) fn update_import_network(&mut self) {
        let online = !self.effective_offline() && self.allow_bg_enrichment();
        let Some(svc) = &mut self.import else { return };
        if svc.import_online != online {
            svc.import_online = online;
            svc.reconfigure = Some(svc.reconfigure.take().unwrap_or_else(|| svc.config().clone()));
            svc.apply_reconfigure();
        }
    }

    /// Relocates lossless masters (`.flac` originals and `.json` sidecars) to a
    /// new directory or drive, verifying every file's BLAKE3 hash before
    /// deleting the old copy.
    pub(crate) fn move_masters_dir(&mut self, chosen: PathBuf) {
        // A cleanup or active import writes the folder it saw when it started:
        // the move waits until both are quiet, then takes everything cleanly.
        if self.torrents.cleaning || self.import.as_ref().is_some_and(|svc| !svc.quiet()) {
            log::info!(
                "the masters folder moves to {} once active imports and cleanup finish",
                chosen.display()
            );
            self.torrents.move_after = Some(chosen);
            return;
        }
        let Some(svc) = &mut self.import else {
            self.toast_err(nikgob_core::i18n::errors_in(self.locale()).masters_move_unavailable, None);
            return;
        };
        let cur_cfg = svc.reconfigure.as_ref().unwrap_or(svc.config()).clone();
        let new_dir = nikgob_import::normalize_masters_dir(&chosen, &cur_cfg.library_dir);
        let old_dir = cur_cfg.masters_dir();

        if old_dir == new_dir {
            self.publish(|s| s.prefs.masters_dir = new_dir);
            self.save_prefs();
            self.toast_info(nikgob_core::i18n::errors_in(self.locale()).masters_folder_in_use, None);
            return;
        }

        let default_masters = cur_cfg.musiclib_dir().join("masters");
        let overlapping = new_dir.starts_with(&old_dir) || old_dir.starts_with(&new_dir);
        let inside_work_dir = overlapping
            || (new_dir != default_masters
                && (new_dir.starts_with(&cur_cfg.inbox_dir)
                    || new_dir.starts_with(&cur_cfg.downloads_dir)
                    || new_dir.starts_with(&cur_cfg.trash_dir)
                    || (new_dir.starts_with(&cur_cfg.library_dir)
                        && !new_dir.starts_with(cur_cfg.musiclib_dir()))));
        if inside_work_dir {
            self.toast_err(nikgob_core::i18n::errors_in(self.locale()).masters_inside_work_dir, None);
            return;
        }
        if svc.jobs.keys().any(|k| k & MOVE_JOB != 0) {
            return;
        }

        // Keep `old_dir` active in config and prefs until relocation succeeds so
        // a failed or interrupted move never leaves the runtime pointing at an
        // unpopulated target directory.
        svc.next_move_id += 1;
        let job_id = MOVE_JOB | svc.next_move_id;
        svc.jobs.insert(
            job_id,
            Progress {
                title: StoredLine::MovedMastersTitle.encode(),
                files: 0,
                done: 0,
                imported: 0,
                duplicates: 0,
                failed: 0,
                parked: 0,
                current: None,
                last_error: None,
                wrong: Vec::new(),
            },
        );

        let lib = self.lib.clone();
        let tx = svc.internal.clone();
        let (from, to) = (old_dir, new_dir);
        svc.spawn_blocking(move || {
            let tx_prog = tx.clone();
            let result = nikgob_import::relocate_masters(&lib, &from, &to, |done, total, path| {
                let _ = tx_prog.send(Internal::MastersMoveProgress {
                    job: job_id,
                    done,
                    total,
                    file: file_name(path),
                });
            });
            let _ = tx.send(Internal::MastersMoved {
                job: job_id,
                old_dir: from,
                new_dir: to,
                result,
            });
        });

        self.publish_downloads();
    }

    /// Shared [`Http`] client & rate-limiter pool for metadata/scrobble/share/Discord requests.
    pub(crate) fn metadata_http(&mut self, contact: &str) -> Option<Http> {
        if let Some(h) = self.import.as_ref().and_then(|s| s.http_for(contact)) {
            return Some(h);
        }
        if let Some((cached, h)) = &self.metadata_http
            && cached == contact
        {
            return Some(h.clone());
        }
        if contact.is_empty()
            && let Some(h) = self.import.as_ref().and_then(|s| s.http())
        {
            return Some(h);
        }
        let h = Http::new(&MetadataConfig::new(contact.to_owned())).ok()?;
        self.metadata_http = Some((contact.to_owned(), h.clone()));
        Some(h)
    }

    /// The MusicBrainz contact or AcoustID key changed.
    pub(crate) fn set_metadata_config(&mut self, cfg: &MetadataConfig) {
        let Some(svc) = &mut self.import else { return };
        let same_contact = svc.http.as_ref().is_some_and(|(c, _)| c == &cfg.contact);
        let http = if same_contact {
            svc.http.as_ref().map(|(_, h)| h.clone())
        } else {
            let created = Http::new(cfg)
                .map_err(|e| log::warn!("online metadata disabled: {e}"))
                .ok();
            svc.http = created.as_ref().map(|h| (cfg.contact.clone(), h.clone()));
            created
        };
        svc.metadata = http.and_then(|h| {
            Metadata::from_http(h, cfg)
                .map_err(|e| log::warn!("online metadata disabled: {e}"))
                .ok()
        });
        if let Some(meta) = &svc.metadata {
            crate::lyrics::restore_pauses(meta, &self.lib);
        }
        svc.reconfigure = Some(svc.reconfigure.take().unwrap_or_else(|| svc.config().clone()));
        svc.apply_reconfigure();
        if !same_contact {
            self.metadata_http = None;
            self.streaming.share_clients = None;
        }
        self.start_enrich();
    }

    // ------------------------------------------------------------- lyrics & tags

    /// Lyrics and file tags of the track that just started.
    pub(crate) fn track_details(&mut self, track: TrackId) {
        // The previous track is no longer under the decoder.
        let later: Vec<TrackId> = self
            .import
            .as_mut()
            .map(|s| std::mem::take(&mut s.embed_later).into_iter().collect())
            .unwrap_or_default();
        for t in later {
            self.embed_lyrics(t);
        }
        self.write_later_tags();
        let src = self
            .lib
            .active_source(track)
            .ok()
            .flatten()
            .filter(|s| s.kind.is_local());
        let path = src
            .as_ref()
            .map(|s| self.res.path(&s.locator))
            .filter(|p| p.exists());
        // Read when the track started (or ahead of it, off the loop); a
        // read still on its way brings them when it is done.
        let tags = match path.as_deref() {
            Some(p) => match self.res.facts().get(p) {
                Some(f) => f.tags.map(|t| (*t).clone()),
                None if self.details_after_read(p, track) => {
                    // Show any already saved/cached lyrics immediately while the
                    // file's embedded tags are read off the loop.
                    self.publish_cached_lyrics_preview(track, Some(p));
                    return;
                }
                None => self.res.facts().tags(p),
            },
            None => None,
        };

        // Info tab: what the file says beyond the basics.
        let loc = self.state.read().prefs.resolved_locale();
        if let Some(t) = &tags {
            let extra = extra_tags_in(t, loc);
            self.publish(|s| {
                if s.info.track == Some(track) {
                    s.info.tags.extend(extra);
                }
            });
        }

        self.load_lyrics(track, path, tags.as_ref());
    }

    /// «Источник и качество» of `track`, whichever plays, into
    /// [`v::ViewState::track_info`] (the file's own tags too); `None`
    /// forgets it.
    pub(crate) fn track_info(&mut self, track: Option<TrackId>) {
        let Some(track) = track else {
            self.publish(|s| s.track_info = None);
            return;
        };
        let loc = self.state.read().prefs.resolved_locale();
        let row = self.lib.get_track_row(track).ok().flatten();
        let src = self.lib.active_source(track).ok().flatten();
        // Read first: the info takes the file's channels from them.
        let path = src.as_ref().filter(|s| s.kind.is_local()).map(|s| self.res.path(&s.locator));
        let tags = path.as_deref().and_then(|p| self.res.facts().tags(p));
        let mut info = self.res.info_in(row.as_ref(), src.as_ref(), loc);
        // A track that is gone is answered too: with nothing to show.
        info.track = Some(track);
        if let Some(t) = tags {
            info.tags.extend(extra_tags_in(&t, loc));
        }
        self.publish(|s| s.track_info = Some(info));
    }

    /// [`Self::track_info`] again for the track it shows: its file may have
    /// been replaced, converted, retagged or checked since.
    pub(crate) fn refresh_track_info(&mut self) {
        let shown = self.state.read().track_info.as_ref().and_then(|i| i.track);
        if shown.is_some() {
            self.track_info(shown);
        }
    }
}

/// What a file's tags say beyond the basics the info has from the library.
pub(crate) fn extra_tags_in(t: &nikgob_import::tags::TagSet, loc: nikgob_core::i18n::Locale) -> Vec<(String, String)> {
    let strings = nikgob_core::i18n::status_in(loc);
    let mut extra = Vec::new();
    let mut add = |k: &str, v: Option<String>| {
        if let Some(v) = v.filter(|v| !v.trim().is_empty()) {
            extra.push((k.to_owned(), v));
        }
    };
    add(strings.album_artist, t.album_artist.clone());
    add(strings.year, t.year.map(|y| y.to_string()));
    add(strings.genre, t.genre.clone());
    add("ISRC", t.isrc.clone());
    add("MusicBrainz", t.recording_mbid.clone());
    add(
        strings.loudness,
        t.r128_track_gain
            .map(|q| format!("R128 {:+.1} dB", f32::from(q) / 256.0))
            .or_else(|| t.replaygain_track_gain_db.map(|g| format!("ReplayGain {g:+.1} dB"))),
    );
    extra
}

fn downloaded_date_label(date: jiff::civil::Date, today: jiff::civil::Date, loc: nikgob_core::i18n::Locale) -> String {
    use nikgob_core::i18n::status::DayLabel;
    let kind = if date == today {
        DayLabel::Today
    } else if today.yesterday().ok() == Some(date) {
        DayLabel::Yesterday
    } else if date.year() == today.year() {
        DayLabel::SameYear
    } else {
        DayLabel::Other
    };
    nikgob_core::i18n::status::fmt_date_label_in(loc, date.day() as u8, date.month() as u8, date.year(), kind)
}

/// `limit` downloaded tracks from the `offset`-th on, grouped by the local
/// day their file came («Сегодня», «Вчера», «28 октября»).
fn downloaded_page(
    lib: &nikgob_library::Library,
    res: &mut crate::convert::Resolver,
    offset: usize,
    limit: usize,
    loc: nikgob_core::i18n::Locale,
) -> Vec<v::DownloadedDay> {
    let tz = jiff::tz::TimeZone::system();
    let today = jiff::Zoned::now().date();
    let n = |x: usize| u32::try_from(x).unwrap_or(u32::MAX);
    let rows = lib.downloaded_tracks(n(offset), n(limit)).unwrap_or_default();
    let mut days: Vec<(jiff::civil::Date, v::DownloadedDay)> = Vec::new();
    for (row, at) in &rows {
        let Ok(ts) = jiff::Timestamp::from_millisecond(*at) else { continue };
        let date = ts.to_zoned(tz.clone()).date();
        if days.last().is_none_or(|(d, _)| *d != date) {
            days.push((date, v::DownloadedDay { label: downloaded_date_label(date, today, loc), tracks: Vec::new() }));
        }
        if let Some((_, day)) = days.last_mut() {
            day.tracks.push(res.track_in(row, loc));
        }
    }
    days.into_iter().map(|(_, d)| d).collect()
}

/// Reads a page of «Скачано» for load `seq`; the answer for the loop.
fn read_downloaded(
    lib: &nikgob_library::Library,
    mut res: crate::convert::Resolver,
    seq: u64,
    offset: usize,
    limit: usize,
    loc: nikgob_core::i18n::Locale,
) -> crate::Later {
    let days = downloaded_page(lib, &mut res, offset, limit, loc);
    let total = lib.downloaded_count().unwrap_or(0);
    crate::Later::new("a page of «Скачано»", move |w| w.downloaded_read(seq, offset, days, total))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(seq: i64, kind: &str, title: &str, subtitle: &str, error: Option<&str>) -> nikgob_library::JobLogEntry {
        nikgob_library::JobLogEntry {
            seq,
            kind: kind.into(),
            title: title.into(),
            subtitle: subtitle.into(),
            error: error.map(str::to_owned),
            at: seq,
        }
    }

    /// The history of 2026-11-04: the same refusal of one song again and
    /// again, from Tidal and from Qobuz, an album's «Скачано 1 из 10» every
    /// few hours. One line of each song stays, the newest; the imports'
    /// lines all stay.
    #[test]
    fn one_line_of_each_wish_is_kept() {
        let entries = vec![
            line(9, "wish:a", "frutiger pm — cloud city", "Tidal сейчас не отдаёт этот трек", None),
            line(8, "import", "Tidal: frutiger pm — cloud city", "", Some("Не дал скачать: ошибка 403 · попробую в 21:48")),
            line(7, "import", "MORGENSHTERN — ЛЕГЕНДАРНАЯ ПЫЛЬ", "", Some("Скачано 1 из 10 — остальное попробую в 21:47")),
            line(6, "import", "Qobuz: frutiger pm — cloud city", "", Some("Не дал скачать: просит подождать · попробую в 19:40")),
            line(5, "import", "Импорт «a.flac»", "добавлено 1", None),
            line(4, "import", "MORGENSHTERN — ЛЕГЕНДАРНАЯ ПЫЛЬ", "", Some("Скачано 1 из 10 — остальное попробую в 17:40")),
            line(3, "import", "Tidal: Eve — Underdog", "не дал скачать: ошибка 403 · беру из Qobuz", None),
            line(2, "import", "Qobuz: Eve", "добавлено 1", None),
            line(1, "import", "Импорт «a.flac»", "добавлено 1", None),
        ];
        let kept: Vec<i64> = kept_history(entries).iter().map(|e| e.seq).collect();
        assert_eq!(kept, [9, 7, 5, 3, 2, 1]);
        assert_eq!(wish_key("Tidal: Artist — Track"), "Artist — Track");
        // The source names of both locales: old lines were Russian, newer
        // ones may say «Торренты» or "Torrents", and the item's key is the
        // same either way.
        assert_eq!(wish_key("Торренты: Artist — Track"), "Artist — Track");
        assert_eq!(wish_key("Torrents: Artist — Track"), "Artist — Track");
        assert_eq!(wish_key("Internet Archive: Artist — Track"), "Artist — Track");
    }

    #[test]
    fn import_and_downloaded_labels_localize_exhaustively() {
        use nikgob_core::i18n::Locale;
        assert_eq!(stage_label_in(Stage::Probing, Locale::Ru), "читаю файл");
        assert_eq!(stage_label_in(Stage::Probing, Locale::En), "reading file");
        assert_eq!(nikgob_core::i18n::status::fmt_import_title_in(Locale::Ru, "Album", 3, 12), "Album · 3 из 12");
        assert_eq!(nikgob_core::i18n::status::fmt_import_title_in(Locale::En, "Album", 3, 12), "Album · 3 of 12");

        let today = jiff::civil::date(2026, 10, 28);
        let yesterday = jiff::civil::date(2026, 10, 27);
        let same_year = jiff::civil::date(2026, 5, 3);
        let old_year = jiff::civil::date(2024, 12, 1);
        assert_eq!(downloaded_date_label(today, today, Locale::Ru), "Сегодня");
        assert_eq!(downloaded_date_label(today, today, Locale::En), "Today");
        assert_eq!(downloaded_date_label(yesterday, today, Locale::Ru), "Вчера");
        assert_eq!(downloaded_date_label(yesterday, today, Locale::En), "Yesterday");
        assert_eq!(downloaded_date_label(same_year, today, Locale::Ru), "3 мая");
        assert_eq!(downloaded_date_label(same_year, today, Locale::En), "May 3");
        assert_eq!(downloaded_date_label(old_year, today, Locale::Ru), "1 декабря 2024");
        assert_eq!(downloaded_date_label(old_year, today, Locale::En), "December 1, 2024");

        let tags = nikgob_import::tags::TagSet {
            genre: Some("Rock".into()),
            year: Some(1988),
            ..Default::default()
        };
        assert_eq!(extra_tags_in(&tags, Locale::Ru), vec![("Год".into(), "1988".into()), ("Жанр".into(), "Rock".into())]);
        assert_eq!(extra_tags_in(&tags, Locale::En), vec![("Year".into(), "1988".into()), ("Genre".into(), "Rock".into())]);

        // The summary and the error line are the table's, both locales.
        assert_eq!(
            nikgob_core::i18n::status::fmt_import_summary_in(Locale::Ru, 2, 1, 0, 1, 0),
            "добавлено 2 · дублей 1 · ошибок 1"
        );
        assert_eq!(
            nikgob_core::i18n::status::fmt_failed_words_in(Locale::En, 1, &[]).as_deref(),
            Some("Failed: 1")
        );
        let kept = logged_job(&line(1, "import", "x", "добавлено 1 · ждут подтверждения 2", None), 0);
        assert_eq!(shown_job_in(Locale::Ru, &kept).subtitle, "добавлено 1 · отправлено на подтверждение 2");
    }

    /// A job's title is a name of its own (a torrent's, a file's): one that
    /// spells a note code or the done sentinel is shown as it is, and only
    /// a line kept as data is worded.
    #[test]
    fn a_job_title_is_never_read_as_a_note() {
        use nikgob_core::i18n::Locale;
        use nikgob_core::i18n::status::{LEGACY_NOTE_FILES_WAIT, NOTE_DONE};
        let job = |name: &str| v::Job {
            id: 1,
            title: name.into(),
            subtitle: name.into(),
            progress: Some(1.0),
            rate: None,
            eta: None,
            paused: false,
            queued: false,
            controllable: false,
            pausable: false,
            error: Some(name.into()),
            at: 0,
        };
        for name in ["searching", NOTE_DONE, LEGACY_NOTE_FILES_WAIT, "files_wait"] {
            let shown = shown_job_in(Locale::En, &job(name));
            assert_eq!(shown.title, name);
            assert_eq!(shown.subtitle, name);
            assert_eq!(shown.error.as_deref(), Some(name));
        }
        let kept = StoredLine::Torrent { title: "Album".into() }.encode();
        let shown = shown_job_in(Locale::Ru, &job(&kept));
        assert_eq!(shown.title, "Раздача: Album");
        assert_eq!(shown.subtitle, "Раздача: Album");
        assert_eq!(shown.error.as_deref(), Some("Раздача: Album"));
        // A wishlist's note keeps its codes: they are notes there.
        assert_eq!(nikgob_core::i18n::status::line_words_in(Locale::En, "searching"), "Searching…");
    }

    #[test]
    fn import_error_toast_surfaces_concrete_reason() {
        assert_eq!(
            format_import_error_toast(
                "Import",
                "added 0 · errors 1",
                0,
                1,
                Some("song.mp3: unsupported codec\n   details"),
            ),
            "Import: song.mp3: unsupported codec details"
        );
        assert_eq!(
            format_import_error_toast(
                "Импорт",
                "добавлено 2 · ошибок 1",
                2,
                1,
                Some("bad.flac: corrupted header"),
            ),
            "Импорт: добавлено 2 · ошибок 1 — bad.flac: corrupted header"
        );
        assert_eq!(
            format_import_error_toast("Import", "added 0 · errors 1", 0, 1, None),
            "Import: added 0 · errors 1"
        );
    }
}
