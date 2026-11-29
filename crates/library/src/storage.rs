//! How much the library's own files take («Загрузки»' header).

use crate::db::Library;
use crate::error::Result;

/// The library's files as the database knows them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocalFileSizes {
    /// The bytes of the files whose size is recorded.
    pub known: u64,
    /// The locators of those without one (to be looked at on disk).
    pub unknown: Vec<String>,
    /// The absolute locators (files that may be on other disks than the
    /// library's).
    pub absolute: Vec<String>,
    /// Live local lossless track files (FLAC/ALAC/WAV/AIFF/APE/WavPack).
    pub lossless_tracks: u32,
    /// Recorded bytes of those lossless track files.
    pub lossless_known: u64,
    /// Locators of lossless track files whose size was not recorded yet.
    pub lossless_unknown: Vec<String>,
}

const LOSSLESS_SQL: &str = "lower(codec) IN ('flac', 'alac', 'wav', 'aiff', 'ape', 'wavpack')";

impl Library {
    /// The library's own audio files (not in the Trash, not missing): the
    /// sizes recorded at import summed, and the files without one.
    pub fn local_file_sizes(&self) -> Result<LocalFileSizes> {
        self.read(|c| {
            let known: i64 = c.query_row(
                "SELECT coalesce(sum(size_bytes), 0) FROM source
                 WHERE kind = 'local_file' AND trashed_at IS NULL AND available = 1 AND size_bytes IS NOT NULL",
                [],
                |r| r.get(0),
            )?;
            let mut stmt = c.prepare(
                "SELECT locator FROM source
                 WHERE kind = 'local_file' AND trashed_at IS NULL AND available = 1 AND size_bytes IS NULL",
            )?;
            let unknown = stmt.query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
            let mut stmt = c.prepare(
                "SELECT locator FROM source
                 WHERE kind = 'local_file' AND trashed_at IS NULL AND available = 1
                   AND (substr(locator, 1, 1) IN ('/', '\\') OR substr(locator, 2, 1) = ':')",
            )?;
            let absolute = stmt.query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
            let (lossless_tracks, lossless_known): (i64, i64) = c.query_row(
                &format!(
                    "SELECT count(*), coalesce(sum(coalesce(size_bytes, 0)), 0) FROM source
                     WHERE kind = 'local_file' AND trashed_at IS NULL AND available = 1 AND {LOSSLESS_SQL}"
                ),
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let mut stmt = c.prepare(&format!(
                "SELECT locator FROM source
                 WHERE kind = 'local_file' AND trashed_at IS NULL AND available = 1
                   AND size_bytes IS NULL AND {LOSSLESS_SQL}"
            ))?;
            let lossless_unknown = stmt.query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(LocalFileSizes {
                known: u64::try_from(known).unwrap_or(0),
                unknown,
                absolute,
                lossless_tracks: u32::try_from(lossless_tracks).unwrap_or(0),
                lossless_known: u64::try_from(lossless_known).unwrap_or(0),
                lossless_unknown,
            })
        })
    }

    /// Removes all local `master` rows and this device's own `replica` rows
    /// (neither table syncs to other devices, so remote masters are unaffected).
    pub fn clear_local_masters(&self) -> Result<usize> {
        let me = self.device_id().0;
        self.write(|tx| {
            let n = tx.execute("DELETE FROM master", [])?;
            tx.execute("DELETE FROM replica WHERE node_id = ?1", [&me])?;
            Ok(n)
        })
    }
}

#[cfg(test)]
mod tests {
    use nikgob_core::model::{Artist, ArtistCredit, Codec, Source, SourceKind, Track};

    use crate::Library;

    #[test]
    fn sizes_of_the_library_files_skip_the_trash_and_streams() {
        let lib = Library::open_in_memory().unwrap();
        let a = lib.upsert_artist(&Artist::new("A")).unwrap();
        let credit = ArtistCredit::single(a.name.clone(), Some(a.id));
        let source = |title: &str, kind: SourceKind, locator: &str, size: Option<u64>| {
            let t = lib.upsert_track(&Track::new(title, credit.clone())).unwrap();
            let mut s = Source::new(t.id, kind, locator, Codec::Flac);
            s.size_bytes = size;
            lib.add_source(&s).unwrap()
        };
        source("1", SourceKind::LocalFile, "a/1.flac", Some(1_000));
        source("2", SourceKind::LocalFile, "a/2.flac", Some(2_500));
        source("3", SourceKind::LocalFile, "a/3.flac", None);
        source("4", SourceKind::Youtube, "vid", Some(9_999));
        source("7", SourceKind::LocalFile, "E:\\Music\\7.flac", Some(10));
        source("8", SourceKind::LocalFile, "/mnt/data/8.flac", Some(20));
        let gone = source("5", SourceKind::LocalFile, "a/5.flac", Some(7_000));
        lib.trash_source(gone.id, Some("Trash/5.flac")).unwrap();
        let missing = source("6", SourceKind::LocalFile, "a/6.flac", Some(4_000));
        lib.set_source_available(missing.id, false).unwrap();
        let sizes = lib.local_file_sizes().unwrap();
        assert_eq!(sizes.known, 3_530);
        assert_eq!(sizes.unknown, vec!["a/3.flac".to_owned()]);
        let mut absolute = sizes.absolute.clone();
        absolute.sort();
        assert_eq!(absolute, ["/mnt/data/8.flac", "E:\\Music\\7.flac"]);
        assert_eq!(sizes.lossless_tracks, 5);
        assert_eq!(sizes.lossless_known, 3_530);
        assert_eq!(sizes.lossless_unknown, vec!["a/3.flac".to_owned()]);
    }

    #[test]
    fn replacing_local_lossless_source_updates_sizes_and_keeps_track_active() {
        let lib = Library::open_in_memory().unwrap();
        let a = lib.upsert_artist(&Artist::new("A")).unwrap();
        let credit = ArtistCredit::single(a.name.clone(), Some(a.id));
        let t = lib.upsert_track(&Track::new("Song", credit)).unwrap();
        let mut flac = Source::new(t.id, SourceKind::LocalFile, "a/song.flac", Codec::Flac);
        flac.size_bytes = Some(25_000);
        let old = lib.add_source(&flac).unwrap();
        assert_eq!(lib.local_lossless_sources().unwrap().len(), 1);

        let mut opus = Source::new(t.id, SourceKind::LocalFile, "a/song.opus", Codec::Opus);
        opus.size_bytes = Some(3_000);
        lib.replace_local_source(old.id, t.id, Some(&opus)).unwrap();

        assert!(lib.local_lossless_sources().unwrap().is_empty());
        let sizes = lib.local_file_sizes().unwrap();
        assert_eq!(sizes.lossless_tracks, 0);
        assert_eq!(sizes.known, 3_000);
        let active = lib.sources_of_track(t.id).unwrap();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].codec, Codec::Opus);
        assert!(active[0].is_active);
    }
}
