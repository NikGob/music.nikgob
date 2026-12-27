//! Manual tag edits (the tag editor): new values go into the file, the
//! library rows follow, and the file moves to where the library layout
//! says a file with these tags belongs. The track id stays the same.

use std::path::PathBuf;
use std::sync::PoisonError;

use nikgob_core::model::{ArtistId, Release, ReleaseId, Source, Track, TrackId};
use nikgob_library::Library;

use crate::error::{ImportError, Result};
use crate::fsutil;
use crate::identity::identity_from_tags;
use crate::importer::{Importer, layout_input, rel_to_library};
use crate::sanitize::long_path;
use crate::store::Store;
use crate::tags::{self, Field, TagSet};

/// Fields the editor can change; `None` leaves the value alone, an empty
/// string clears it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TagChanges {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub year: Option<Option<i32>>,
    pub track_no: Option<Option<u32>>,
    /// The album's track count.
    pub track_total: Option<Option<u32>>,
    pub disc_no: Option<Option<u32>>,
    pub genre: Option<String>,
    pub recording_mbid: Option<String>,
    pub release_mbid: Option<String>,
    /// The album the track stays on, whatever album the tags name (a
    /// file put back at its place on its album).
    pub release: Option<ReleaseId>,
    /// The album artist stays as it is even when the artist changes from
    /// the same name (a repair gives a soundtrack's track its composer
    /// back; the editor's renamed artist takes the album along).
    pub keep_album_artist: bool,
}

fn opt(s: String) -> Option<String> {
    let t = s.trim();
    (!t.is_empty()).then(|| t.to_owned())
}

impl TagChanges {
    fn apply(self, t: &mut TagSet) {
        if let Some(v) = self.title {
            t.title = opt(v);
        }
        if let Some(v) = self.artist {
            t.artist = opt(v);
            t.artists = t.artist.iter().cloned().collect();
        }
        if let Some(v) = self.album {
            t.album = opt(v);
        }
        if let Some(v) = self.album_artist {
            t.album_artist = opt(v);
        }
        if let Some(v) = self.year {
            t.year = v;
            t.date = v.map(|y| y.to_string());
        }
        if let Some(v) = self.track_no {
            t.track_no = v;
        }
        if let Some(v) = self.track_total {
            t.track_total = v;
        }
        if let Some(v) = self.disc_no {
            t.disc_no = v;
        }
        if let Some(v) = self.genre {
            t.genre = opt(v);
        }
        if let Some(v) = self.recording_mbid {
            t.recording_mbid = opt(v);
        }
        if let Some(v) = self.release_mbid {
            t.release_mbid = opt(v);
        }
    }
}

fn same_file(a: &std::path::Path, b: &std::path::Path) -> bool {
    match (std::fs::canonicalize(long_path(a)), std::fs::canonicalize(long_path(b))) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Fields that had a value before the edit and have none after it.
fn cleared_fields(before: &TagSet, after: &TagSet) -> Vec<Field> {
    let mut out = Vec::new();
    let mut check = |was: bool, is: bool, field: Field| {
        if was && !is {
            out.push(field);
        }
    };
    check(before.album.is_some(), after.album.is_some(), Field::Album);
    check(
        before.album_artist.is_some(),
        after.album_artist.is_some(),
        Field::AlbumArtist,
    );
    check(before.genre.is_some(), after.genre.is_some(), Field::Genre);
    check(
        before.year.is_some() || before.date.is_some(),
        after.year.is_some() || after.date.is_some(),
        Field::Date,
    );
    check(
        before.track_no.is_some(),
        after.track_no.is_some(),
        Field::TrackNumber,
    );
    check(
        before.disc_no.is_some(),
        after.disc_no.is_some(),
        Field::DiscNumber,
    );
    check(
        before.recording_mbid.is_some(),
        after.recording_mbid.is_some(),
        Field::RecordingMbid,
    );
    check(
        before.release_mbid.is_some(),
        after.release_mbid.is_some(),
        Field::ReleaseMbid,
    );
    out
}

impl Importer {
    /// Refuses a file that resolves outside the library and the masters
    /// folder: tags are written only to files the library owns.
    pub fn check_in_library(&self, path: &std::path::Path) -> Result<()> {
        let cfg = self.config();
        let masters = cfg.masters_dir();
        fsutil::check_inside(path, &[&cfg.library_dir, &masters])
    }

    /// Current tags of the track's active local file.
    pub fn read_track_tags(&self, track: TrackId) -> Result<(PathBuf, TagSet)> {
        let src = self
            .library()
            .active_source(track)?
            .filter(|s| s.kind.is_local())
            .ok_or_else(|| ImportError::Other("the track has no local file".into()))?;
        let path = crate::trash::resolve_locator(&self.config().library_dir, &src.locator);
        self.check_in_library(&path)?;
        let (set, _) = tags::read_tags(&path)?;
        Ok((path, set))
    }

    /// Writes `changes` into the file, updates the library and moves the
    /// file (with its `.lrc`) to its place under the new tags. Returns the
    /// new path.
    pub fn retag(&self, track: TrackId, changes: TagChanges) -> Result<PathBuf> {
        self.retag_with_db(
            track,
            changes,
            |lib, r| lib.upsert_release(r),
            |lib, s| lib.add_source(s),
            |lib, t| lib.upsert_track(t),
        )
    }

    fn retag_with_db<FR, FS, FT>(
        &self,
        track: TrackId,
        changes: TagChanges,
        upsert_release: FR,
        add_source: FS,
        upsert_track: FT,
    ) -> Result<PathBuf>
    where
        FR: FnOnce(&Library, &Release) -> nikgob_library::Result<Release>,
        FS: FnOnce(&Library, &Source) -> nikgob_library::Result<Source>,
        FT: FnOnce(&Library, &Track) -> nikgob_library::Result<Track>,
    {
        let lib = self.library().clone();
        let mut src = lib
            .active_source(track)?
            .filter(|s| s.kind.is_local())
            .ok_or_else(|| ImportError::Other("the track has no local file".into()))?;
        let old_src = src.clone();
        let path = crate::trash::resolve_locator(&self.config().library_dir, &src.locator);
        self.check_in_library(&path)?;
        let (mut set, _) = tags::read_tags(&path)?;
        let (old_artist, old_aa) = (set.artist.clone(), set.album_artist.clone());
        let before = set.clone();
        let keep_aa = changes.keep_album_artist;
        let stays_on = changes.release;
        changes.apply(&mut set);
        // The album artist follows a renamed artist when it was the same
        // person (or a placeholder) and the editor left it alone.
        let aa_untouched = set.album_artist == old_aa && !keep_aa;
        let aa_follows = old_aa.is_none()
            || old_aa == old_artist
            || old_aa.as_deref().is_some_and(|a| a.eq_ignore_ascii_case("Unknown Artist"));
        if aa_untouched && aa_follows && set.artist != old_artist {
            set.album_artist = set.artist.clone();
        }
        set.track_id = Some(track);
        let mut identity = identity_from_tags(&set, &path);
        identity.release_id = stays_on;

        let mut store = self
            .inner
            .store
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut row = lib
            .get_track(track)?
            .ok_or_else(|| ImportError::Other(format!("no track {track}")))?;
        let old_release = row.release_id.and_then(|r| lib.get_release(r).ok().flatten());
        let cover_ref = old_release.as_ref().and_then(|r| r.cover_ref.clone());

        let existing_release = store.find_release(&identity)?;
        let release_before = match existing_release {
            Some(rid) => lib.get_release(rid)?,
            None => None,
        };
        let release = store.ensure_release(&identity, cover_ref)?;
        let created_release = existing_release.is_none().then_some(release.id);
        let mut touched_artists: Vec<ArtistId> = release.artist_credit.artist_ids().collect();

        let rollback_db = |store: &mut Store, source_updated: bool, touched_artists: &[ArtistId]| {
            if source_updated
                && let Err(e) = lib.add_source(&old_src)
            {
                log::warn!("retag rollback: source {} stays at new path: {e}", old_src.id);
            }
            if let Some(rid) = created_release {
                if let Err(e) = lib.drop_empty_release(rid) {
                    log::warn!("retag rollback: empty release {rid} stays: {e}");
                }
            } else if let Some(rb) = &release_before
                && let Err(e) = lib.upsert_release(rb)
            {
                log::warn!("retag rollback: release {} is not as it was: {e}", rb.id);
            }
            for &aid in touched_artists {
                if let Err(e) = lib.drop_orphan_artist(aid) {
                    log::warn!("retag rollback: orphan artist {aid} stays: {e}");
                }
            }
            *store = Store::new(lib.clone());
        };

        let credit = match store.track_credit(&identity) {
            Ok(c) => c,
            Err(e) => {
                rollback_db(&mut store, false, &touched_artists);
                return Err(e);
            }
        };
        touched_artists.extend(credit.artist_ids());
        row.title = identity.title.clone();
        row.artist_credit = credit;
        row.release_id = Some(release.id);
        row.disc_no = identity.disc_no.max(1);
        row.track_no = identity.track_no;
        if identity.recording_mbid.is_some() {
            row.recording_mbid = identity.recording_mbid.clone();
        }

        // Determine destination path before touching files on disk.
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().into_owned())
            .unwrap_or_default();
        let layout = layout_input(&identity);
        let lib_dir = &self.config().library_dir;
        let desired = layout.target_path(lib_dir, &ext);
        let moving = fsutil::inside_roots(&path, &[lib_dir]) && desired != path;
        let target = if moving {
            // A change of letter case only names the same file on a
            // case-insensitive volume: rename it, do not dodge to "(2)".
            if same_file(&path, &desired) {
                desired
            } else {
                crate::sanitize::unique_path(&desired)
            }
        } else {
            path.clone()
        };

        let old_dir = path.parent().map(PathBuf::from).unwrap_or_default();
        let new_dir = target.parent().map(PathBuf::from).unwrap_or_default();
        let dir_changed = moving && new_dir != old_dir;
        if moving && let Err(e) = fsutil::create_dir_inside(&new_dir, lib_dir).map_err(|e| ImportError::io(&new_dir, e)) {
            rollback_db(&mut store, false, &touched_artists);
            return Err(e);
        }

        let temp_name = |kind: &str| {
            if ext.is_empty() {
                format!(".{}.nikgob-{kind}", TrackId::new())
            } else {
                format!(".{}.nikgob-{kind}.{ext}", TrackId::new())
            }
        };
        let staged = new_dir.join(temp_name("retag"));
        let backup = old_dir.join(temp_name("bak"));

        // Stage tag writes onto a temporary copy so tag failures never corrupt the live file.
        let stage_res = (|| -> Result<()> {
            fsutil::copy_file(&path, &staged)?;
            tags::write_tags(&staged, &set)?;
            // `write_tags` only sets values; a field the editor emptied has to be
            // deleted from the file too, or it comes back on the next read/rebuild.
            tags::remove_fields(&staged, &cleared_fields(&before, &set))?;
            Ok(())
        })();
        if let Err(e) = stage_res {
            let _ = fsutil::remove_file(&staged);
            if dir_changed {
                fsutil::prune_empty_dirs(&new_dir, lib_dir);
            }
            rollback_db(&mut store, false, &touched_artists);
            return Err(e);
        }

        // Move the original aside to a sibling backup first (also checks write/rename
        // access on Windows before any SQLite update), then swap `staged` into `target`.
        if let Err(e) = fsutil::move_file(&path, &backup) {
            let _ = fsutil::remove_file(&staged);
            if dir_changed {
                fsutil::prune_empty_dirs(&new_dir, lib_dir);
            }
            rollback_db(&mut store, false, &touched_artists);
            return Err(e);
        }
        if let Err(e) = fsutil::move_file(&staged, &target) {
            let _ = fsutil::move_file(&backup, &path);
            let _ = fsutil::remove_file(&staged);
            if dir_changed {
                fsutil::prune_empty_dirs(&new_dir, lib_dir);
            }
            rollback_db(&mut store, false, &touched_artists);
            return Err(e);
        }

        let mut moved_lrc: Option<(PathBuf, PathBuf)> = None;
        let mut copied_aux: Vec<PathBuf> = Vec::new();
        if moving {
            let old_lrc = path.with_extension("lrc");
            let new_lrc = target.with_extension("lrc");
            if old_lrc != new_lrc
                && fsutil::plain_file_inside(&old_lrc, lib_dir)
                && (!long_path(&new_lrc).exists() || same_file(&old_lrc, &new_lrc))
                && fsutil::move_file(&old_lrc, &new_lrc).is_ok()
            {
                moved_lrc = Some((old_lrc, new_lrc));
            }
            // The cover follows the first track that lands in a new folder.
            if dir_changed {
                for name in ["cover.jpg", "ambient.png"] {
                    let (from, to) = (old_dir.join(name), new_dir.join(name));
                    if long_path(&from).exists() && !long_path(&to).exists() && fsutil::copy_file(&from, &to).is_ok() {
                        copied_aux.push(to);
                    }
                }
            }
        }

        let mut source_updated = false;
        let db_res = (|| -> Result<()> {
            if moving {
                if dir_changed
                    && release.cover_ref.is_some()
                    && long_path(&new_dir.join("cover.jpg")).exists()
                {
                    let mut r = release.clone();
                    r.cover_ref = Some(rel_to_library(self.config(), &new_dir.join("cover.jpg")));
                    upsert_release(&lib, &r)?;
                }
                src.locator = target.to_string_lossy().into_owned();
                add_source(&lib, &src)?;
                source_updated = true;
            }
            upsert_track(&lib, &row)?;
            Ok(())
        })();

        if let Err(e) = db_res {
            let _ = fsutil::remove_file(&target);
            if let Err(restore_err) = fsutil::move_file(&backup, &path) {
                log::warn!("retag rollback: cannot restore {}: {restore_err}", path.display());
            }
            if let Some((old_lrc, new_lrc)) = moved_lrc
                && let Err(lrc_err) = fsutil::move_file(&new_lrc, &old_lrc)
            {
                log::warn!("retag rollback: cannot restore {}: {lrc_err}", old_lrc.display());
            }
            for aux in copied_aux {
                let _ = fsutil::remove_file(&aux);
            }
            if dir_changed {
                fsutil::prune_empty_dirs(&new_dir, lib_dir);
            }
            rollback_db(&mut store, source_updated, &touched_artists);
            return Err(e);
        }

        let _ = fsutil::remove_file(&backup);
        if dir_changed {
            fsutil::prune_empty_dirs(&old_dir, lib_dir);
        }
        Ok(target)
    }
}

#[cfg(test)]
mod tests {
    use nikgob_core::model::{ArtistCredit, Codec, SourceKind};

    use super::*;
    use crate::config::ImportConfig;
    use crate::encode::{EncodeOptions, Encoder as _, RopusEncoder};

    fn make_opus_track(
        dir: &std::path::Path,
        artist: &str,
        album: &str,
        title: &str,
    ) -> (Importer, Library, TrackId, PathBuf, PathBuf) {
        let cfg = ImportConfig::with_root(dir);
        for d in [&cfg.library_dir, &cfg.inbox_dir, &cfg.downloads_dir, &cfg.trash_dir] {
            std::fs::create_dir_all(d).unwrap();
        }
        let lib = Library::open_in_memory().unwrap();
        let importer = Importer::new(cfg.clone(), lib.clone(), None);

        let wav = dir.join("seed.wav");
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 44_100,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut w = hound::WavWriter::create(&wav, spec).unwrap();
        for i in 0..(44_100 / 4) {
            let t = i as f32 / 44_100.0;
            let s = ((2.0 * std::f32::consts::PI * 330.0 * t).sin() * 10_000.0) as i16;
            w.write_sample(s).unwrap();
            w.write_sample(s).unwrap();
        }
        w.finalize().unwrap();

        let album_dir = cfg.library_dir.join(artist).join(format!("2020 - {album}"));
        std::fs::create_dir_all(&album_dir).unwrap();
        let audio = album_dir.join(format!("01 - {title}.opus"));
        RopusEncoder
            .encode_to_opus(&wav, &audio, &EncodeOptions { bitrate_kbps: 128 })
            .unwrap();
        let lrc = audio.with_extension("lrc");
        std::fs::write(&lrc, b"[00:01]original lyrics").unwrap();
        std::fs::write(album_dir.join("cover.jpg"), b"jpeg-cover").unwrap();

        let artist_row = lib.upsert_artist(&nikgob_core::model::Artist::new(artist)).unwrap();
        let credit = ArtistCredit::single(artist, Some(artist_row.id));
        let mut rel = Release::new(album, credit.clone());
        rel.year = Some(2020);
        rel.cover_ref = Some(format!("{artist}/2020 - {album}/cover.jpg"));
        let rel = lib.upsert_release(&rel).unwrap();
        let mut t = Track::new(title, credit);
        t.release_id = Some(rel.id);
        t.disc_no = 1;
        t.track_no = 1;
        let t = lib.upsert_track(&t).unwrap();
        lib.add_source(&Source::new(
            t.id,
            SourceKind::LocalFile,
            audio.to_string_lossy(),
            Codec::Opus,
        ))
        .unwrap();

        let initial_tags = TagSet {
            title: Some(title.into()),
            artists: vec![artist.into()],
            artist: Some(artist.into()),
            album: Some(album.into()),
            album_artist: Some(artist.into()),
            track_no: Some(1),
            disc_no: Some(1),
            year: Some(2020),
            track_id: Some(t.id),
            ..TagSet::default()
        };
        tags::write_tags(&audio, &initial_tags).unwrap();
        (importer, lib, t.id, audio, lrc)
    }

    #[test]
    fn retag_rolls_back_audio_lrc_tags_and_db_when_add_source_or_upsert_track_fails() {
        let dir = tempfile::tempdir().unwrap();
        let (importer, lib, track_id, orig_audio, orig_lrc) =
            make_opus_track(dir.path(), "Old Artist", "Old Album", "Old Title");
        let orig_bytes = std::fs::read(&orig_audio).unwrap();
        let orig_release_id = lib.get_track(track_id).unwrap().unwrap().release_id.unwrap();

        let changes = TagChanges {
            artist: Some("New Artist".into()),
            album: Some("New Album".into()),
            title: Some("New Title".into()),
            ..Default::default()
        };

        // 1. Failure during `add_source` after moving audio/LRC to a new album directory.
        let err = importer.retag_with_db(
            track_id,
            changes.clone(),
            |l, r| l.upsert_release(r),
            |_l, _s| Err(nikgob_library::LibraryError::Invalid("injected add_source failure".into())),
            |l, t| l.upsert_track(t),
        );
        assert!(err.is_err());
        assert!(orig_audio.is_file(), "audio file moved back to original path");
        assert_eq!(std::fs::read(&orig_audio).unwrap(), orig_bytes, "original file bytes & tags restored");
        assert_eq!(std::fs::read(&orig_lrc).unwrap(), b"[00:01]original lyrics", "LRC moved back");
        assert!(
            !importer.config().library_dir.join("New Artist").exists(),
            "new folder and copied cover cleaned up"
        );
        assert_eq!(lib.active_source(track_id).unwrap().unwrap().locator, orig_audio.to_string_lossy());
        assert_eq!(lib.get_track(track_id).unwrap().unwrap().title, "Old Title");
        assert_eq!(lib.get_track(track_id).unwrap().unwrap().release_id, Some(orig_release_id));
        assert_eq!(lib.count_releases().unwrap(), 1, "orphan new release dropped");
        assert_eq!(lib.count_artists().unwrap(), 1, "orphan new artist dropped");

        // 2. Failure during `upsert_track` AFTER `add_source` already updated SQLite locator.
        let err = importer.retag_with_db(
            track_id,
            changes,
            |l, r| l.upsert_release(r),
            |l, s| l.add_source(s),
            |_l, _t| Err(nikgob_library::LibraryError::Invalid("injected upsert_track failure".into())),
        );
        assert!(err.is_err());
        assert!(orig_audio.is_file(), "audio restored after upsert_track failure");
        assert_eq!(std::fs::read(&orig_audio).unwrap(), orig_bytes, "original tags restored");
        assert_eq!(std::fs::read(&orig_lrc).unwrap(), b"[00:01]original lyrics");
        assert!(!importer.config().library_dir.join("New Artist").exists());
        assert_eq!(
            lib.active_source(track_id).unwrap().unwrap().locator,
            orig_audio.to_string_lossy(),
            "source locator rolled back to original path"
        );
        assert_eq!(lib.get_track(track_id).unwrap().unwrap().title, "Old Title");
        assert_eq!(lib.count_releases().unwrap(), 1);
        assert_eq!(lib.count_artists().unwrap(), 1);
    }
}
