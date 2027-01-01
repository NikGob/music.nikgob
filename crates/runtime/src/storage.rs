//! «Загрузки»' header: how much space the music takes and what is left of
//! the disks it is on ([`v::StorageView`]).
//!
//! Counted on a thread of its own, never on the loop: the library's files
//! from the sizes the import recorded (a file without one is looked at on
//! disk, metadata only), the lossless originals by a walk of their folder
//! (only it), the free space by one call per disk. Counted again a little
//! after the library changes (an import, a download, a delete: they come in
//! bursts) and now and then for the free space; one count at a time, the
//! newest wins.

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use nikgob_core::model::{Codec, Source, SourceId, SourceKind, SourceOrigin, TrackId};
use nikgob_library::Library;
use nikgob_view as v;

use crate::{Later, Worker};

/// After a change of the library, counted once it has been quiet this long.
const QUIET: Duration = Duration::from_secs(5);
/// Changes that never go quiet (files pulled one after another): counted
/// at least this often while they come.
const BUSY: Duration = Duration::from_secs(30);
/// The free space changes by itself (downloads, other programs): counted
/// again this often anyway.
const REFRESH: Duration = Duration::from_secs(10 * 60);

/// Wait this long after launch before running the one-shot background cold-start
/// disk hygiene sweep so startup I/O stays fast.
const HYGIENE_DELAY: Duration = Duration::from_secs(15);
/// Minimum age before orphaned `.part` / `tmp/cue` / temp upload files are
/// considered safe to count as temp garbage or delete (24 hours).
const TEMP_STALE_AGE: Duration = Duration::from_secs(24 * 60 * 60);
/// Hard cap for archived logs enforced during cold-start hygiene (30 MiB).
const LOG_DIR_CAP_BYTES: u64 = 30 * 1024 * 1024;
/// Maximum age for archived/extra log files (14 days).
const LOG_ARCHIVED_MAX_AGE: Duration = Duration::from_secs(14 * 24 * 60 * 60);

type DiskPaths = Vec<(PathBuf, String)>;

/// Directories scanned and cleaned by the Storage & Cache Center.
#[derive(Clone, Debug)]
struct CachePaths {
    library_dir: PathBuf,
    masters_dir: PathBuf,
    data_dir: PathBuf,
    cache_dir: PathBuf,
    models_dir: Option<PathBuf>,
    log_dir: Option<PathBuf>,
}

/// The worker's side of the count.
pub(crate) struct Storage {
    /// The library changed since the count (and when it last did).
    changed: Option<Instant>,
    /// The first change not counted yet.
    pending: Option<Instant>,
    /// Locations used to refresh disk space without walking files again.
    places: Option<DiskPaths>,
    /// A count is on its way.
    busy: bool,
    /// A manual refresh arrived while a count was already running: start a
    /// fresh recount as soon as the current one finishes.
    refresh_queued: bool,
    /// When the last count was started.
    last: Option<Instant>,
    /// Background FLAC cleanup/conversion is currently running.
    cleaning: bool,
    /// Background cache cleanup / DB optimization is currently running.
    pub(crate) cleaning_cache: bool,
    /// One-shot cold-start disk hygiene has been dispatched.
    hygiene_done: bool,
    /// When `Storage` was created (used to defer cold-start hygiene).
    started_at: Instant,
}

impl Default for Storage {
    fn default() -> Self {
        let now = Instant::now();
        // The first count right after the start.
        let at = now.checked_sub(QUIET).unwrap_or(now);
        Self {
            places: None,
            changed: Some(at),
            pending: Some(at),
            busy: false,
            refresh_queued: false,
            last: None,
            cleaning: false,
            cleaning_cache: false,
            hygiene_done: false,
            started_at: now,
        }
    }
}

impl Storage {
    /// Whether a count is due at `now`.
    fn due(&self, now: Instant) -> bool {
        if self.busy {
            return false;
        }
        let changed = self.changed.is_some_and(|at| now.saturating_duration_since(at) >= QUIET)
            || self.pending.is_some_and(|at| now.saturating_duration_since(at) >= BUSY);
        let stale = self.last.is_none_or(|at| now.saturating_duration_since(at) >= REFRESH);
        changed || stale
    }
}

impl Worker {
    fn storage_cache_paths(&self, library_dir: PathBuf) -> CachePaths {
        let masters_dir = {
            let m = self.state.read().prefs.masters_dir.clone();
            if m.as_os_str().is_empty() {
                library_dir.join(".musiclib").join("masters")
            } else {
                m
            }
        };
        let log_dir = self.log_dir.clone().or_else(|| {
            let candidate = self.data_dir.join("logs");
            candidate.is_dir().then_some(candidate)
        });
        CachePaths {
            library_dir,
            masters_dir,
            data_dir: self.data_dir.clone(),
            cache_dir: self.cache_dir.clone(),
            models_dir: self.models_dir.clone(),
            log_dir,
        }
    }

    /// The library changed: counted again once it is quiet.
    pub(crate) fn storage_changed(&mut self) {
        let now = Instant::now();
        self.storage.changed = Some(now);
        self.storage.pending.get_or_insert(now);
    }

    /// `Command::RefreshStorage`: triggers an immediate off-thread storage and
    /// cache recount while keeping the current numbers visible on screen.
    pub(crate) fn refresh_storage(&mut self) {
        if self.storage.cleaning_cache {
            return;
        }
        self.publish_stream_cache();
        self.karaoke_refresh_cache_stats();
        if self.storage.busy {
            self.storage.refresh_queued = true;
            self.publish(|s| s.downloads.storage.caches.refreshing = true);
            return;
        }
        self.storage.refresh_queued = false;
        let past = Instant::now().checked_sub(QUIET).unwrap_or_else(Instant::now);
        self.storage.places = None;
        self.storage.changed = Some(past);
        self.storage.pending = Some(past);
        self.publish(|s| s.downloads.storage.caches.refreshing = true);
        self.storage_poll();
    }

    /// Once a second: starts a count when one is due, and runs one-shot
    /// background cold-start disk hygiene once startup settles.
    pub(crate) fn storage_poll(&mut self) {
        if self.autostart_deferred {
            return;
        }
        let now = Instant::now();
        if !self.storage.hygiene_done
            && !self.storage.cleaning_cache
            && now.saturating_duration_since(self.storage.started_at) >= HYGIENE_DELAY
        {
            self.storage.hygiene_done = true;
            let root = self.res.root().to_owned();
            let lib_dir = {
                let d = self.state.read().prefs.library_dir.clone();
                if d.as_os_str().is_empty() { root } else { d }
            };
            let paths = self.storage_cache_paths(lib_dir);
            let lib = self.lib.clone();
            let later = self.later_tx.clone();
            let _ = std::thread::Builder::new()
                .name("nikgob-disk-hygiene".into())
                .spawn(move || {
                    crate::quiet::lower_priority();
                    let freed = run_cold_hygiene(&lib, &paths);
                    if freed > 0 {
                        let _ = later.send(Later::new("disk hygiene recount", move |w| {
                            w.storage_changed();
                        }));
                    }
                });
        }
        if !self.storage.due(now) {
            return;
        }
        let cached = self.storage.places.take()
            .filter(|_| self.storage.changed.is_none())
            .map(|places| (self.state.read().downloads.storage.clone(), places));
        let (library_dir, masters_dir) = {
            let s = self.state.read();
            (s.prefs.library_dir.clone(), s.prefs.masters_dir.clone())
        };
        let root = self.res.root().to_owned();
        let library_dir = if library_dir.as_os_str().is_empty() { root.clone() } else { library_dir };
        let masters_dir = if masters_dir.as_os_str().is_empty() {
            library_dir.join(".musiclib").join("masters")
        } else {
            masters_dir
        };
        let cache_paths = self.storage_cache_paths(library_dir.clone());
        let lib = self.lib.clone();
        let later = self.later_tx.clone();
        self.storage.busy = true;
        self.storage.changed = None;
        self.storage.pending = None;
        self.storage.last = Some(now);
        let spawned = std::thread::Builder::new().name("nikgob-storage".into()).spawn(move || {
            let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if let Some((mut view, places)) = cached {
                    view.disks = disk_space(&places);
                    view.caches = scan_caches(&lib, &cache_paths);
                    Some((view, places))
                } else {
                    count_with_caches(&lib, &root, &library_dir, &masters_dir, Some(&cache_paths))
                }
            }));
            let view = built.unwrap_or_else(|_| {
                log::error!("storage: count thread panicked");
                None
            });
            let _ = later.send(Later::new("the music's size", move |w| w.storage_counted(view)));
        });
        if let Err(e) = spawned {
            log::warn!("storage: the count did not start: {e}");
            self.storage.busy = false;
            self.publish(|s| s.downloads.storage.caches.refreshing = false);
        }
    }

    fn storage_counted(&mut self, view: Option<(v::StorageView, DiskPaths)>) {
        self.storage.busy = false;
        let queued = std::mem::take(&mut self.storage.refresh_queued);
        let run_queued = queued && !self.storage.cleaning_cache;
        if let Some((mut view, places)) = view {
            self.storage.places = Some(places);
            view.cleaning_lossless = self.storage.cleaning;
            view.caches.cleaning = self.storage.cleaning_cache;
            view.caches.refreshing = run_queued;
            if self.state.read().downloads.storage != view {
                self.publish(|s| s.downloads.storage = view);
            }
        } else if !run_queued {
            self.publish(|s| s.downloads.storage.caches.refreshing = false);
        }
        if run_queued {
            let past = Instant::now().checked_sub(QUIET).unwrap_or_else(Instant::now);
            self.storage.places = None;
            self.storage.changed = Some(past);
            self.storage.pending = Some(past);
            self.storage_poll();
        }
    }

    /// `Command::CleanStorage(what)`: safely clears a disposable cache category
    /// or all disposable caches off-thread, then triggers a storage recount and
    /// emits one localized toast. Never touches music, playlists, likes, history,
    /// saved karaoke tracks, or downloaded AI models.
    pub(crate) fn clean_storage(&mut self, what: v::StorageCleanup) {
        if self.storage.cleaning_cache {
            return;
        }
        #[cfg(not(feature = "align"))]
        if what == v::StorageCleanup::KaraokeUnsaved {
            self.karaoke_clear_unsaved_cache(true);
            let past = Instant::now().checked_sub(QUIET).unwrap_or_else(Instant::now);
            self.storage.places = None;
            self.storage.changed = Some(past);
            self.storage.pending = Some(past);
            self.storage_poll();
            return;
        }

        #[cfg(not(feature = "align"))]
        let (immediate_freed, immediate_partial) = if what == v::StorageCleanup::AllCaches {
            self.karaoke_clear_unsaved_cache(false)
        } else {
            (0, false)
        };
        #[cfg(feature = "align")]
        let (immediate_freed, immediate_partial) = (0u64, false);

        #[cfg(feature = "align")]
        let karaoke_cache = matches!(
            what,
            v::StorageCleanup::KaraokeUnsaved | v::StorageCleanup::AllCaches
        )
        .then(|| self.karaoke_cache_for_cleanup());

        let streams = if what == v::StorageCleanup::AllCaches {
            self.streams.clone()
        } else {
            Vec::new()
        };

        let root = self.res.root().to_owned();
        let library_dir = {
            let d = self.state.read().prefs.library_dir.clone();
            if d.as_os_str().is_empty() { root } else { d }
        };
        let paths = self.storage_cache_paths(library_dir);
        let lib = self.lib.clone();
        let later = self.later_tx.clone();
        self.storage.cleaning_cache = true;
        self.publish(|s| s.downloads.storage.caches.cleaning = true);

        let spawned = std::thread::Builder::new()
            .name("nikgob-clean-storage".into())
            .spawn(move || {
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let mut rep = run_clean_storage(&lib, &paths, what);
                    if what == v::StorageCleanup::AllCaches && !streams.is_empty() {
                        let before: u64 = streams.iter().map(|s| s.cache_size()).sum();
                        for s in &streams {
                            s.clear_cache();
                        }
                        let after: u64 = streams.iter().map(|s| s.cache_size()).sum();
                        let delta = before.saturating_sub(after);
                        rep.freed_bytes = rep.freed_bytes.saturating_add(delta);
                        rep.did_work |= delta > 0;
                        rep.partial |= before > 0 && after > 0;
                        rep.stream_after = Some(after);
                    }
                    #[cfg(feature = "align")]
                    if let Some(cache) = karaoke_cache {
                        match cache.clear_unsaved(None) {
                            Ok(r) => {
                                rep.freed_bytes = rep.freed_bytes.saturating_add(r.freed_bytes);
                                rep.did_work |= r.freed_bytes > 0
                                    || r.evicted_entries > 0
                                    || r.removed_corrupt > 0
                                    || r.removed_tmp > 0;
                                rep.partial |= r.failed_removals > 0 || r.skipped_protected > 0;
                                rep.reconcile_karaoke = true;
                            }
                            Err(e) => {
                                log::warn!("stems: unsaved cache clear failed: {e}");
                                rep.partial = true;
                                if what == v::StorageCleanup::KaraokeUnsaved {
                                    rep.failed = true;
                                }
                            }
                        }
                    }
                    rep
                }))
                .unwrap_or_else(|_| {
                    log::error!("storage: clean thread panicked");
                    CleanStorageReport {
                        failed: true,
                        ..CleanStorageReport::default()
                    }
                });
                let mut report = outcome;
                report.freed_bytes = report.freed_bytes.saturating_add(immediate_freed);
                report.partial |= immediate_partial;
                report.did_work |= immediate_freed > 0;
                let _ = later.send(Later::new("clean storage done", move |w| {
                    w.clean_storage_done(what, report);
                }));
            });
        if let Err(e) = spawned {
            log::warn!("storage: clean_storage thread failed: {e}");
            self.storage.cleaning_cache = false;
            self.publish(|s| s.downloads.storage.caches.cleaning = false);
            let loc = self.locale();
            let msg = if what == v::StorageCleanup::DatabaseAndLogs {
                nikgob_core::i18n::storage_in(loc).toast_db_failed
            } else {
                nikgob_core::i18n::storage_in(loc).toast_failed
            };
            self.toast_err(msg, None);
        }
    }

    fn clean_storage_done(&mut self, what: v::StorageCleanup, report: CleanStorageReport) {
        self.storage.cleaning_cache = false;
        self.publish(|s| {
            s.downloads.storage.caches.cleaning = false;
            if let Some(after) = report.stream_after {
                s.stream_cache_bytes = after;
            }
        });
        if report.stream_after.is_some() {
            // Reconcile against any stream-cache scan that was already in flight.
            self.publish_stream_cache();
        }
        if matches!(what, v::StorageCleanup::Covers | v::StorageCleanup::AllCaches)
            && (report.freed_bytes > 0 || report.did_work)
        {
            self.res.invalidate();
        }
        #[cfg(feature = "align")]
        if report.reconcile_karaoke {
            self.karaoke_reconcile_after_cleanup();
        }
        // Recount storage immediately so numbers & segmented bar reflect disk truth.
        if self.storage.busy {
            self.storage.refresh_queued = true;
            self.publish(|s| s.downloads.storage.caches.refreshing = true);
        } else {
            let past = Instant::now().checked_sub(QUIET).unwrap_or_else(Instant::now);
            self.storage.places = None;
            self.storage.changed = Some(past);
            self.storage.pending = Some(past);
            self.storage_poll();
        }

        let loc = self.locale();
        let st = nikgob_core::i18n::storage_in(loc);
        if (report.failed || report.partial) && report.freed_bytes == 0 && !report.did_work {
            let msg = if what == v::StorageCleanup::DatabaseAndLogs {
                st.toast_db_failed
            } else {
                st.toast_failed
            };
            self.toast_err(msg, None);
            return;
        }
        if report.freed_bytes > 0 {
            let sz = v::size_in(loc, report.freed_bytes);
            let msg = nikgob_core::i18n::fmt_freed_toast_in(loc, Some(&sz), report.partial);
            self.toast_ok(msg, None);
        } else if what == v::StorageCleanup::DatabaseAndLogs {
            if report.partial {
                let msg = format!("{}. {}", st.toast_db_optimized, st.toast_partial_suffix);
                self.toast_ok(msg, None);
            } else {
                self.toast_ok(st.toast_db_optimized, None);
            }
        } else if report.did_work {
            let msg = nikgob_core::i18n::fmt_freed_toast_in(loc, None, report.partial);
            self.toast_ok(msg, None);
        } else {
            self.toast_info(st.toast_nothing, None);
        }
    }

    /// Removes local lossless masters and/or transcodes local lossless track
    /// files to Opus on a background thread. Strictly local to this device;
    /// never touches files on remote Mesh peers.
    pub(crate) fn purge_lossless(&mut self, masters: bool, convert_tracks: bool) {
        if self.storage.cleaning || (!masters && !convert_tracks) {
            return;
        }
        let (library_dir, masters_dir, opus_bitrate, loc) = {
            let s = self.state.read();
            let lib_dir = if s.prefs.library_dir.as_os_str().is_empty() {
                self.res.root().to_owned()
            } else {
                s.prefs.library_dir.clone()
            };
            let m_dir = if s.prefs.masters_dir.as_os_str().is_empty() {
                lib_dir.join(".musiclib").join("masters")
            } else {
                s.prefs.masters_dir.clone()
            };
            (lib_dir, m_dir, s.prefs.opus_bitrate.clamp(64, 320), s.prefs.resolved_locale())
        };
        let root = self.res.root().to_owned();
        let lib = self.lib.clone();
        let later = self.later_tx.clone();
        self.storage.cleaning = true;
        self.publish(|s| s.downloads.storage.cleaning_lossless = true);
        let working_msg = match loc {
            nikgob_core::i18n::Locale::Ru => "Удаление FLAC и перевод в Opus…",
            nikgob_core::i18n::Locale::En => "Removing FLAC and converting to Opus…",
        };
        self.toast_work(working_msg, None);
        let spawned = std::thread::Builder::new().name("nikgob-purge-lossless".into()).spawn(move || {
            let report = run_purge_lossless(&lib, &root, &library_dir, &masters_dir, masters, convert_tracks, opus_bitrate);
            let _ = later.send(Later::new("purge lossless done", move |w| w.purge_lossless_done(report)));
        });
        if let Err(e) = spawned {
            log::warn!("storage: purge_lossless thread failed: {e}");
            self.storage.cleaning = false;
            self.publish(|s| s.downloads.storage.cleaning_lossless = false);
        }
    }

    fn purge_lossless_done(&mut self, report: PurgeReport) {
        self.storage.cleaning = false;
        let loc = self.state.read().prefs.resolved_locale();
        self.publish(|s| s.downloads.storage.cleaning_lossless = false);
        // Trigger immediate recount + refresh library UI.
        let past = Instant::now().checked_sub(QUIET).unwrap_or_else(Instant::now);
        self.storage.changed = Some(past);
        self.storage.pending = Some(past);
        self.storage_poll();
        self.res.invalidate();
        self.load_library();
        self.load_home();
        let freed = v::size_in(loc, report.freed_bytes);
        let msg = match loc {
            nikgob_core::i18n::Locale::Ru => {
                let mut parts = Vec::new();
                if report.converted > 0 {
                    parts.push(format!("переведено в Opus: {}", report.converted));
                }
                if report.deleted_files > 0 {
                    parts.push(format!("удалено FLAC: {}", report.deleted_files));
                }
                if report.skipped_no_opus > 0 {
                    parts.push(format!("оставлено без Opus: {}", report.skipped_no_opus));
                }
                if report.failed > 0 {
                    parts.push(format!("ошибок: {}", report.failed));
                }
                if report.deleted_files > 0 || report.converted > 0 {
                    format!("Освобождено {freed} · {}", parts.join(" · "))
                } else if !parts.is_empty() {
                    format!("FLAC не удалялись · {}", parts.join(" · "))
                } else {
                    "FLAC-файлов для удаления не нашлось".to_owned()
                }
            }
            nikgob_core::i18n::Locale::En => {
                let mut parts = Vec::new();
                if report.converted > 0 {
                    parts.push(format!("converted to Opus: {}", report.converted));
                }
                if report.deleted_files > 0 {
                    parts.push(format!("removed FLAC: {}", report.deleted_files));
                }
                if report.skipped_no_opus > 0 {
                    parts.push(format!("kept without Opus: {}", report.skipped_no_opus));
                }
                if report.failed > 0 {
                    parts.push(format!("failed: {}", report.failed));
                }
                if report.deleted_files > 0 || report.converted > 0 {
                    format!("Freed {freed} · {}", parts.join(" · "))
                } else if !parts.is_empty() {
                    format!("No FLAC files removed · {}", parts.join(" · "))
                } else {
                    "No FLAC files found to remove".to_owned()
                }
            }
        };
        if report.deleted_files == 0 && report.converted == 0 && report.failed > 0 {
            self.toast_err(msg, None);
        } else if report.deleted_files == 0 && report.converted == 0 && report.skipped_no_opus > 0 {
            self.toast_info(msg, None);
        } else {
            self.toast_ok(msg, None);
        }
    }
}

#[derive(Default, Debug, PartialEq, Eq)]
struct PurgeReport {
    freed_bytes: u64,
    deleted_files: u32,
    converted: u32,
    skipped_no_opus: u32,
    failed: u32,
}

/// File modification timestamp in Unix milliseconds, matching `mesh::replica::plan`.
fn mtime_ms(m: &std::fs::Metadata) -> Option<i64> {
    m.modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_millis() as i64)
}

fn stamp_file(lib: &Library, path: &Path, size: u64, hash: &str) {
    let real = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let Ok(meta) = std::fs::metadata(&real) else { return };
    let Some(t) = mtime_ms(&meta) else { return };
    let _ = lib.put_file_stamp(&real.to_string_lossy(), size, t, hash);
}

/// Returns `true` iff `track_id` has a verified, readable, non-empty,
/// non-lossless, non-temporary (`origin != SourceOrigin::Stream`) local file
/// inside `library_dir` (excluding `exclude_source` when provided).
pub(crate) fn has_verified_local_replacement(
    lib: &Library,
    root: &Path,
    library_dir: &Path,
    track_id: TrackId,
    exclude_source: Option<SourceId>,
) -> bool {
    let Ok(sources) = lib.sources_of_track(track_id) else {
        return false;
    };
    for s in sources {
        if Some(s.id) == exclude_source {
            continue;
        }
        if s.kind != SourceKind::LocalFile || !s.available || s.trashed_at.is_some() {
            continue;
        }
        if s.codec.is_lossless() || s.origin == SourceOrigin::Stream {
            continue;
        }
        let path = resolve(root, &s.locator);
        if !nikgob_import::fsutil::plain_file_inside(&path, library_dir) {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() || meta.len() == 0 {
            continue;
        }
        if let Some(want) = s.file_hash.as_deref().filter(|h| !h.is_empty()) {
            let real = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            let key = real.to_string_lossy();
            let mtime = mtime_ms(&meta);
            let stamp_ok = mtime.is_some_and(|t| {
                lib.file_stamp(&key).ok().flatten().is_some_and(|(len, at, hash)| {
                    len == meta.len() && at == t && hash.eq_ignore_ascii_case(want)
                })
            });
            if !stamp_ok {
                let Ok(actual) = nikgob_import::fsutil::hash_file(&path) else {
                    continue;
                };
                if !actual.eq_ignore_ascii_case(want) {
                    continue;
                }
                if let Some(t) = mtime {
                    let _ = lib.put_file_stamp(&key, meta.len(), t, &actual);
                }
            }
        }
        return true;
    }
    false
}

/// Plain master audio files currently present inside `masters_dir` for `mf`.
fn master_audio_files(masters_dir: &Path, mf: &nikgob_library::replica::MasterFile) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = mf.paths.iter().map(PathBuf::from).collect();
    if mf.flat {
        files.extend(nikgob_import::master_files::flat_master(masters_dir, &mf.item.hash));
    }
    files.retain(|p| nikgob_import::fsutil::plain_file_inside(p, masters_dir));
    files.dedup();
    files
}

/// Whether a master hash represents a CUE disc image (which cannot be
/// auto-converted into a single-track Opus without splitting the CUE sheet).
fn is_image_master(masters_dir: &Path, hash: &str, files: &[PathBuf]) -> bool {
    if masters_dir.join(format!("{hash}.cue")).is_file() {
        return true;
    }
    if files.iter().any(|p| nikgob_import::fsutil::is_sheet_image_file(p)) {
        return true;
    }
    let json_path = masters_dir.join(format!("{hash}.json"));
    if let Ok(raw) = std::fs::read_to_string(&json_path)
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw)
        && val.get("cue").and_then(|v| v.as_str()).is_some_and(|s| !s.is_empty())
    {
        return true;
    }
    false
}

struct TranscodeResult {
    new_len: u64,
}

/// Encodes `src_path` to a verified Ogg Opus file inside `library_dir`,
/// copies tags + `track_id`, verifies readability and hash, places it with
/// `move_unique_verified`, preserves lossless `quality_score` rank, commits
/// the DB source atomically, and writes `file_stamp`. Never deletes `src_path`;
/// the caller removes `src_path` only after this returns `Ok`.
#[allow(clippy::too_many_arguments)]
fn transcode_flac_to_opus_verified(
    lib: &Library,
    library_dir: &Path,
    track_id: TrackId,
    src_path: &Path,
    replace_source: Option<SourceId>,
    orig_score: i32,
    orig_codec: &Codec,
    opus_bitrate: u32,
) -> Result<TranscodeResult, String> {
    use nikgob_import::encode::{EncodeOptions, Encoder as _, RopusEncoder};

    let src_len = std::fs::metadata(src_path)
        .map_err(|e| format!("stat {}: {e}", src_path.display()))?
        .len();
    let target = nikgob_import::master_files::layout_of_track(lib, track_id)
        .map(|l| l.target_path(library_dir, "opus"))
        .unwrap_or_else(|| {
            let stem = src_path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| track_id.to_string());
            library_dir.join(format!("{stem}.opus"))
        });
    let target_dir = target.parent().unwrap_or(library_dir);
    nikgob_import::fsutil::create_dir_all(target_dir)
        .map_err(|e| format!("mkdir {}: {e}", target_dir.display()))?;

    // Ensure basic disk headroom before writing temp + destination Opus.
    let need_free = (src_len / 2).max(2 * 1024 * 1024);
    if let Some(at) = existing(target_dir)
        && let Some(free) = free_bytes(&at)
        && free < need_free
    {
        return Err(format!("insufficient disk space on {}: {free} < {need_free}", at.display()));
    }

    struct TempGuard(Option<PathBuf>);
    impl Drop for TempGuard {
        fn drop(&mut self) {
            if let Some(p) = self.0.take() {
                let _ = std::fs::remove_file(p);
            }
        }
    }

    let tmp = target_dir.join(format!(".{track_id}.{:016x}.nikgobtmp.opus", fastrand::u64(..)));
    let mut tmp_guard = TempGuard(Some(tmp.clone()));

    let encoded = RopusEncoder
        .encode_to_opus(src_path, &tmp, &EncodeOptions { bitrate_kbps: opus_bitrate })
        .map_err(|e| format!("opus encode {}: {e}", src_path.display()))?;

    if let Ok((mut tags, _)) = nikgob_import::tags::read_tags(src_path) {
        tags.track_id = Some(track_id);
        let _ = nikgob_import::tags::write_tags(&tmp, &tags);
    }

    let new_len = std::fs::metadata(&tmp)
        .map(|m| m.len())
        .unwrap_or(0);
    if new_len == 0 {
        return Err(format!("encoded opus {} is empty", tmp.display()));
    }
    nikgob_import::tags::read_tags(&tmp)
        .map_err(|e| format!("verify encoded opus {}: {e}", tmp.display()))?;
    let opus_hash = nikgob_import::fsutil::hash_file(&tmp)
        .map_err(|e| format!("hash encoded opus {}: {e}", tmp.display()))?;

    let placed = nikgob_import::fsutil::move_unique_verified(&tmp, &target, &opus_hash)
        .map_err(|e| format!("place converted opus {}: {e}", target.display()))?;
    tmp_guard.0 = None;

    if !nikgob_import::fsutil::plain_file_inside(&placed, library_dir) {
        let _ = std::fs::remove_file(&placed);
        return Err(format!("placed opus {} escaped library_dir", placed.display()));
    }

    let mut new_src = Source::new(
        track_id,
        SourceKind::LocalFile,
        placed.to_string_lossy().into_owned(),
        Codec::Opus,
    );
    new_src.bitrate = Some(encoded.bitrate_kbps.max(opus_bitrate));
    new_src.sample_rate = Some(48_000);
    let opus_score = nikgob_core::model::quality_score(
        &Codec::Opus,
        new_src.bitrate,
        new_src.sample_rate,
        None,
        false,
    );
    let base_score = if orig_score > 0 {
        orig_score
    } else {
        nikgob_core::model::quality_score(orig_codec, None, Some(44_100), Some(16), false)
    };
    new_src.quality_score = base_score.max(opus_score);
    new_src.file_hash = Some(opus_hash.clone());
    new_src.size_bytes = Some(new_len);
    new_src.added_at = nikgob_library::now_ms();

    let committed = match replace_source {
        Some(old_id) => lib.replace_local_source(old_id, track_id, Some(&new_src)),
        None => lib.add_source(&new_src).map(|_| ()),
    };
    if let Err(e) = committed {
        let _ = std::fs::remove_file(&placed);
        return Err(format!("commit opus source for {track_id}: {e}"));
    }

    stamp_file(lib, &placed, new_len, &opus_hash);
    Ok(TranscodeResult { new_len })
}

fn run_purge_lossless(
    lib: &Library,
    root: &Path,
    library_dir: &Path,
    masters_dir: &Path,
    masters: bool,
    convert_tracks: bool,
    opus_bitrate: u32,
) -> PurgeReport {
    let mut rep = PurgeReport::default();

    // Step 1 (FIRST): library lossless sources — convert or drop redundant
    // lossless copies while keeping every track backed by a verified Opus file.
    if let Ok(sources) = lib.local_lossless_sources() {
        for src in sources {
            let path = resolve(root, &src.locator);
            if !nikgob_import::fsutil::plain_file_inside(&path, library_dir) {
                rep.skipped_no_opus += 1;
                continue;
            }
            let old_len = std::fs::metadata(&path)
                .map(|m| m.len())
                .unwrap_or(src.size_bytes.unwrap_or(0));
            if has_verified_local_replacement(lib, root, library_dir, src.track_id, Some(src.id)) {
                match lib.replace_local_source(src.id, src.track_id, None) {
                    Ok(()) => match std::fs::remove_file(&path) {
                        Ok(()) => {
                            rep.freed_bytes = rep.freed_bytes.saturating_add(old_len);
                            rep.deleted_files += 1;
                        }
                        Err(e) => {
                            log::warn!("storage: remove redundant lossless {} failed: {e}", path.display());
                            rep.failed += 1;
                        }
                    },
                    Err(e) => {
                        log::warn!("storage: replace_local_source {} failed: {e}", src.id);
                        rep.failed += 1;
                    }
                }
                continue;
            }
            if !convert_tracks {
                rep.skipped_no_opus += 1;
                continue;
            }
            match transcode_flac_to_opus_verified(
                lib,
                library_dir,
                src.track_id,
                &path,
                Some(src.id),
                src.quality_score,
                &src.codec,
                opus_bitrate,
            ) {
                Ok(res) => match std::fs::remove_file(&path) {
                    Ok(()) => {
                        rep.freed_bytes = rep.freed_bytes.saturating_add(old_len.saturating_sub(res.new_len));
                        rep.deleted_files += 1;
                        rep.converted += 1;
                    }
                    Err(e) => {
                        log::warn!("storage: remove converted lossless {} failed: {e}", path.display());
                        rep.converted += 1;
                        rep.failed += 1;
                    }
                },
                Err(e) => {
                    log::warn!("storage: lossless convert {} failed: {e}", path.display());
                    rep.failed += 1;
                }
            }
        }
    }

    // Step 2 (SECOND): tracked masters inside `masters_dir` under `master_writes()`.
    // Never walk dot-dirs (`.nikgob-backup/`), never delete a master unless EVERY
    // live track it backs has a verified local non-lossless replacement on disk.
    if masters && !masters_dir.as_os_str().is_empty() && masters_dir.is_dir() {
        let _writes = nikgob_import::master_writes();
        if let Ok(all_masters) = lib.masters_after("", u32::MAX) {
            for mf in all_masters {
                let codec = Codec::parse(&mf.item.codec);
                if !codec.is_lossless() {
                    continue;
                }
                let files = master_audio_files(masters_dir, &mf);
                if files.is_empty() {
                    continue;
                }
                let live_tracks = lib.live_track_ids(&mf.item.tracks).unwrap_or_default();
                if live_tracks.is_empty() {
                    rep.skipped_no_opus += 1;
                    continue;
                }
                let mut all_have_opus = live_tracks
                    .iter()
                    .all(|t| has_verified_local_replacement(lib, root, library_dir, *t, None));
                let mut opus_len = 0u64;
                if !all_have_opus {
                    if convert_tracks
                        && live_tracks.len() == 1
                        && !is_image_master(masters_dir, &mf.item.hash, &files)
                    {
                        match transcode_flac_to_opus_verified(
                            lib,
                            library_dir,
                            live_tracks[0],
                            &files[0],
                            None,
                            0,
                            &codec,
                            opus_bitrate,
                        ) {
                            Ok(res)
                                if has_verified_local_replacement(
                                    lib,
                                    root,
                                    library_dir,
                                    live_tracks[0],
                                    None,
                                ) =>
                            {
                                rep.converted += 1;
                                opus_len = res.new_len;
                                all_have_opus = true;
                            }
                            Ok(_) => {
                                log::warn!(
                                    "storage: post-convert verification failed for master {}",
                                    mf.item.hash
                                );
                                rep.failed += 1;
                                continue;
                            }
                            Err(e) => {
                                log::warn!("storage: master {} convert failed: {e}", mf.item.hash);
                                rep.failed += 1;
                                continue;
                            }
                        }
                    } else {
                        rep.skipped_no_opus += 1;
                        continue;
                    }
                }
                if !all_have_opus {
                    rep.skipped_no_opus += 1;
                    continue;
                }
                let mut all_removed = true;
                let mut removed_bytes = 0u64;
                for p in &files {
                    let len = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
                    match std::fs::remove_file(p) {
                        Ok(()) => {
                            removed_bytes = removed_bytes.saturating_add(len);
                            rep.deleted_files += 1;
                            if let Some(parent) = p.parent() {
                                nikgob_import::fsutil::prune_empty_dirs(parent, masters_dir);
                            }
                        }
                        Err(e) => {
                            log::warn!("storage: remove master {} failed: {e}", p.display());
                            all_removed = false;
                            rep.failed += 1;
                        }
                    }
                }
                if all_removed {
                    for ext in ["json", "cue"] {
                        let sidecar = masters_dir.join(format!("{}.{ext}", mf.item.hash));
                        if nikgob_import::fsutil::plain_file_inside(&sidecar, masters_dir) {
                            let _ = std::fs::remove_file(&sidecar);
                        }
                    }
                    if let Err(e) = lib.clear_local_master_hash(&mf.item.hash) {
                        log::warn!("storage: clear_local_master_hash {}: {e}", mf.item.hash);
                    }
                    rep.freed_bytes = rep.freed_bytes.saturating_add(removed_bytes.saturating_sub(opus_len));
                }
            }
        }
    }
    rep
}

/// The count: the library's files (`root` resolves their locators), the
/// originals in `masters_dir`, the disks of `library_dir` and `masters_dir`,
/// and the honest FLAC safety breakdown (`ready` / `convert` / `unreplaceable`
/// / `remote_backed_up`). None when the library could not be read.
#[cfg_attr(not(test), allow(dead_code))]
fn count(lib: &Library, root: &Path, library_dir: &Path, masters_dir: &Path) -> Option<(v::StorageView, DiskPaths)> {
    count_with_caches(lib, root, library_dir, masters_dir, None)
}

fn count_with_caches(
    lib: &Library,
    root: &Path,
    library_dir: &Path,
    masters_dir: &Path,
    cache_paths: Option<&CachePaths>,
) -> Option<(v::StorageView, DiskPaths)> {
    let started = Instant::now();
    let sizes = match lib.local_file_sizes() {
        Ok(s) => s,
        Err(e) => {
            log::warn!("storage: the library's files could not be read: {e}");
            return None;
        }
    };
    let unknown: u64 = sizes.unknown.iter().filter_map(|l| file_len(&resolve(root, l))).sum();
    let library = sizes.known.saturating_add(unknown);
    let lossless_unknown: u64 = sizes.lossless_unknown.iter().filter_map(|l| file_len(&resolve(root, l))).sum();
    let lossless_bytes = sizes.lossless_known.saturating_add(lossless_unknown);
    // The originals inside the library's folder are not its files either:
    // the walk counts them wherever they are.
    let masters = if masters_dir.as_os_str().is_empty() { 0 } else { folder_size(masters_dir) };

    let mut flac_ready_tracks = 0u32;
    let mut flac_ready_bytes = 0u64;
    let mut flac_convert_tracks = 0u32;
    let mut flac_convert_bytes = 0u64;
    let mut flac_unreplaceable_tracks = 0u32;
    let mut flac_unreplaceable_bytes = 0u64;
    let mut ready_seen: HashSet<TrackId> = HashSet::new();
    let mut convert_seen: HashSet<TrackId> = HashSet::new();
    let mut unreplaceable_seen: HashSet<TrackId> = HashSet::new();

    if let Ok(sources) = lib.local_lossless_sources() {
        for src in sources {
            let path = resolve(root, &src.locator);
            let bytes = file_len(&path).or(src.size_bytes).unwrap_or(0);
            if !nikgob_import::fsutil::plain_file_inside(&path, library_dir) {
                if unreplaceable_seen.insert(src.track_id) {
                    flac_unreplaceable_tracks += 1;
                }
                flac_unreplaceable_bytes = flac_unreplaceable_bytes.saturating_add(bytes);
            } else if has_verified_local_replacement(lib, root, library_dir, src.track_id, Some(src.id)) {
                if ready_seen.insert(src.track_id) {
                    flac_ready_tracks += 1;
                }
                flac_ready_bytes = flac_ready_bytes.saturating_add(bytes);
            } else {
                if convert_seen.insert(src.track_id) {
                    flac_convert_tracks += 1;
                }
                flac_convert_bytes = flac_convert_bytes.saturating_add(bytes);
            }
        }
    }

    let mut removable_master_hashes: Vec<String> = Vec::new();
    if !masters_dir.as_os_str().is_empty()
        && masters_dir.is_dir()
        && let Ok(all_masters) = lib.masters_after("", u32::MAX)
    {
        for mf in all_masters {
            if !Codec::parse(&mf.item.codec).is_lossless() {
                continue;
            }
            let files = master_audio_files(masters_dir, &mf);
            if files.is_empty() {
                continue;
            }
            let bytes: u64 = files.iter().filter_map(|p| file_len(p)).sum();
            let live_tracks = lib.live_track_ids(&mf.item.tracks).unwrap_or_default();
            if live_tracks.is_empty() {
                flac_unreplaceable_tracks += 1;
                flac_unreplaceable_bytes = flac_unreplaceable_bytes.saturating_add(bytes);
                continue;
            }
            let all_have_opus = live_tracks
                .iter()
                .all(|t| has_verified_local_replacement(lib, root, library_dir, *t, None));
            if all_have_opus {
                let added = live_tracks.iter().filter(|t| ready_seen.insert(**t)).count() as u32;
                flac_ready_tracks += added;
                flac_ready_bytes = flac_ready_bytes.saturating_add(bytes);
                removable_master_hashes.push(mf.item.hash);
            } else if live_tracks.len() == 1 && !is_image_master(masters_dir, &mf.item.hash, &files) {
                if convert_seen.insert(live_tracks[0]) {
                    flac_convert_tracks += 1;
                }
                flac_convert_bytes = flac_convert_bytes.saturating_add(bytes);
                removable_master_hashes.push(mf.item.hash);
            } else {
                let added = live_tracks.iter().filter(|t| unreplaceable_seen.insert(**t)).count() as u32;
                flac_unreplaceable_tracks += added.max(1);
                flac_unreplaceable_bytes = flac_unreplaceable_bytes.saturating_add(bytes);
            }
        }
    }

    let me = lib.device_id().0;
    let flac_remote_backed_up = !removable_master_hashes.is_empty()
        && removable_master_hashes.iter().all(|h| {
            lib.verified_holders(h, std::slice::from_ref(&me))
                .ok()
                .is_some_and(|holders| !holders.is_empty())
        });

    let mut places = vec![library_dir.to_owned()];
    if masters > 0 {
        places.push(masters_dir.to_owned());
    }
    // Files kept outside the library's folder may be on other disks: their
    // folders, each once.
    places.extend(outside_folders(&sizes.absolute, library_dir, masters_dir));
    let places = disk_paths(&places);
    let disks = disk_space(&places);
    log::debug!(
        "storage: {} files ({} looked at), originals {masters} B, lossless {} ({lossless_bytes} B), {} disks, in {:?}",
        library,
        sizes.unknown.len(),
        sizes.lossless_tracks,
        disks.len(),
        started.elapsed()
    );
    let caches = cache_paths
        .map(|p| scan_caches(lib, p))
        .unwrap_or_default();
    let view = v::StorageView {
        known: true,
        library,
        masters,
        lossless_tracks: sizes.lossless_tracks,
        lossless_bytes,
        cleaning_lossless: false,
        flac_ready_tracks,
        flac_ready_bytes,
        flac_convert_tracks,
        flac_convert_bytes,
        flac_unreplaceable_tracks,
        flac_unreplaceable_bytes,
        flac_remote_backed_up,
        disks,
        caches,
    };
    Some((view, places))
}

#[derive(Default, Debug, PartialEq, Eq)]
struct CleanStorageReport {
    freed_bytes: u64,
    partial: bool,
    failed: bool,
    did_work: bool,
    stream_after: Option<u64>,
    #[cfg(feature = "align")]
    reconcile_karaoke: bool,
}

/// Returns `true` only when `path` is a real directory and NOT a symlink or
/// Windows NTFS junction/reparse point.
fn is_real_dir(path: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return false;
        }
    }
    true
}

/// Resolves `base/parts...` verifying that every intermediate directory from
/// `base` downward is a real non-symlink/non-reparse directory. Prevents cache
/// cleanup from ever escaping via a symlinked or junctioned cache subdirectory.
fn real_sub_dir(base: &Path, parts: &[&str]) -> Option<PathBuf> {
    if !is_real_dir(base) {
        return None;
    }
    let mut cur = base.to_path_buf();
    for part in parts {
        cur.push(part);
        if !is_real_dir(&cur) {
            return None;
        }
    }
    Some(cur)
}

/// Sums regular file sizes under `dir` recursively without following symlinks
/// or reparse points at the root or any child.
fn recursive_file_bytes(dir: &Path) -> u64 {
    if !is_real_dir(dir) {
        return 0;
    }
    let mut total = 0u64;
    let mut todo = vec![dir.to_owned()];
    while let Some(d) = todo.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else { continue };
        for e in entries.flatten() {
            let Ok(kind) = e.file_type() else { continue };
            if kind.is_symlink() {
                continue;
            }
            let p = e.path();
            if kind.is_dir() {
                if is_real_dir(&p) {
                    todo.push(p);
                }
            } else if kind.is_file() {
                total = total.saturating_add(e.metadata().map_or(0, |m| m.len()));
            }
        }
    }
    total
}

fn is_fresh_tmp(name: &str, own_pid_marker: &str, meta: Option<&std::fs::Metadata>) -> bool {
    if !name.ends_with(".tmp") {
        return false;
    }
    if name.contains(own_pid_marker) {
        return true;
    }
    // Android cover cache names in-flight writes `<hash>.<serial>.tmp` (no PID);
    // skip any `.tmp` younger than 1 hour (or with unreadable/future mtime).
    !meta.is_some_and(|m| is_older_than(m, Duration::from_secs(3600)))
}

/// Sums cover cache files in `cache/covers` (skipping in-flight `.tmp` files)
/// and direct files in `.musiclib/covers/sync` (skipping active `.part`/`.tmp`
/// Mesh staging files so scan matches cleanup).
fn scan_covers_bytes(cache_dir: &Path, library_dir: &Path) -> u64 {
    let own = format!(".{}-", std::process::id());
    let mut total = 0u64;
    if let Some(web_dir) = real_sub_dir(cache_dir, &["covers"])
        && let Ok(entries) = std::fs::read_dir(&web_dir)
    {
        for e in entries.flatten() {
            let Ok(kind) = e.file_type() else { continue };
            if !kind.is_file() {
                continue;
            }
            let name = e.file_name();
            let name = name.to_string_lossy();
            let meta = e.metadata().ok();
            if is_fresh_tmp(&name, &own, meta.as_ref()) {
                continue;
            }
            total = total.saturating_add(meta.map_or(0, |m| m.len()));
        }
    }
    if let Some(sync_dir) = real_sub_dir(library_dir, &[".musiclib", "covers", "sync"])
        && let Ok(entries) = std::fs::read_dir(&sync_dir)
    {
        for e in entries.flatten() {
            let Ok(kind) = e.file_type() else { continue };
            if !kind.is_file() {
                continue;
            }
            let name = e.file_name();
            let name = name.to_string_lossy();
            if name.ends_with(".part") || name.ends_with(".tmp") {
                continue;
            }
            total = total.saturating_add(e.metadata().map_or(0, |m| m.len()));
        }
    }
    total
}

/// Scans `logs/` returning `(total_bytes, clearable_archived_bytes)`.
/// The active `nikgob.log` and internal dot-markers are never marked clearable.
fn scan_logs_bytes(log_dir: Option<&Path>) -> (u64, u64) {
    let Some(dir) = log_dir.filter(|d| is_real_dir(d)) else {
        return (0, 0);
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return (0, 0);
    };
    let mut total = 0u64;
    let mut clearable = 0u64;
    for e in entries.flatten() {
        let Ok(kind) = e.file_type() else { continue };
        if !kind.is_file() {
            continue;
        }
        let name = e.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') {
            continue;
        }
        let len = e.metadata().map_or(0, |m| m.len());
        total = total.saturating_add(len);
        if name != "nikgob.log" {
            clearable = clearable.saturating_add(len);
        }
    }
    (total, clearable)
}

fn is_older_than(meta: &std::fs::Metadata, age: Duration) -> bool {
    meta.modified()
        .ok()
        .and_then(|m| std::time::SystemTime::now().duration_since(m).ok())
        .is_some_and(|d| d >= age)
}

/// Scans orphaned temporary files older than `stale_age`:
/// - `.part` files in `.musiclib/replica/` and `cache/`
/// - leftover `tmp/cue/` files under `cache_dir` and `data_dir`
/// - leftover `stems-upload-*` files under `cache_dir` and `data_dir`
fn scan_temp_bytes_with_age(paths: &CachePaths, stale_age: Duration) -> u64 {
    let mut total = 0u64;
    let flat_dirs = [
        real_sub_dir(&paths.library_dir, &[".musiclib", "replica"]),
        is_real_dir(&paths.cache_dir).then(|| paths.cache_dir.clone()),
    ];
    for dir in flat_dirs.into_iter().flatten() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            let Ok(kind) = e.file_type() else { continue };
            if !kind.is_file() {
                continue;
            }
            let name = e.file_name();
            let name = name.to_string_lossy();
            if (name.ends_with(".part") || name.starts_with("stems-upload-"))
                && let Ok(meta) = e.metadata()
                && is_older_than(&meta, stale_age)
            {
                total = total.saturating_add(meta.len());
            }
        }
    }
    let upload_dirs = [
        real_sub_dir(&paths.cache_dir, &["stems-upload"]),
        real_sub_dir(&std::env::temp_dir(), &["nikgob-stems-upload"]),
    ];
    for upload_dir in upload_dirs.into_iter().flatten() {
        let Ok(entries) = std::fs::read_dir(&upload_dir) else { continue };
        for e in entries.flatten() {
            let Ok(kind) = e.file_type() else { continue };
            if !kind.is_file() {
                continue;
            }
            let name = e.file_name();
            let name = name.to_string_lossy();
            if name.starts_with("mesh-")
                && name.ends_with(".audio")
                && let Ok(meta) = e.metadata()
                && is_older_than(&meta, stale_age)
            {
                total = total.saturating_add(meta.len());
            }
        }
    }
    let cue_dirs = [
        real_sub_dir(&paths.cache_dir, &["tmp", "cue"]),
        real_sub_dir(&paths.data_dir, &["tmp", "cue"]),
        real_sub_dir(&std::env::temp_dir(), &["nikgob-cue"]),
    ];
    for cue_dir in cue_dirs.into_iter().flatten() {
        let mut todo = vec![cue_dir];
        while let Some(d) = todo.pop() {
            let Ok(entries) = std::fs::read_dir(&d) else { continue };
            for e in entries.flatten() {
                let Ok(kind) = e.file_type() else { continue };
                if kind.is_symlink() {
                    continue;
                }
                let p = e.path();
                if kind.is_dir() {
                    if is_real_dir(&p) {
                        todo.push(p);
                    }
                } else if kind.is_file()
                    && let Ok(meta) = e.metadata()
                    && is_older_than(&meta, stale_age)
                {
                    total = total.saturating_add(meta.len());
                }
            }
        }
    }
    total
}

fn scan_caches(lib: &Library, paths: &CachePaths) -> v::CacheBreakdown {
    let covers_bytes = scan_covers_bytes(&paths.cache_dir, &paths.library_dir);
    let models_bytes = paths
        .models_dir
        .as_deref()
        .map_or(0, recursive_file_bytes);
    let (db_bytes, db_reclaimable_bytes) = lib.db_disk_usage();
    let (logs_bytes, logs_clearable_bytes) = scan_logs_bytes(paths.log_dir.as_deref());
    let temp_bytes = scan_temp_bytes_with_age(paths, TEMP_STALE_AGE);
    v::CacheBreakdown {
        known: true,
        refreshing: false,
        cleaning: false,
        covers_bytes,
        models_bytes,
        db_bytes,
        db_reclaimable_bytes,
        logs_bytes,
        logs_clearable_bytes,
        temp_bytes,
    }
}

fn clear_covers(paths: &CachePaths) -> (u64, bool) {
    let own = format!(".{}-", std::process::id());
    let mut freed = 0u64;
    let mut partial = false;
    if let Some(web_dir) = real_sub_dir(&paths.cache_dir, &["covers"])
        && let Ok(entries) = std::fs::read_dir(&web_dir)
    {
        for e in entries.flatten() {
            let Ok(kind) = e.file_type() else { continue };
            if !kind.is_file() {
                continue;
            }
            let name = e.file_name();
            let name = name.to_string_lossy();
            let meta = e.metadata().ok();
            if is_fresh_tmp(&name, &own, meta.as_ref()) {
                continue;
            }
            let len = meta.map_or(0, |m| m.len());
            match std::fs::remove_file(e.path()) {
                Ok(()) => freed = freed.saturating_add(len),
                Err(_) => partial = true,
            }
        }
    }
    if let Some(sync_dir) = real_sub_dir(&paths.library_dir, &[".musiclib", "covers", "sync"])
        && let Ok(entries) = std::fs::read_dir(&sync_dir)
    {
        for e in entries.flatten() {
            let Ok(kind) = e.file_type() else { continue };
            if !kind.is_file() {
                continue;
            }
            let name = e.file_name();
            let name = name.to_string_lossy();
            if name.ends_with(".part") || name.ends_with(".tmp") {
                continue;
            }
            let len = e.metadata().map_or(0, |m| m.len());
            match std::fs::remove_file(e.path()) {
                Ok(()) => freed = freed.saturating_add(len),
                Err(_) => partial = true,
            }
        }
    }
    (freed, partial)
}

fn clear_temp_with_age(paths: &CachePaths, stale_age: Duration) -> (u64, bool) {
    let mut freed = 0u64;
    let mut partial = false;
    let flat_dirs = [
        real_sub_dir(&paths.library_dir, &[".musiclib", "replica"]),
        is_real_dir(&paths.cache_dir).then(|| paths.cache_dir.clone()),
    ];
    for dir in flat_dirs.into_iter().flatten() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            let Ok(kind) = e.file_type() else { continue };
            if !kind.is_file() {
                continue;
            }
            let name = e.file_name();
            let name = name.to_string_lossy();
            if (name.ends_with(".part") || name.starts_with("stems-upload-"))
                && let Ok(meta) = e.metadata()
                && is_older_than(&meta, stale_age)
            {
                let len = meta.len();
                match std::fs::remove_file(e.path()) {
                    Ok(()) => freed = freed.saturating_add(len),
                    Err(_) => partial = true,
                }
            }
        }
    }
    let upload_dirs = [
        real_sub_dir(&paths.cache_dir, &["stems-upload"]),
        real_sub_dir(&std::env::temp_dir(), &["nikgob-stems-upload"]),
    ];
    for upload_dir in upload_dirs.into_iter().flatten() {
        let Ok(entries) = std::fs::read_dir(&upload_dir) else { continue };
        for e in entries.flatten() {
            let Ok(kind) = e.file_type() else { continue };
            if !kind.is_file() {
                continue;
            }
            let name = e.file_name();
            let name = name.to_string_lossy();
            if name.starts_with("mesh-")
                && name.ends_with(".audio")
                && let Ok(meta) = e.metadata()
                && is_older_than(&meta, stale_age)
            {
                let len = meta.len();
                match std::fs::remove_file(e.path()) {
                    Ok(()) => freed = freed.saturating_add(len),
                    Err(_) => partial = true,
                }
            }
        }
    }
    let cue_dirs = [
        real_sub_dir(&paths.cache_dir, &["tmp", "cue"]),
        real_sub_dir(&paths.data_dir, &["tmp", "cue"]),
        real_sub_dir(&std::env::temp_dir(), &["nikgob-cue"]),
    ];
    for cue_dir in cue_dirs.into_iter().flatten() {
        let mut dirs = Vec::new();
        let mut todo = vec![cue_dir];
        while let Some(d) = todo.pop() {
            let Ok(entries) = std::fs::read_dir(&d) else { continue };
            for e in entries.flatten() {
                let Ok(kind) = e.file_type() else { continue };
                if kind.is_symlink() {
                    continue;
                }
                let p = e.path();
                if kind.is_dir() {
                    if is_real_dir(&p) {
                        dirs.push(p.clone());
                        todo.push(p);
                    }
                } else if kind.is_file()
                    && let Ok(meta) = e.metadata()
                    && is_older_than(&meta, stale_age)
                {
                    let len = meta.len();
                    match std::fs::remove_file(p) {
                        Ok(()) => freed = freed.saturating_add(len),
                        Err(_) => partial = true,
                    }
                }
            }
        }
        // Prune now-empty nested directories deepest-first.
        for d in dirs.into_iter().rev() {
            let _ = std::fs::remove_dir(d);
        }
    }
    // Remove stale empty leftover subdirectories in `<data_dir>/Downloads/`,
    // skipping dot-dirs (e.g. `.sources`) and freshly created active folders.
    if let Some(dl_dir) = real_sub_dir(&paths.data_dir, &["Downloads"])
        && let Ok(entries) = std::fs::read_dir(&dl_dir)
    {
        for e in entries.flatten() {
            let name = e.file_name();
            if name.to_string_lossy().starts_with('.') {
                continue;
            }
            let p = e.path();
            if is_real_dir(&p) && e.metadata().is_ok_and(|m| is_older_than(&m, stale_age)) {
                let _ = std::fs::remove_dir(p);
            }
        }
    }
    (freed, partial)
}

fn clear_archived_logs(log_dir: Option<&Path>) -> (u64, bool) {
    let Some(dir) = log_dir.filter(|d| is_real_dir(d)) else {
        return (0, false);
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return (0, false);
    };
    let mut freed = 0u64;
    let mut partial = false;
    for e in entries.flatten() {
        let Ok(kind) = e.file_type() else { continue };
        if !kind.is_file() {
            continue;
        }
        let name = e.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') || name == "nikgob.log" {
            continue;
        }
        let len = e.metadata().map_or(0, |m| m.len());
        match std::fs::remove_file(e.path()) {
            Ok(()) => freed = freed.saturating_add(len),
            Err(_) => partial = true,
        }
    }
    (freed, partial)
}

fn enforce_logs_hygiene(log_dir: Option<&Path>) -> u64 {
    let Some(dir) = log_dir.filter(|d| is_real_dir(d)) else {
        return 0;
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut active_bytes = 0u64;
    let mut archived: Vec<(PathBuf, u64, std::time::SystemTime)> = Vec::new();
    let mut freed = 0u64;
    for e in entries.flatten() {
        let Ok(kind) = e.file_type() else { continue };
        if !kind.is_file() {
            continue;
        }
        let Ok(meta) = e.metadata() else { continue };
        let name = e.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') {
            continue;
        }
        if name == "nikgob.log" {
            active_bytes = active_bytes.saturating_add(meta.len());
            continue;
        }
        if is_older_than(&meta, LOG_ARCHIVED_MAX_AGE) {
            if std::fs::remove_file(e.path()).is_ok() {
                freed = freed.saturating_add(meta.len());
            }
        } else {
            let modified = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
            archived.push((e.path(), meta.len(), modified));
        }
    }
    let mut total = active_bytes.saturating_add(archived.iter().map(|(_, l, _)| *l).sum());
    if total > LOG_DIR_CAP_BYTES {
        archived.sort_by_key(|(_, _, modified)| *modified);
        for (path, len, _) in archived {
            if total <= LOG_DIR_CAP_BYTES {
                break;
            }
            if std::fs::remove_file(&path).is_ok() {
                total = total.saturating_sub(len);
                freed = freed.saturating_add(len);
            }
        }
    }
    freed
}

fn run_clean_storage(lib: &Library, paths: &CachePaths, what: v::StorageCleanup) -> CleanStorageReport {
    let mut rep = CleanStorageReport::default();
    match what {
        v::StorageCleanup::Covers => {
            let (f, p) = clear_covers(paths);
            rep.freed_bytes = f;
            rep.partial = p;
            rep.did_work = f > 0;
        }
        v::StorageCleanup::Temp => {
            let (f, p) = clear_temp_with_age(paths, TEMP_STALE_AGE);
            rep.freed_bytes = f;
            rep.partial = p;
            rep.did_work = f > 0;
        }
        v::StorageCleanup::DatabaseAndLogs => {
            let (log_f, log_p) = clear_archived_logs(paths.log_dir.as_deref());
            let backup_f = lib.prune_old_backups();
            rep.freed_bytes = rep
                .freed_bytes
                .saturating_add(log_f)
                .saturating_add(backup_f);
            rep.partial |= log_p;
            rep.did_work |= log_f > 0 || backup_f > 0;
            match lib.optimize_storage() {
                Ok((db_f, db_p)) => {
                    rep.freed_bytes = rep.freed_bytes.saturating_add(db_f);
                    rep.partial |= db_p;
                    rep.did_work = true;
                }
                Err(e) => {
                    log::warn!("storage: optimize_storage failed: {e}");
                    rep.failed = log_f == 0 && backup_f == 0;
                    rep.partial = true;
                }
            }
        }
        v::StorageCleanup::AllCaches => {
            let (cov_f, cov_p) = clear_covers(paths);
            let (tmp_f, tmp_p) = clear_temp_with_age(paths, TEMP_STALE_AGE);
            let (log_f, log_p) = clear_archived_logs(paths.log_dir.as_deref());
            let backup_f = lib.prune_old_backups();
            rep.freed_bytes = cov_f
                .saturating_add(tmp_f)
                .saturating_add(log_f)
                .saturating_add(backup_f);
            rep.partial = cov_p || tmp_p || log_p;
            rep.did_work = rep.freed_bytes > 0;
            match lib.optimize_storage() {
                Ok((db_f, db_p)) => {
                    rep.freed_bytes = rep.freed_bytes.saturating_add(db_f);
                    rep.partial |= db_p;
                    rep.did_work |= db_f > 0;
                }
                Err(e) => {
                    log::warn!("storage: optimize_storage failed in AllCaches: {e}");
                    rep.partial = true;
                }
            }
        }
        v::StorageCleanup::KaraokeUnsaved => {}
    }
    rep
}

/// One-shot cold-start disk hygiene run off the main loop: cleans stale `.part`
/// and `tmp/cue` leftovers, enforces log directory budget, rotates expired DB
/// backups, sweeps dead-PID `nikgob-live-*.lock` files, and prunes expired
/// ephemeral `meta` cache rows.
fn run_cold_hygiene(lib: &Library, paths: &CachePaths) -> u64 {
    let (temp_freed, _) = clear_temp_with_age(paths, TEMP_STALE_AGE);
    let logs_freed = enforce_logs_hygiene(paths.log_dir.as_deref());
    let backups_freed = lib.prune_old_backups();
    let locks_removed = if paths.masters_dir.as_os_str().is_empty() {
        0
    } else {
        nikgob_import::master_files::clean_stale_live_locks(
            &[paths.masters_dir.as_path()],
            TEMP_STALE_AGE,
        )
    };
    let _ = lib.prune_ephemeral_cache(14 * 86_400_000, 64);
    let total = temp_freed
        .saturating_add(logs_freed)
        .saturating_add(backups_freed);
    if total > 0 || locks_removed > 0 {
        log::info!(
            "storage hygiene: freed {} B (temp {} B, logs {} B, backups {} B, live locks {})",
            total,
            temp_freed,
            logs_freed,
            backups_freed,
            locks_removed
        );
    }
    total
}

/// Absolute path of a source locator (relative ones are under the library).
fn resolve(root: &Path, locator: &str) -> PathBuf {
    let p = Path::new(locator);
    if p.is_absolute() { p.to_owned() } else { root.join(p) }
}

fn file_len(path: &Path) -> Option<u64> {
    std::fs::metadata(path).ok().filter(|m| m.is_file()).map(|m| m.len())
}

/// The bytes of the audio under `dir`, the disc images (APE, WavPack) a cue
/// sheet cuts included (the sidecars beside the originals and any other
/// file are not music, nor are dot names: `.nikgob-backup`'s copies of the
/// database and the like). Links are not followed.
fn folder_size(dir: &Path) -> u64 {
    let mut total = 0u64;
    let mut todo = vec![dir.to_owned()];
    while let Some(d) = todo.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else { continue };
        for e in entries.flatten() {
            if e.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            let Ok(kind) = e.file_type() else { continue };
            if kind.is_dir() {
                todo.push(e.path());
            } else if kind.is_file()
                && (nikgob_import::fsutil::is_audio_file(&e.path())
                    || nikgob_import::fsutil::is_sheet_image_file(&e.path()))
            {
                total = total.saturating_add(e.metadata().map(|m| m.len()).unwrap_or(0));
            }
        }
    }
    total
}

/// The folders of the files at `absolute` that are not under the library
/// or the originals, each once.
fn outside_folders(absolute: &[String], library_dir: &Path, masters_dir: &Path) -> Vec<PathBuf> {
    let mut folders = std::collections::BTreeSet::new();
    for l in absolute {
        let p = Path::new(l);
        if p.starts_with(library_dir) || (!masters_dir.as_os_str().is_empty() && p.starts_with(masters_dir)) {
            continue;
        }
        if let Some(dir) = p.parent() {
            folders.insert(dir.to_owned());
        }
    }
    folders.into_iter().collect()
}

/// The disks `places` are on, each once (by [`disk_key`]), in the order of
/// the places and named by the first of each; one free-space call a disk.
fn disk_paths(places: &[PathBuf]) -> DiskPaths {
    let mut seen = std::collections::HashSet::new();
    places.iter().filter_map(|p| {
        let at = existing(p)?;
        seen.insert(disk_key(&at)?).then(|| (at, disk_name(p)))
    }).collect()
}

fn disk_space(places: &[(PathBuf, String)]) -> Vec<v::DiskSpace> {
    places.iter().filter_map(|(at, name)| {
        let (free, total) = space(at)?;
        Some(v::DiskSpace { name: name.clone(), free, total })
    }).collect()
}

/// `path` or the nearest folder above it that exists (a folder not made
/// yet is on its parent's disk).
fn existing(path: &Path) -> Option<PathBuf> {
    path.ancestors().find(|p| !p.as_os_str().is_empty() && p.exists()).map(Path::to_owned)
}

/// The drive of a path on Windows (`C:`, a share's name).
fn drive_of(path: &Path) -> Option<String> {
    match path.components().next()? {
        Component::Prefix(p) => {
            use std::path::Prefix;
            Some(match p.kind() {
                Prefix::Disk(l) | Prefix::VerbatimDisk(l) => format!("{}:", char::from(l).to_ascii_uppercase()),
                Prefix::UNC(_, share) | Prefix::VerbatimUNC(_, share) => share.to_string_lossy().into_owned(),
                _ => p.as_os_str().to_string_lossy().into_owned(),
            })
        }
        _ => None,
    }
}

/// How the header names the disk of `place` when there are several: its
/// drive on Windows, else the folder's own name.
fn disk_name(place: &Path) -> String {
    drive_of(place)
        .or_else(|| place.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| place.to_string_lossy().into_owned())
}

/// What tells two disks apart.
#[cfg(unix)]
fn disk_key(at: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(at).ok().map(|m| m.dev().to_string())
}

#[cfg(not(unix))]
fn disk_key(at: &Path) -> Option<String> {
    volume_of(at).or_else(|| Some(at.to_string_lossy().into_owned()))
}

/// The volume of a path on Windows as a key: the drive (`c:`), or the
/// whole share (`\\server\share`: shares of the same name on two servers
/// are two disks).
#[cfg_attr(unix, allow(dead_code))]
fn volume_of(path: &Path) -> Option<String> {
    use std::path::Prefix;
    let Component::Prefix(p) = path.components().next()? else { return None };
    Some(match p.kind() {
        Prefix::Disk(l) | Prefix::VerbatimDisk(l) => format!("{}:", char::from(l).to_ascii_lowercase()),
        Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
            format!(r"\\{}\{}", server.to_string_lossy(), share.to_string_lossy()).to_lowercase()
        }
        _ => p.as_os_str().to_string_lossy().to_lowercase(),
    })
}

/// Free bytes (for this user) of the disk `at` is on, `at` existing (the
/// copies from the other devices stop short of a full disk).
pub fn free_bytes(at: &Path) -> Option<u64> {
    space(at).map(|(free, _)| free)
}

/// Free (for this user) and total bytes of the disk `at` is on.
#[cfg(unix)]
fn space(at: &Path) -> Option<(u64, u64)> {
    let s = rustix::fs::statvfs(at).ok()?;
    Some((s.f_bavail.saturating_mul(s.f_frsize), s.f_blocks.saturating_mul(s.f_frsize)))
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn space(at: &Path) -> Option<(u64, u64)> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = at.as_os_str().encode_wide().chain(Some(0)).collect();
    let (mut free, mut total, mut total_free) = (0u64, 0u64, 0u64);
    // SAFETY: `wide` is a NUL-terminated UTF-16 path and the three out
    // values live through the call, which only writes them.
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, &mut total, &mut total_free) };
    (ok != 0).then_some((free, total))
}

#[cfg(not(any(unix, windows)))]
fn space(_: &Path) -> Option<(u64, u64)> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use nikgob_core::model::{Artist, ArtistCredit, Codec, Source, SourceKind, Track};

    #[test]
    fn a_count_is_due_after_a_quiet_change_or_when_stale() {
        let now = Instant::now();
        let mut s = Storage::default();
        assert!(s.due(now), "the first count at once");
        s.busy = true;
        assert!(!s.due(now), "one at a time");
        s = Storage {
            places: None,
            changed: None,
            pending: None,
            busy: false,
            refresh_queued: false,
            cleaning: false,
            cleaning_cache: false,
            hygiene_done: true,
            started_at: now,
            last: Some(now),
        };
        assert!(!s.due(now + Duration::from_secs(60)));
        assert!(s.due(now + REFRESH));
        s.changed = Some(now);
        s.pending = Some(now);
        assert!(!s.due(now + Duration::from_secs(2)), "an import still landing");
        assert!(s.due(now + QUIET));
    }

    #[test]
    fn changes_that_never_go_quiet_are_counted_now_and_then() {
        let now = Instant::now();
        let mut s = Storage {
            places: None,
            changed: None,
            pending: Some(now),
            busy: false,
            refresh_queued: false,
            cleaning: false,
            cleaning_cache: false,
            hygiene_done: true,
            started_at: now,
            last: Some(now),
        };
        // A pulled file every few seconds: never quiet for long.
        s.changed = Some(now + BUSY - Duration::from_secs(1));
        assert!(!s.due(now + BUSY - Duration::from_secs(1)));
        assert!(s.due(now + BUSY), "counted while the files still come");
    }

    #[test]
    fn the_count_sums_recorded_sizes_files_without_one_and_the_originals() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Music");
        let masters = dir.path().join("FLAC");
        std::fs::create_dir_all(root.join("A")).unwrap();
        std::fs::create_dir_all(masters.join("ab")).unwrap();
        std::fs::write(root.join("A").join("3.flac"), vec![0u8; 700]).unwrap();
        std::fs::write(masters.join("ab").join("x.flac"), vec![0u8; 5_000]).unwrap();
        std::fs::write(masters.join("ab").join("x.json"), vec![0u8; 300]).unwrap();

        let lib = Library::open_in_memory().unwrap();
        let a = lib.upsert_artist(&Artist::new("A")).unwrap();
        let credit = ArtistCredit::single(a.name.clone(), Some(a.id));
        for (n, locator, size) in [(1, "A/1.flac", Some(1_000)), (2, "A/2.flac", Some(2_000)), (3, "A/3.flac", None)] {
            let t = lib.upsert_track(&Track::new(format!("{n}"), credit.clone())).unwrap();
            let mut s = Source::new(t.id, SourceKind::LocalFile, locator, Codec::Flac);
            s.size_bytes = size;
            lib.add_source(&s).unwrap();
        }
        let (view, _) = count(&lib, &root, &root, &masters).unwrap();
        assert!(view.known);
        assert_eq!(view.library, 3_700);
        assert_eq!(view.masters, 5_000);
        assert_eq!(view.music(), 8_700);
        // Both folders are on the temp folder's disk: one disk.
        assert_eq!(view.disks.len(), 1, "{:?}", view.disks);
        assert!(view.disks[0].total >= view.disks[0].free && view.disks[0].total > 0);
        // A masters folder not made yet: nothing, and no second disk.
        let (view, _) = count(&lib, &root, &root, &dir.path().join("none")).unwrap();
        assert_eq!((view.masters, view.disks.len()), (0, 1));
    }

    /// The originals' folder keeps out its dot names: `.nikgob-backup` is
    /// the database's own, not music, and a dot file or folder inside is
    /// no original either. Only audio counts — a cue sheet's APE or WavPack
    /// image too: covers, sheets and anything else beside them are not.
    #[test]
    fn the_originals_folder_count_skips_dot_names_and_other_files() {
        let dir = tempfile::tempdir().unwrap();
        let masters = dir.path().join("FLAC");
        std::fs::create_dir_all(masters.join("ab")).unwrap();
        std::fs::create_dir_all(masters.join(".nikgob-backup")).unwrap();
        std::fs::create_dir_all(masters.join("ab").join(".hidden")).unwrap();
        std::fs::write(masters.join("ab").join("x.flac"), vec![0u8; 5_000]).unwrap();
        std::fs::write(masters.join("ab").join("disc.ape"), vec![0u8; 2_000]).unwrap();
        std::fs::write(masters.join("ab").join("disc.wv"), vec![0u8; 1_000]).unwrap();
        std::fs::write(masters.join("ab").join(".y.flac"), vec![0u8; 700]).unwrap();
        std::fs::write(masters.join("ab").join(".hidden").join("z.flac"), vec![0u8; 900]).unwrap();
        std::fs::write(masters.join("ab").join("cover.jpg"), vec![0u8; 800]).unwrap();
        std::fs::write(masters.join("ab").join("x.cue"), vec![0u8; 100]).unwrap();
        std::fs::write(masters.join("ab").join("x.json"), vec![0u8; 300]).unwrap();
        std::fs::write(masters.join("library-1.sqlite"), vec![0u8; 4_000]).unwrap();
        std::fs::write(masters.join(".nikgob-backup").join("library-1.sqlite"), vec![0u8; 12_000]).unwrap();
        assert_eq!(folder_size(&masters), 8_000);
    }

    #[test]
    fn files_outside_the_library_bring_their_folders() {
        let dir = tempfile::tempdir().unwrap();
        let lib = dir.path().join("Music");
        let other = dir.path().join("Other");
        let abs = |p: PathBuf| p.to_string_lossy().into_owned();
        let files = [abs(lib.join("A").join("1.flac")), abs(other.join("x").join("2.flac")), abs(other.join("x").join("3.flac"))];
        assert_eq!(outside_folders(&files, &lib, Path::new("")), vec![other.join("x")]);
        // On the same disk as the library: one disk still.
        std::fs::create_dir_all(other.join("x")).unwrap();
        std::fs::create_dir_all(&lib).unwrap();
        assert_eq!(disk_paths(&[lib.clone(), other.join("x")]).len(), 1);
    }

    #[test]
    fn shares_of_one_name_on_two_servers_are_two_disks() {
        let a = volume_of(Path::new(r"\\server-a\music\x.flac"));
        let b = volume_of(Path::new(r"\\server-b\music\x.flac"));
        #[cfg(windows)]
        {
            assert_eq!(a.as_deref(), Some(r"\\server-a\music"));
            assert_ne!(a, b);
            assert_eq!(volume_of(Path::new(r"C:\Music")), volume_of(Path::new(r"\\?\c:\x")));
        }
        #[cfg(unix)]
        assert_eq!((a, b), (None, None));
    }

    #[test]
    fn disks_are_named_by_drive_or_folder() {
        assert_eq!(disk_name(Path::new("Music")), "Music");
        #[cfg(windows)]
        {
            assert_eq!(disk_name(Path::new(r"E:\Music\FLAC")), "E:");
            assert_eq!(disk_name(Path::new(r"\\?\c:\Music")), "C:");
        }
        #[cfg(unix)]
        assert_eq!(disk_name(Path::new("/mnt/data/FLAC")), "FLAC");
    }

    fn write_wav(path: &Path) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 48_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut w = hound::WavWriter::create(path, spec).unwrap();
        for i in 0..9_600u32 {
            let s = ((i as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 12_000.0) as i16;
            w.write_sample(s).unwrap();
            w.write_sample(s).unwrap();
        }
        w.finalize().unwrap();
    }

    #[test]
    fn purge_masters_without_convert_never_deletes_unreplaced_flac_or_backups() {
        use nikgob_core::model::Master;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Music");
        let masters = dir.path().join("FLAC");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(masters.join(".nikgob-backup")).unwrap();
        let backup = masters.join(".nikgob-backup").join("library-2026-12-24.sqlite");
        std::fs::write(&backup, b"sqlite-backup").unwrap();
        let master_path = masters.join("Artist").join("01.flac");
        std::fs::create_dir_all(master_path.parent().unwrap()).unwrap();
        std::fs::write(&master_path, vec![0u8; 4_096]).unwrap();

        let lib = Library::open_in_memory().unwrap();
        let a = lib.upsert_artist(&Artist::new("Artist")).unwrap();
        let t = lib.upsert_track(&Track::new("Song", ArtistCredit::single(a.name, Some(a.id)))).unwrap();
        lib.put_master(&Master {
            track_id: t.id,
            codec: Codec::Flac,
            file_hash: "h_no_opus".into(),
            size_bytes: 4_096,
            origin: None,
            file_path: Some(master_path.to_string_lossy().into_owned()),
            replicas: Vec::new(),
        })
        .unwrap();

        let rep = run_purge_lossless(&lib, &root, &root, &masters, true, false, 128);
        assert_eq!(rep.deleted_files, 0);
        assert_eq!(rep.converted, 0);
        assert_eq!(rep.skipped_no_opus, 1);
        assert!(master_path.is_file(), "FLAC master without Opus must stay on disk");
        assert!(lib.get_master(t.id).unwrap().is_some(), "master row must stay");
        assert!(backup.is_file(), ".nikgob-backup must never be touched");
    }

    #[test]
    fn purge_masters_with_convert_encodes_verified_opus_first_and_skips_cue_images() {
        use nikgob_core::model::Master;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Music");
        let masters = dir.path().join("FLAC");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&masters).unwrap();

        let lib = Library::open_in_memory().unwrap();
        let a = lib.upsert_artist(&Artist::new("Artist")).unwrap();
        let credit = ArtistCredit::single(a.name, Some(a.id));

        // Single-track lossless master that can be auto-converted to Opus.
        let t1 = lib.upsert_track(&Track::new("Solo", credit.clone())).unwrap();
        let single_path = masters.join("Artist").join("01 - Solo.wav");
        write_wav(&single_path);
        let single_len = std::fs::metadata(&single_path).unwrap().len();
        lib.put_master(&Master {
            track_id: t1.id,
            codec: Codec::Wav,
            file_hash: "h_single".into(),
            size_bytes: single_len,
            origin: None,
            file_path: Some(single_path.to_string_lossy().into_owned()),
            replicas: Vec::new(),
        })
        .unwrap();

        // Multi-track CUE image master without Opus tracks: must stay untouched.
        let t2 = lib.upsert_track(&Track::new("Cue 1", credit.clone())).unwrap();
        let t3 = lib.upsert_track(&Track::new("Cue 2", credit)).unwrap();
        let cue_img = masters.join("h_cue.wav");
        let cue_sheet = masters.join("h_cue.cue");
        write_wav(&cue_img);
        std::fs::write(&cue_sheet, b"FILE \"h_cue.wav\" WAVE\n").unwrap();
        let cue_len = std::fs::metadata(&cue_img).unwrap().len();
        for tid in [t2.id, t3.id] {
            lib.put_master(&Master {
                track_id: tid,
                codec: Codec::Wav,
                file_hash: "h_cue".into(),
                size_bytes: cue_len,
                origin: None,
                file_path: None,
                replicas: Vec::new(),
            })
            .unwrap();
        }

        // Count breakdown before purge: 1 convertible, 2 unreplaceable, not remotely backed up.
        let (before, _) = count(&lib, &root, &root, &masters).unwrap();
        assert_eq!(before.flac_ready_tracks, 0);
        assert_eq!(before.flac_convert_tracks, 1);
        assert_eq!(before.flac_convert_bytes, single_len);
        assert_eq!(before.flac_unreplaceable_tracks, 2);
        assert_eq!(before.flac_unreplaceable_bytes, cue_len);
        assert!(!before.flac_remote_backed_up);

        let rep = run_purge_lossless(&lib, &root, &root, &masters, true, true, 128);
        assert_eq!(rep.converted, 1);
        assert_eq!(rep.deleted_files, 1);
        assert_eq!(rep.skipped_no_opus, 1);
        assert_eq!(rep.failed, 0);

        // Single-track master replaced with verified Opus preserving lossless score rank.
        assert!(!single_path.exists(), "single master removed after verified Opus");
        assert!(lib.get_master(t1.id).unwrap().is_none());
        assert!(has_verified_local_replacement(&lib, &root, &root, t1.id, None));
        let sources = lib.sources_of_track(t1.id).unwrap();
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].codec, Codec::Opus);
        let plain_opus_score = nikgob_core::model::quality_score(&Codec::Opus, Some(128), Some(48_000), None, false);
        assert!(sources[0].quality_score > plain_opus_score, "lossless quality rank preserved");

        // Multi-track CUE image stays completely untouched.
        assert!(cue_img.is_file());
        assert!(cue_sheet.is_file());
        assert!(lib.get_master(t2.id).unwrap().is_some());
        assert!(lib.get_master(t3.id).unwrap().is_some());
    }

    #[test]
    fn purge_convert_ignores_temporary_stream_source_and_encodes_real_lossless() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Music");
        let masters = dir.path().join("FLAC");
        std::fs::create_dir_all(&root).unwrap();

        let lib = Library::open_in_memory().unwrap();
        let a = lib.upsert_artist(&Artist::new("Artist")).unwrap();
        let t = lib.upsert_track(&Track::new("Streamed", ArtistCredit::single(a.name, Some(a.id)))).unwrap();

        let lossless_path = root.join("song.wav");
        write_wav(&lossless_path);
        let mut lossless = Source::new(t.id, SourceKind::LocalFile, "song.wav", Codec::Wav);
        lossless.quality_score = nikgob_core::model::quality_score(&Codec::Wav, None, Some(48_000), Some(16), false);
        let lossless = lib.add_source(&lossless).unwrap();

        // A temporary YouTube stream-cached file must NOT count as a verified Opus replacement.
        let tmp_stream_path = root.join("yt-temp.opus");
        std::fs::write(&tmp_stream_path, b"temp-stream-bytes").unwrap();
        let mut tmp_stream = Source::new(t.id, SourceKind::LocalFile, "yt-temp.opus", Codec::Opus);
        tmp_stream.origin = SourceOrigin::Stream;
        lib.add_source(&tmp_stream).unwrap();

        assert!(!has_verified_local_replacement(&lib, &root, &root, t.id, Some(lossless.id)));

        let rep = run_purge_lossless(&lib, &root, &root, &masters, false, true, 128);
        assert_eq!(rep.converted, 1);
        assert_eq!(rep.deleted_files, 1);
        assert_eq!(rep.failed, 0);
        assert!(!lossless_path.exists());
        assert!(has_verified_local_replacement(&lib, &root, &root, t.id, None));
        let real_opus = lib
            .sources_of_track(t.id)
            .unwrap()
            .into_iter()
            .find(|s| s.codec == Codec::Opus && s.origin != SourceOrigin::Stream)
            .expect("must have encoded a real non-Stream Opus source");
        assert!(real_opus.quality_score >= lossless.quality_score);
    }

    #[test]
    fn purge_convert_keeps_original_lossless_on_encode_failure() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Music");
        let masters = dir.path().join("FLAC");
        std::fs::create_dir_all(&root).unwrap();

        let lib = Library::open_in_memory().unwrap();
        let a = lib.upsert_artist(&Artist::new("Artist")).unwrap();
        let t = lib.upsert_track(&Track::new("Broken", ArtistCredit::single(a.name, Some(a.id)))).unwrap();

        let bad_path = root.join("broken.flac");
        std::fs::write(&bad_path, b"not valid flac audio").unwrap();
        lib.add_source(&Source::new(t.id, SourceKind::LocalFile, "broken.flac", Codec::Flac))
            .unwrap();

        let rep = run_purge_lossless(&lib, &root, &root, &masters, false, true, 128);
        assert_eq!(rep.converted, 0);
        assert_eq!(rep.deleted_files, 0);
        assert_eq!(rep.failed, 1);
        assert!(bad_path.is_file(), "original FLAC must remain intact after encode failure");
        assert_eq!(lib.local_lossless_sources().unwrap().len(), 1);
    }

    #[test]
    fn scan_and_clean_caches_removes_covers_archived_logs_and_stale_temp_only() {
        let dir = tempfile::tempdir().unwrap();
        let lib_dir = dir.path().join("Music");
        let data_dir = dir.path().join("data");
        let cache_dir = dir.path().join("cache");
        let models_dir = data_dir.join("models");
        let log_dir = data_dir.join("logs");

        std::fs::create_dir_all(cache_dir.join("covers")).unwrap();
        std::fs::create_dir_all(lib_dir.join(".musiclib").join("covers").join("sync")).unwrap();
        std::fs::create_dir_all(lib_dir.join(".musiclib").join("replica")).unwrap();
        std::fs::create_dir_all(cache_dir.join("tmp").join("cue")).unwrap();
        std::fs::create_dir_all(&models_dir).unwrap();
        std::fs::create_dir_all(&log_dir).unwrap();

        // Covers (web + sync) + in-flight own PID .tmp (must be skipped!)
        std::fs::write(cache_dir.join("covers").join("abc.img"), vec![0u8; 4_000]).unwrap();
        let own_tmp = cache_dir
            .join("covers")
            .join(format!("def.{}-1.tmp", std::process::id()));
        std::fs::write(&own_tmp, vec![0u8; 999]).unwrap();
        std::fs::write(
            lib_dir.join(".musiclib").join("covers").join("sync").join("s1.jpg"),
            vec![0u8; 2_500],
        )
        .unwrap();

        // Models (counted, NEVER deleted by AllCaches!)
        let model_file = models_dir.join("kim.onnx");
        std::fs::write(&model_file, vec![0u8; 10_000]).unwrap();

        // Logs: active nikgob.log kept, archived nikgob.log.1 + crash.log clearable
        let active_log = log_dir.join("nikgob.log");
        let old_log = log_dir.join("nikgob.log.1");
        std::fs::write(&active_log, vec![b'a'; 3_000]).unwrap();
        std::fs::write(&old_log, vec![b'b'; 5_000]).unwrap();

        // Temp leftovers
        let part_file = lib_dir.join(".musiclib").join("replica").join("x.part");
        let cue_file = cache_dir.join("tmp").join("cue").join("chunk.wav");
        let upload_dir = cache_dir.join("stems-upload");
        std::fs::create_dir_all(&upload_dir).unwrap();
        let upload_file = upload_dir.join("mesh-1-abc-1.audio");
        std::fs::write(&part_file, vec![0u8; 1_200]).unwrap();
        std::fs::write(&cue_file, vec![0u8; 800]).unwrap();
        std::fs::write(&upload_file, vec![0u8; 500]).unwrap();

        let db_path = data_dir.join("library.sqlite");
        let lib = Library::open(&db_path).unwrap();
        let old_backup = data_dir.join("after-takeout-import-20200101");
        std::fs::create_dir_all(&old_backup).unwrap();
        std::fs::write(old_backup.join("library.sqlite"), vec![0u8; 2_200]).unwrap();

        let paths = CachePaths {
            masters_dir: lib_dir.join(".musiclib").join("masters"),
            library_dir: lib_dir,
            data_dir,
            cache_dir,
            models_dir: Some(models_dir),
            log_dir: Some(log_dir),
        };

        let scanned = scan_caches(&lib, &paths);
        assert!(scanned.known);
        assert_eq!(scanned.covers_bytes, 6_500);
        assert_eq!(scanned.models_bytes, 10_000);
        assert!(scanned.db_bytes > 0);
        assert_eq!(scanned.logs_bytes, 8_000);
        assert_eq!(scanned.logs_clearable_bytes, 5_000);
        // Fresh temp files (< 24h) are NOT counted as stale temp yet.
        assert_eq!(scanned.temp_bytes, 0);
        // With age 0, temp files (including private stems-upload) ARE counted & cleaned.
        assert_eq!(scan_temp_bytes_with_age(&paths, Duration::ZERO), 2_500);

        let (temp_freed, temp_partial) = clear_temp_with_age(&paths, Duration::ZERO);
        assert_eq!(temp_freed, 2_500);
        assert!(!temp_partial);
        assert!(!part_file.exists() && !cue_file.exists() && !upload_file.exists());

        // Cold hygiene rotates expired DB backups beside library.sqlite.
        let cold_freed = run_cold_hygiene(&lib, &paths);
        assert!(cold_freed >= 2_200, "cold hygiene must prune expired backups: {cold_freed}");
        assert!(!old_backup.exists());

        let rep = run_clean_storage(&lib, &paths, v::StorageCleanup::AllCaches);
        assert!(!rep.failed);
        assert!(rep.freed_bytes >= 11_500, "covers + archived logs freed: {rep:?}");
        assert!(own_tmp.is_file(), "in-flight cover .tmp for this PID must survive");
        assert!(model_file.is_file(), "AI models must NEVER be deleted by AllCaches");
        assert!(active_log.is_file(), "active nikgob.log must survive");
        assert!(!old_log.exists(), "archived log removed");

        let after = scan_caches(&lib, &paths);
        assert_eq!(after.covers_bytes, 0);
        assert_eq!(after.models_bytes, 10_000);
        assert_eq!(after.logs_clearable_bytes, 0);
        assert_eq!(after.logs_bytes, 3_000);
    }
}
