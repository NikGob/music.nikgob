use super::*;
use super::commit::Replaced;

/// One writer of the masters folder at a time: the importer placing a
/// master, a move of the whole folder, the cleanup of a stopped torrent
/// taking its masters out of Downloads, a purge or a wrong file taking a
/// master away. Shared by every importer (a new
/// configuration makes a new one). Only blocking threads take it, never the
/// player loop: a holder may copy and hash a whole disc image.
pub fn master_writes() -> MutexGuard<'static, ()> {
    static WRITES: Mutex<()> = Mutex::new(());
    lock(&WRITES)
}

/// What one committed file changed, so a cancelled job can take it back.
pub(super) struct Undo {
    pub(super) track: TrackId,
    /// The track as it was before (`None`: the import made it).
    pub(super) before: Option<Track>,
    pub(super) source: SourceId,
    /// The file it put in the library.
    pub(super) dest: PathBuf,
    /// A master file it put in the masters folder (not one that was there).
    pub(super) master_file: Option<PathBuf>,
    pub(super) master_hash: Option<String>,
    /// The track's master record before this import registered its own
    /// (`None`: it had none), put back when [`Self::master_hash`] is set.
    pub(super) master_before: Option<Master>,
    /// The master record this import wrote: only while the track's record
    /// is still this one is it taken back (a later import of the same track
    /// may have registered its own since).
    pub(super) master_registered: Option<Master>,
    /// The master's sidecar as it was before this import wrote it (`None`:
    /// there was none); a shared image's sidecar names earlier tracks too.
    pub(super) sidecar_before: Option<Vec<u8>>,
    /// The sidecar as this import wrote it: only while it is still this is
    /// the earlier one put back.
    pub(super) sidecar_written: Option<Vec<u8>>,
    /// `(original_path, trash_path)` of any superseded master/sidecar/cue files
    /// moved to Trash on `Decision::Upgrade`, restored if the job is cancelled.
    pub(super) superseded_master_files: Vec<(PathBuf, PathBuf)>,
    /// Lossless Inbox original converted under `skip_masters`, kept intact on
    /// disk until the whole import job completes without cancellation.
    pub(super) deferred_inbox_remove: Option<PathBuf>,
    pub(super) replaced: Replaced,
}

/// Takes back what a cancelled job committed, the last file first: its
/// files go to the Trash (never deleted: an Inbox file may have been the
/// only copy), its rows go, a file it replaced comes back. The master
/// this import wrote goes only when no master row keeps it any more
/// (another import may have taken the very file as its own master): its
/// row and that look happen under the masters' lock. Returns how many
/// files were taken back.
pub(super) fn roll_back(inner: &Inner, journal: Vec<Undo>) -> usize {
    let (cfg, lib) = (&inner.cfg, &inner.library);
    let trash = |f: &Path| {
        if long_path(f).exists() {
            match trash_file(&cfg.trash_dir, f) {
                Ok(to) => log::info!("import cancelled: {} moved to {}", f.display(), to.display()),
                Err(e) => log::warn!("import cancelled: {} stays: {e}", f.display()),
            }
        }
    };
    let mut n = 0;
    for u in journal.into_iter().rev() {
        // Any `u.deferred_inbox_remove` was intentionally kept in Inbox until
        // job completion, so cancelling leaves the lossless original intact.
        trash(&u.dest);
        trash(&u.dest.with_extension("lrc"));
        {
            let _writes = master_writes();
            let masters = cfg.masters_dir();
            if let Some(hash) = &u.master_hash {
                // Only the record this import wrote goes back: one a later
                // import of the track wrote since stays as it is.
                let bare = |m: &Master| Master { replicas: Vec::new(), ..m.clone() };
                let current = lib.get_master(u.track).ok().flatten();
                let ours = current.as_ref().map(bare) == u.master_registered.as_ref().map(bare);
                if ours {
                    let _ = lib.delete_master(u.track);
                    if let Some(m) = &u.master_before
                        && let Err(e) = lib.put_master(m)
                    {
                        log::warn!("import cancelled: the master of {} before is not put back: {e}", u.track);
                    }
                    for (orig, in_trash) in &u.superseded_master_files {
                        if long_path(in_trash).exists() && !long_path(orig).exists() {
                            if let Some(parent) = orig.parent() {
                                let _ = fsutil::create_dir_all(parent);
                            }
                            if let Err(e) = fsutil::move_file(in_trash, orig) {
                                log::warn!("import cancelled: superseded master {} stays in Trash: {e}", orig.display());
                            }
                        }
                    }
                } else {
                    log::info!("import cancelled: the master of {} changed since, it stays", u.track);
                }
                // The sidecar goes back to what it was, while it is still
                // what this import wrote: gone when this import made it and
                // no other master has the file, else as it was (other tracks
                // of an image need it).
                let sidecar = masters.join(format!("{hash}.json"));
                let still_ours = u.sidecar_written.is_some()
                    && std::fs::read(long_path(&sidecar)).ok() == u.sidecar_written;
                match &u.sidecar_before {
                    Some(bytes) if still_ours => {
                        if let Err(e) = master_files::write_whole(&sidecar, bytes) {
                            log::warn!("import cancelled: {} is not put back: {e}", sidecar.display());
                        }
                    }
                    None if still_ours && lib.master_users(hash).unwrap_or(1) == 0 => {
                        let _ = fsutil::remove_file(&sidecar);
                    }
                    _ => {}
                }
            }
            if let Some(file) = &u.master_file {
                let flat = file.parent() == Some(masters.as_path())
                    && u.master_hash.as_deref().is_some_and(|h| file.file_stem().is_some_and(|s| s.to_string_lossy() == h));
                let kept_by_others = if flat {
                    u.master_hash.as_deref().is_none_or(|h| lib.master_users(h).unwrap_or(1) > 0)
                } else {
                    lib.masters_at(&file.to_string_lossy()).unwrap_or(1) > 0
                };
                if kept_by_others {
                    log::info!("import cancelled: {} stays, another master has it", file.display());
                } else {
                    trash(file);
                    // The cue sheet kept with an image master goes with it.
                    if flat {
                        trash(&file.with_extension("cue"));
                    }
                    // The album folder a master kept by name was the first
                    // in goes with it when nothing but its cover is left.
                    if let Some(dir) = file.parent() {
                        fsutil::prune_empty_dirs(dir, &masters);
                    }
                }
            }
        }
        if let Err(e) = lib.forget_source(u.source) {
            log::warn!("import cancelled: the row of {} stays: {e}", u.dest.display());
        }
        u.replaced.undo(lib);
        match &u.before {
            Some(t) => {
                if let Err(e) = lib.put_track_back(t) {
                    log::warn!("import cancelled: {} keeps its new tags: {e}", t.title);
                }
            }
            None => {
                if let Err(e) = lib.forget_new_track(u.track) {
                    log::warn!("import cancelled: track {} stays: {e}", u.track);
                }
            }
        }
        if let Some(dir) = u.dest.parent() {
            fsutil::prune_empty_dirs(dir, &cfg.library_dir);
        }
        n += 1;
    }
    // Albums and artists the job made may be gone: the cache reads again.
    *lock(&inner.store) = Store::new(lib.clone());
    n
}

/// Cleans up a master superseded during `Decision::Upgrade`: once the new
/// master row is committed, checks under [`master_writes`] whether `old`'s
/// audio file and `{old_hash}.json` / `{old_hash}.cue` are now unreferenced,
/// moves unreferenced files to Trash (returned as `(orig, trash)` pairs so a
/// job cancel can restore them), and prunes empty album directories in
/// `masters_dir`.
pub(super) fn cleanup_superseded_master(
    lib: &Library,
    cfg: &ImportConfig,
    old: &Master,
    new: &Master,
) -> Vec<(PathBuf, PathBuf)> {
    if old.file_hash == new.file_hash && old.file_path == new.file_path {
        return Vec::new();
    }
    let _writes = master_writes();
    let masters = cfg.masters_dir();
    let mut trashed = Vec::new();
    let hash_unused = lib.master_users(&old.file_hash).unwrap_or(1) == 0;
    let file_unused = match old.file_path.as_deref() {
        Some(p) => lib.masters_at(p).unwrap_or(1) == 0,
        None => hash_unused,
    };
    let old_file = master_files::master_file(cfg, old);
    let new_file = master_files::master_file(cfg, new);
    if file_unused
        && let Some(file) = old_file
        && new_file.as_deref() != Some(file.as_path())
    {
        match trash_file(&cfg.trash_dir, &file) {
            Ok(to) => {
                log::info!("upgrade: superseded master {} moved to {}", file.display(), to.display());
                if let Some(parent) = file.parent() {
                    fsutil::prune_empty_dirs(parent, &masters);
                }
                trashed.push((file, to));
            }
            Err(e) => log::warn!("upgrade: superseded master {} stays: {e}", file.display()),
        }
    }
    if hash_unused && new.file_hash != old.file_hash {
        for ext in ["json", "cue"] {
            let side = masters.join(format!("{}.{ext}", old.file_hash));
            if long_path(&side).is_file() {
                match trash_file(&cfg.trash_dir, &side) {
                    Ok(to) => trashed.push((side, to)),
                    Err(e) => log::warn!("upgrade: superseded {} stays: {e}", side.display()),
                }
            }
        }
    }
    trashed
}

#[derive(Serialize)]
struct MasterSidecar<'a> {
    track_id: TrackId,
    /// Every track this one file is the master of, when it is several (a
    /// single-file rip of a disc is the master of all its tracks).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    track_ids: Vec<TrackId>,
    codec: &'a Codec,
    file_hash: &'a str,
    size_bytes: u64,
    origin: &'a SourceOrigin,
    /// Where the lossless master is: in the masters folder under its name
    /// (or `{file_hash}.<ext>` for an older one or an image), or a torrent's
    /// payload, which moves into the masters folder when its torrent is
    /// cleaned up: readers of a torrent's must look there and not trust
    /// this field.
    path: String,
    original_name: String,
    /// The cue sheet of a single-file rip, kept as `{file_hash}.cue`, by
    /// the name it came with.
    #[serde(skip_serializing_if = "Option::is_none")]
    cue: Option<String>,
    quality_score: i32,
}

/// The tracks an earlier sidecar of the same file names.
#[derive(serde::Deserialize)]
struct SidecarTracks {
    track_id: TrackId,
    #[serde(default)]
    track_ids: Vec<TrackId>,
}

/// What [`register_master`] did.
pub(super) struct Registered {
    pub(super) master: Master,
    /// The file this call wrote, if it wrote one (for a cancel).
    pub(super) written: Option<PathBuf>,
    /// The sidecar as this call wrote it (a cancel puts the earlier one
    /// back only while it is still this).
    pub(super) sidecar: Option<Vec<u8>>,
}

/// Registers the lossless original as the track's master: torrent payloads
/// stay where they are (they keep seeding); anything else is copied into
/// the masters folder under its name ([`master_files::master_target`]:
/// album artist, album, number and title, the album's `cover.jpg` beside
/// it), never over another file. A file that is a master already (an older
/// `{hash}.<ext>` holding that very file, or one kept by name) is not
/// written again. A track cut out of a single-file rip has the image as its
/// master, shared with the other tracks of the image: the image stays
/// `{hash}.<ext>` with its cue sheet as `{hash}.cue` (a sheet that cannot
/// be kept fails the registration: the sheet is what cuts the image), and
/// is never written over a different file of that name. The master's row
/// is written here, under the masters' lock and durably (a power cut after
/// it keeps it), and only then does an Inbox file go: until the library
/// knows the copy, the Inbox file stays (a failed row takes the copy
/// written now back).
pub(super) fn register_master(
    inner: &Inner,
    a: &Analyzed,
    hash: &str,
    track_id: TrackId,
    id: &Identity,
    cover: Option<&Path>,
) -> Result<Registered> {
    let cfg = &inner.cfg;
    let _writes = master_writes();
    let src = a.master_path();
    let image = a.cue.as_ref().map(|s| &s.image);
    let codec = image.map_or(&a.info.codec, |i| &i.info.codec);
    let size = match image {
        Some(i) => i.size,
        None => fsutil::file_size(src)?,
    };
    let take = src.starts_with(&cfg.inbox_dir);
    let dir = cfg.masters_dir();
    let mut written: Option<PathBuf> = None;
    let mut created_cover: Option<PathBuf> = None;
    let mut file_path = None;
    let cue_dest = dir.join(format!("{hash}.cue"));
    let cue_before = std::fs::read(long_path(&cue_dest)).ok();
    let mut wrote_cue = false;
    let sidecar_path = dir.join(format!("{hash}.json"));
    let sidecar_before = std::fs::read(long_path(&sidecar_path)).ok();
    let mut wrote_sidecar = false;
    // Any files created or overwritten during registration go back when a
    // subsequent step (especially `put_master_durable`) fails.
    let rollback_new = |written: &Option<PathBuf>,
                        created_cover: &Option<PathBuf>,
                        wrote_cue: bool,
                        wrote_sidecar: bool| {
        if let Some(w) = written
            && long_path(src).exists()
        {
            let _ = fsutil::remove_file(w);
        }
        if let Some(c) = created_cover {
            let _ = fsutil::remove_file(c);
        }
        if wrote_cue {
            match &cue_before {
                Some(bytes) => {
                    let _ = master_files::write_whole(&cue_dest, bytes);
                }
                None => {
                    let _ = fsutil::remove_file(&cue_dest);
                }
            }
        }
        if wrote_sidecar {
            match &sidecar_before {
                Some(bytes) => {
                    let _ = master_files::write_whole(&sidecar_path, bytes);
                }
                None => {
                    let _ = fsutil::remove_file(&sidecar_path);
                }
            }
        }
        if let Some(w) = written
            && let Some(parent) = w.parent()
        {
            fsutil::prune_empty_dirs(parent, &dir);
        }
    };
    let path = match &a.origin {
        SourceOrigin::Torrent { .. } => src.to_path_buf(),
        _ => {
            fsutil::create_dir_all(&dir)?;
            let ext = src
                .extension()
                .map(|e| e.to_string_lossy().to_lowercase())
                .unwrap_or_else(|| "flac".to_owned());
            let flat = dir.join(format!("{hash}.{ext}"));
            let flat_there = long_path(&flat).exists();
            if flat_there && master_files::same_content(&flat, size, hash) {
                // This very file, kept the older way: as before.
                flat
            } else if image.is_some() {
                if flat_there {
                    return Err(ImportError::Other(format!(
                        "{} holds another file: the image is not written over it",
                        flat.display()
                    )));
                }
                let placed = master_files::place_master(src, &flat, hash)?;
                if placed.path != flat {
                    if placed.written {
                        let _ = fsutil::remove_file(&placed.path);
                    }
                    return Err(ImportError::Other(format!("{} was taken meanwhile", flat.display())));
                }
                if placed.written {
                    written = Some(flat.clone());
                }
                flat
            } else if let Some(kept) = master_files::existing_copy(&inner.library, &dir, hash, size) {
                file_path = Some(kept.to_string_lossy().into_owned());
                kept
            } else {
                let tag = master_files::hi_res_tag(a.info.bit_depth, a.info.sample_rate);
                // A masters folder too long for a name: the hash names it.
                let target = master_files::master_target(&dir, &layout_input(id), tag.as_deref(), &ext)
                    .unwrap_or_else(|| flat.clone());
                let placed = master_files::place_master(src, &target, hash)?;
                if placed.written {
                    written = Some(placed.path.clone());
                    if let (Some(album), Some(cover)) = (placed.path.parent(), cover)
                        && master_files::keep_cover(album, cover)
                    {
                        created_cover = Some(album.join(master_files::COVER_FILE));
                    }
                }
                file_path = Some(placed.path.to_string_lossy().into_owned());
                placed.path
            }
        }
    };
    if let Err(e) = fsutil::create_dir_all(&dir) {
        rollback_new(&written, &created_cover, wrote_cue, wrote_sidecar);
        return Err(e);
    }
    // Merge all track IDs referencing this master hash (both disc images and
    // duplicate non-image tracks sharing identical lossless content).
    let mut merged_ids: Vec<TrackId> = sidecar_before
        .as_deref()
        .and_then(|b| serde_json::from_slice::<SidecarTracks>(b).ok())
        .map(|s| std::iter::once(s.track_id).chain(s.track_ids).collect())
        .unwrap_or_default();
    merged_ids.push(track_id);
    merged_ids.sort();
    merged_ids.dedup();
    let (cue, track_ids) = match image {
        Some(i) => {
            if let Err(e) = cue_import::keep_sheet(&dir, &i.cue, hash) {
                rollback_new(&written, &created_cover, wrote_cue, wrote_sidecar);
                return Err(ImportError::Other(format!("the cue sheet {} is not kept with its image: {e}", i.cue.display())));
            }
            wrote_cue = true;
            (i.cue.file_name().map(|n| n.to_string_lossy().into_owned()), merged_ids)
        }
        None => (None, if merged_ids.len() > 1 { merged_ids } else { Vec::new() }),
    };
    let sidecar = MasterSidecar {
        track_id,
        track_ids,
        codec,
        file_hash: hash,
        size_bytes: size,
        origin: &a.origin,
        path: path.to_string_lossy().into_owned(),
        original_name: src
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        cue,
        quality_score: a.score,
    };
    // The sidecar is a second record beside the row: one that cannot be
    // written does not stop the master. It is written whole or not at all.
    let sidecar_bytes = match serde_json::to_vec_pretty(&sidecar) {
        Ok(json) => match master_files::write_whole(&sidecar_path, &json) {
            Ok(()) => {
                wrote_sidecar = true;
                Some(json)
            }
            Err(e) => {
                log::warn!("the sidecar {} is not written: {e}", sidecar_path.display());
                None
            }
        },
        Err(e) => {
            log::warn!("the sidecar {} is not written: {e}", sidecar_path.display());
            None
        }
    };
    let master = Master {
        track_id,
        codec: codec.clone(),
        file_hash: hash.to_owned(),
        size_bytes: size,
        origin: Some(a.origin.clone()),
        file_path,
        replicas: Vec::new(),
    };
    // Durably: the Inbox file goes right after, and a power cut must not
    // take the row back once it has gone.
    if let Err(e) = inner.library.put_master_durable(&master) {
        // Clean up the newly written master file, cover, cue sheet, and sidecar.
        rollback_new(&written, &created_cover, wrote_cue, wrote_sidecar);
        return Err(e.into());
    }
    if take
        && long_path(src).exists()
        && let Err(e) = fsutil::remove_file(src)
    {
        log::warn!("the master of {} is kept at {}, the Inbox file stays: {e}", src.display(), path.display());
    }
    Ok(Registered { master, written, sidecar: sidecar_bytes })
}

/// Summary of relocating lossless masters to a new directory/drive.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RelocateReport {
    /// Lossless audio files copied, verified by BLAKE3 hash, and removed from `old_dir`.
    pub audio_moved: usize,
    /// Sidecar `.json` files moved and updated to point to `new_dir`.
    pub sidecars_moved: usize,
    /// Total audio bytes transferred and verified.
    pub bytes_moved: u64,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct OwnedMasterSidecar {
    track_id: TrackId,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    track_ids: Vec<TrackId>,
    codec: Codec,
    file_hash: String,
    size_bytes: u64,
    origin: SourceOrigin,
    path: String,
    original_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cue: Option<String>,
    quality_score: i32,
}

/// Resolves `path` to a canonical path even when its trailing components do
/// not exist yet (by canonicalizing the deepest existing ancestor and
/// appending the remaining lexical components).
fn canonical_prefix(path: &Path) -> Option<PathBuf> {
    let mut cur = path;
    let mut tail = Vec::new();
    loop {
        if long_path(cur).exists() {
            let mut base = std::fs::canonicalize(long_path(cur)).ok()?;
            for part in tail.into_iter().rev() {
                base.push(part);
            }
            return Some(base);
        }
        let name = cur.file_name()?.to_os_string();
        tail.push(name);
        cur = cur.parent()?;
    }
}

/// Ensures `dst` does not already contain a different file before copying `src`.
fn ensure_no_clobber(src: &Path, dst: &Path, expected_hash: Option<&str>) -> Result<()> {
    if !long_path(dst).exists() {
        return Ok(());
    }
    let expected_size = fsutil::file_size(src)?;
    let expected = match expected_hash {
        Some(h) if !h.is_empty() => h.to_ascii_lowercase(),
        _ => fsutil::hash_file(src)?,
    };
    if fsutil::file_size(dst).ok() == Some(expected_size)
        && fsutil::hash_file(dst).ok().as_deref() == Some(expected.as_str())
    {
        return Ok(());
    }
    Err(ImportError::io(
        dst,
        std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "destination already contains a different file",
        ),
    ))
}

/// Safely migrates all lossless master files (both flat `{file_hash}.<ext>`
/// masters and named album-folder masters like `Artist/Year - Album/file.flac`),
/// album covers, `.cue` sheets, and `.json` sidecars from `old_dir` to `new_dir`:
/// 1. Rejects overlapping directories and probes `new_dir` for write access.
/// 2. Copies each file preserving relative hierarchy to a `.nikgob-part`
///    temporary file in `new_dir`, flushes to disk (`sync_all`), verifies its
///    byte size and BLAKE3 hash (for audio masters), and renames into place
///    without clobbering differing existing files.
/// 3. Moves and updates `.json` sidecars and atomically rewrites both
///    `master.file_path` and `master.origin_path` in the library database
///    before removing originals in `old_dir`.
/// 4. Prunes empty subdirectories and removes `old_dir` if it becomes empty.
pub fn relocate_masters<F>(
    lib: &Library,
    old_dir: &Path,
    new_dir: &Path,
    mut on_progress: F,
) -> Result<RelocateReport>
where
    F: FnMut(usize, usize, &Path),
{
    let _writes = master_writes();
    if old_dir == new_dir {
        fsutil::create_dir_all(new_dir)?;
        return Ok(RelocateReport::default());
    }
    if long_path(old_dir).exists()
        && let (Some(a), Some(b)) = (canonical_prefix(old_dir), canonical_prefix(new_dir))
    {
        if a == b {
            return Ok(RelocateReport::default());
        }
        if b.starts_with(&a) || a.starts_with(&b) {
            return Err(ImportError::Other(
                "old and new masters directories must not overlap".into(),
            ));
        }
    }

    fsutil::create_dir_all(new_dir)?;
    let probe = new_dir.join(".nikgob-write-probe");
    std::fs::write(long_path(&probe), b"ok").map_err(fsutil::io_err(&probe))?;
    fsutil::remove_file(&probe)?;

    if !long_path(old_dir).exists() {
        return Ok(RelocateReport::default());
    }

    let mut audio_files = Vec::new();
    let mut aux_files = Vec::new();
    let mut sidecar_files = Vec::new();
    let mut subdirs = Vec::new();
    walk_relocate(
        old_dir,
        old_dir,
        &mut audio_files,
        &mut aux_files,
        &mut sidecar_files,
        &mut subdirs,
    )?;
    audio_files.sort();
    aux_files.sort();
    sidecar_files.sort();

    // Index expected hashes by absolute path from top-level sidecars so named
    // album-folder masters are verified against their recorded BLAKE3 hashes.
    let mut path_hashes: HashMap<PathBuf, String> = HashMap::new();
    for sc_path in &sidecar_files {
        if let Ok(raw) = std::fs::read(long_path(sc_path))
            && let Ok(sc) = serde_json::from_slice::<OwnedMasterSidecar>(&raw)
            && !sc.file_hash.is_empty()
        {
            let p = PathBuf::from(&sc.path);
            path_hashes.insert(p.clone(), sc.file_hash.clone());
            if let Ok(canon) = std::fs::canonicalize(long_path(&p)) {
                path_hashes.insert(canon, sc.file_hash);
            }
        }
    }

    let mut report = RelocateReport::default();
    let mut sources_to_remove: Vec<PathBuf> = Vec::new();
    let total = audio_files.len();

    for (idx, src) in audio_files.iter().enumerate() {
        on_progress(idx, total, src);
        let size = fsutil::file_size(src)?;
        let expected_hash = if fsutil::is_cue_file(src) {
            // A kept cue sheet is named by its image's hash, not its own.
            None
        } else {
            let by_path = path_hashes.get(src).cloned().or_else(|| {
                std::fs::canonicalize(long_path(src))
                    .ok()
                    .and_then(|c| path_hashes.get(&c).cloned())
            });
            by_path.or_else(|| {
                if src.parent() != Some(old_dir) {
                    return None;
                }
                let stem = src.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
                let sidecar_path = old_dir.join(format!("{stem}.json"));
                std::fs::read(long_path(&sidecar_path))
                    .ok()
                    .and_then(|b| serde_json::from_slice::<OwnedMasterSidecar>(&b).ok())
                    .map(|s| s.file_hash)
                    .or_else(|| {
                        (stem.len() == 64 && stem.bytes().all(|b| b.is_ascii_hexdigit()))
                            .then(|| stem.to_ascii_lowercase())
                    })
            })
        };

        let rel = src
            .strip_prefix(old_dir)
            .map_err(|_| ImportError::Other(format!("{} is outside {}", src.display(), old_dir.display())))?;
        let dst = new_dir.join(rel);
        if let Some(parent) = dst.parent() {
            fsutil::create_dir_all(parent)?;
        }
        ensure_no_clobber(src, &dst, expected_hash.as_deref())?;
        fsutil::copy_file_verified(src, &dst, expected_hash.as_deref())?;
        sources_to_remove.push(src.clone());
        report.audio_moved += 1;
        report.bytes_moved += size;
    }

    for src in &aux_files {
        let rel = src
            .strip_prefix(old_dir)
            .map_err(|_| ImportError::Other(format!("{} is outside {}", src.display(), old_dir.display())))?;
        let dst = new_dir.join(rel);
        if let Some(parent) = dst.parent() {
            fsutil::create_dir_all(parent)?;
        }
        ensure_no_clobber(src, &dst, None)?;
        fsutil::copy_file_verified(src, &dst, None)?;
        sources_to_remove.push(src.clone());
    }

    for src_json in &sidecar_files {
        let file_name = src_json.file_name().unwrap();
        let dst_json = new_dir.join(file_name);
        let raw = std::fs::read(long_path(src_json)).map_err(fsutil::io_err(src_json))?;
        let out_bytes = match serde_json::from_slice::<OwnedMasterSidecar>(&raw) {
            Ok(mut sc) => {
                let p = Path::new(&sc.path);
                if let Ok(rel) = p.strip_prefix(old_dir) {
                    sc.path = new_dir.join(rel).to_string_lossy().into_owned();
                }
                serde_json::to_vec_pretty(&sc).unwrap_or(raw)
            }
            Err(_) => raw,
        };
        let tmp = dst_json.with_file_name(format!(
            ".{}.nikgob-part",
            file_name.to_string_lossy()
        ));
        {
            use std::io::Write;
            let mut f = std::fs::File::create(long_path(&tmp)).map_err(fsutil::io_err(&tmp))?;
            f.write_all(&out_bytes).map_err(fsutil::io_err(&tmp))?;
            f.sync_all().map_err(fsutil::io_err(&tmp))?;
        }
        let verified_size = fsutil::file_size(&tmp)?;
        if verified_size != out_bytes.len() as u64 {
            let _ = fsutil::remove_file(&tmp);
            return Err(ImportError::SidecarVerificationFailed { path: dst_json });
        }
        std::fs::rename(long_path(&tmp), long_path(&dst_json)).map_err(|e| {
            let _ = fsutil::remove_file(&tmp);
            ImportError::io(&dst_json, e)
        })?;
        sources_to_remove.push(src_json.clone());
        report.sidecars_moved += 1;
    }

    // Update DB paths before removing source files so a mid-transfer or DB
    // failure never leaves originals deleted while DB still points at `old_dir`.
    lib.relocate_master_paths(old_dir, new_dir)?;
    for src in &sources_to_remove {
        let _ = fsutil::remove_file(src);
    }

    // Prune empty album subdirectories bottom-up, then remove `old_dir` if empty.
    subdirs.sort_by(|a, b| b.components().count().cmp(&a.components().count()).then_with(|| b.cmp(a)));
    for dir in subdirs {
        let _ = std::fs::remove_dir(long_path(&dir));
    }
    if let Ok(mut rd) = std::fs::read_dir(long_path(old_dir))
        && rd.next().is_none()
    {
        let _ = std::fs::remove_dir(long_path(old_dir));
    }

    Ok(report)
}

fn walk_relocate(
    root: &Path,
    dir: &Path,
    audio_files: &mut Vec<PathBuf>,
    aux_files: &mut Vec<PathBuf>,
    sidecar_files: &mut Vec<PathBuf>,
    subdirs: &mut Vec<PathBuf>,
) -> Result<()> {
    let rd = std::fs::read_dir(long_path(dir)).map_err(fsutil::io_err(dir))?;
    for entry in rd.flatten() {
        let path = dir.join(entry.file_name());
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            if name.ends_with(".nikgob-part") || name.ends_with(".nikgob-write-probe") {
                let _ = fsutil::remove_file(&path);
            }
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(long_path(&path)) else {
            continue;
        };
        if meta.is_dir() {
            subdirs.push(path.clone());
            walk_relocate(root, &path, audio_files, aux_files, sidecar_files, subdirs)?;
            continue;
        }
        if !meta.is_file() {
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        if dir == root && ext == "json" {
            sidecar_files.push(path);
        } else if fsutil::is_audio_file(&path)
            || fsutil::is_cue_file(&path)
            || cue_import::IMAGE_EXTENSIONS.contains(&ext.as_str())
        {
            audio_files.push(path);
        } else if dir != root {
            // Preserve album cover artwork (`cover.jpg`) and any auxiliary files inside album folders.
            aux_files.push(path);
        }
    }
    Ok(())
}

#[cfg(test)]
mod relocate_safety_tests {
    use super::*;

    #[test]
    fn relocate_masters_rejects_overlapping_dirs_and_never_clobbers_existing_files() {
        let dir = tempfile::tempdir().unwrap();
        let lib = Library::open_in_memory().unwrap();
        let old_dir = dir.path().join("masters");
        std::fs::create_dir_all(&old_dir).unwrap();
        let src_file = old_dir.join("track.flac");
        std::fs::write(&src_file, b"original-flac").unwrap();

        // Nested child destination must be rejected BEFORE creating it.
        let nested = old_dir.join("sub");
        assert!(relocate_masters(&lib, &old_dir, &nested, |_, _, _| {}).is_err());
        assert!(!nested.exists(), "nested target dir must not be created");
        assert_eq!(std::fs::read(&src_file).unwrap(), b"original-flac");

        // Parent destination must also be rejected.
        assert!(relocate_masters(&lib, &old_dir, dir.path(), |_, _, _| {}).is_err());

        // Pre-existing differing file at destination must not be clobbered, and source stays intact.
        let new_dir = dir.path().join("masters_new");
        std::fs::create_dir_all(&new_dir).unwrap();
        let dst_file = new_dir.join("track.flac");
        std::fs::write(&dst_file, b"different-existing-file").unwrap();
        assert!(relocate_masters(&lib, &old_dir, &new_dir, |_, _, _| {}).is_err());
        assert_eq!(std::fs::read(&dst_file).unwrap(), b"different-existing-file");
        assert_eq!(std::fs::read(&src_file).unwrap(), b"original-flac");
    }
}
