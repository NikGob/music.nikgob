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

type DiskPaths = Vec<(PathBuf, String)>;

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
    /// When the last count was started.
    last: Option<Instant>,
    /// Background FLAC cleanup/conversion is currently running.
    cleaning: bool,
}

impl Default for Storage {
    fn default() -> Self {
        // The first count right after the start.
        let at = Instant::now().checked_sub(QUIET).unwrap_or_else(Instant::now);
        Self { places: None, changed: Some(at), pending: Some(at), busy: false, last: None, cleaning: false }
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
    /// The library changed: counted again once it is quiet.
    pub(crate) fn storage_changed(&mut self) {
        let now = Instant::now();
        self.storage.changed = Some(now);
        self.storage.pending.get_or_insert(now);
    }

    /// Once a second: starts a count when one is due.
    pub(crate) fn storage_poll(&mut self) {
        if self.autostart_deferred {
            return;
        }
        let now = Instant::now();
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
        let lib = self.lib.clone();
        let later = self.later_tx.clone();
        self.storage.busy = true;
        self.storage.changed = None;
        self.storage.pending = None;
        self.storage.last = Some(now);
        let spawned = std::thread::Builder::new().name("nikgob-storage".into()).spawn(move || {
            let view = if let Some((mut view, places)) = cached {
                view.disks = disk_space(&places);
                Some((view, places))
            } else {
                count(&lib, &root, &library_dir, &masters_dir)
            };
            let _ = later.send(Later::new("the music's size", move |w| w.storage_counted(view)));
        });
        if let Err(e) = spawned {
            log::warn!("storage: the count did not start: {e}");
            self.storage.busy = false;
        }
    }

    fn storage_counted(&mut self, view: Option<(v::StorageView, DiskPaths)>) {
        self.storage.busy = false;
        let Some((mut view, places)) = view else {
            return;
        };
        self.storage.places = Some(places);
        view.cleaning_lossless = self.storage.cleaning;
        if self.state.read().downloads.storage == view {
            return;
        }
        self.publish(|s| s.downloads.storage = view);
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
fn count(lib: &Library, root: &Path, library_dir: &Path, masters_dir: &Path) -> Option<(v::StorageView, DiskPaths)> {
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
    };
    Some((view, places))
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
        s = Storage { places: None, changed: None, pending: None, busy: false, cleaning: false, last: Some(now) };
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
        let mut s = Storage { places: None, changed: None, pending: Some(now), busy: false, cleaning: false, last: Some(now) };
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
}
