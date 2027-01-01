//! Artist photo cache: where the downloaded picture lives, or that there is none.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use nikgob_core::model::{ArtistId, ReleaseId, UnixMs};
use rusqlite::{OptionalExtension, params};

use crate::db::Library;
use crate::error::Result;
use crate::util::{get_id, now_ms};

/// `artist_photo.source` of a lookup that found a photo it could not prove
/// this artist's.
const UNVERIFIED: &str = "unverified";
/// `artist_photo.source` of a lookup the source could not answer for now
/// (a 404, out of time): asked again after [`later_wait`].
const LATER: &str = "later";
/// `artist_photo.source` of a miss recorded after trying all known aliases
/// and Latin names of the artist (distinguished from legacy primary-name
/// `'deezer'` misses so those retry once aliases are known).
const MISS_WITH_ALIASES: &str = "deezer+alias";
const DAY_MS: UnixMs = 86_400_000;

/// How long a lookup recorded [`LATER`] `tries` times in a row waits: a
/// day, then two, four, eight, sixteen (a miss's own retry comes first).
fn later_wait(tries: i64) -> UnixMs {
    DAY_MS << (tries - 1).clamp(0, 4)
}

impl Library {
    /// The stored photo path of an artist (`None` = unknown or looked up without luck).
    pub fn artist_photo(&self, artist: ArtistId) -> Result<Option<String>> {
        self.read(|c| {
            Ok(c.query_row(
                "SELECT path FROM artist_photo WHERE artist_id = ?1",
                [artist.to_string()],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten())
        })
    }

    /// The raw cache row: `(path, fetched_at)`; a `None` path is a recorded miss.
    pub fn artist_photo_lookup(&self, artist: ArtistId) -> Result<Option<(Option<String>, UnixMs)>> {
        self.read(|c| {
            Ok(c.query_row(
                "SELECT path, fetched_at FROM artist_photo WHERE artist_id = ?1",
                [artist.to_string()],
                |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, UnixMs>(1)?)),
            )
            .optional()?)
        })
    }

    /// The artist's photo is to be looked up: never tried, a miss older than
    /// `retry_before`, an unverified one older than `unverified_before`, or
    /// one asked again later whose wait is over (see
    /// [`Library::artists_needing_photo`]). Never for a role.
    pub fn artist_photo_due(&self, artist: ArtistId, retry_before: UnixMs, unverified_before: UnixMs) -> Result<bool> {
        self.read(|c| {
            let role: bool = c.query_row(
                "SELECT EXISTS(SELECT 1 FROM artist_latin WHERE artist_id = ?1 AND character = 1)",
                [artist.to_string()],
                |r| r.get(0),
            )?;
            if role {
                return Ok(false);
            }
            let row = c
                .query_row(
                    "SELECT path IS NULL AND photo_locked = 0, fetched_at, source, tries FROM artist_photo WHERE artist_id = ?1",
                    [artist.to_string()],
                    |r| Ok((r.get::<_, bool>(0)?, r.get::<_, UnixMs>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?)),
                )
                .optional()?;
            Ok(match row {
                None => true,
                Some((open, at, source, tries)) => {
                    if !open {
                        false
                    } else if at < retry_before
                        || (source == UNVERIFIED && at < unverified_before)
                        || (source == LATER && at < now_ms() - later_wait(tries))
                    {
                        true
                    } else {
                        let id = artist.to_string();
                        // Retry cached misses once a newer verified Latin name or Wikidata
                        // identity arrives, or when a legacy `'deezer'` miss has untried
                        // alias / sort-name candidates.
                        let newer_identity: bool = c.query_row(
                            "SELECT EXISTS(
                                SELECT 1 FROM artist_latin l
                                 WHERE l.artist_id = ?1 AND l.character = 0
                                   AND ((l.name IS NOT NULL AND trim(l.name) != '' AND l.source != 'romaji')
                                        OR l.wikidata IS NOT NULL)
                                   AND max(l.identified_at, l.fetched_at) > ?2
                             )",
                            params![&id, at],
                            |r| r.get(0),
                        )?;
                        if newer_identity {
                            true
                        } else if source == "deezer" {
                            c.query_row(
                                "SELECT EXISTS(
                                    SELECT 1 FROM artist a
                                     WHERE a.id = ?1
                                       AND (
                                           EXISTS (
                                               SELECT 1 FROM artist_latin l
                                                WHERE l.artist_id = a.id AND l.character = 0
                                                  AND l.name IS NOT NULL AND trim(l.name) != '' AND l.source != 'romaji'
                                                  AND lower(trim(l.name)) != lower(trim(a.name))
                                           )
                                           OR EXISTS (
                                               SELECT 1 FROM artist_alias al
                                                WHERE al.artist_id = a.id AND al.source != 'reading'
                                                  AND trim(al.name) != ''
                                                  AND lower(trim(al.name)) != lower(trim(a.name))
                                           )
                                           OR (coalesce(trim(a.sort_name), '') != ''
                                               AND lower(trim(a.sort_name)) != lower(trim(a.name)))
                                       )
                                 )",
                                [&id],
                                |r| r.get(0),
                            )?
                        } else {
                            false
                        }
                    }
                }
            })
        })
    }

    /// Every artist that has a photo.
    pub fn artist_photos(&self) -> Result<HashMap<ArtistId, String>> {
        self.read(|c| {
            let mut stmt =
                c.prepare_cached("SELECT artist_id, path FROM artist_photo WHERE path IS NOT NULL")?;
            let rows = stmt.query_map([], |r| {
                Ok((get_id::<ArtistId>(r, 0)?, r.get::<_, String>(1)?))
            })?;
            Ok(rows.collect::<rusqlite::Result<HashMap<_, _>>>()?)
        })
    }

    /// Fallback release cover (`(release_id, cover_ref)`) for artists that have
    /// no dedicated portrait photo yet, preferring releases credited directly
    /// to the artist (newest first) and then releases containing their tracks.
    pub fn artist_fallback_covers(&self) -> Result<HashMap<ArtistId, (ReleaseId, String)>> {
        self.read(|c| {
            let mut map: HashMap<ArtistId, (ReleaseId, String)> = HashMap::new();
            let mut stmt = c.prepare_cached(
                "SELECT ra.artist_id, r.id, r.cover_ref
                 FROM release_artist ra
                 JOIN release r ON r.id = ra.release_id
                 WHERE r.cover_ref IS NOT NULL AND r.cover_ref != ''
                 ORDER BY r.added_at DESC",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((get_id::<ArtistId>(r, 0)?, get_id::<ReleaseId>(r, 1)?, r.get::<_, String>(2)?))
            })?;
            for row in rows {
                let (aid, rid, cover) = row?;
                map.entry(aid).or_insert((rid, cover));
            }
            let mut stmt2 = c.prepare_cached(
                "SELECT ta.artist_id, r.id, r.cover_ref
                 FROM track_artist ta
                 JOIN track t ON t.id = ta.track_id
                 JOIN release r ON r.id = t.release_id
                 WHERE r.cover_ref IS NOT NULL AND r.cover_ref != ''
                 ORDER BY r.added_at DESC",
            )?;
            let rows2 = stmt2.query_map([], |r| {
                Ok((get_id::<ArtistId>(r, 0)?, get_id::<ReleaseId>(r, 1)?, r.get::<_, String>(2)?))
            })?;
            for row in rows2 {
                let (aid, rid, cover) = row?;
                map.entry(aid).or_insert((rid, cover));
            }
            Ok(map)
        })
    }

    /// The artists whose photo the user chose ([`Library::set_custom_artist_photo`]):
    /// the only photo a role shows.
    pub fn locked_artist_photos(&self) -> Result<std::collections::HashSet<ArtistId>> {
        self.read(|c| {
            let mut stmt = c.prepare_cached(
                "SELECT artist_id FROM artist_photo
                  WHERE photo_locked = 1
                    AND (path IS NOT NULL
                         OR EXISTS (SELECT 1 FROM picture p WHERE p.kind = 'artist' AND p.id = artist_photo.artist_id))",
            )?;
            let rows = stmt.query_map([], |r| get_id::<ArtistId>(r, 0))?;
            Ok(rows.collect::<rusqlite::Result<std::collections::HashSet<_>>>()?)
        })
    }

    /// Records the photo of an artist; `None` records "looked up, none found".
    /// A photo the user locked is never touched (see [`Library::set_custom_artist_photo`]).
    pub fn set_artist_photo(&self, artist: ArtistId, path: Option<&str>) -> Result<()> {
        self.set_artist_photo_from(artist, path, "deezer")
    }

    /// Records "looked up with all known aliases and Latin names, none found".
    /// Prevents legacy alias-recovery retries from looping until a newer
    /// identity arrives or the normal retry period expires.
    pub fn set_artist_photo_miss(&self, artist: ArtistId) -> Result<()> {
        self.set_artist_photo_from(artist, None, MISS_WITH_ALIASES)
    }

    /// [`Library::set_artist_photo`] of a photo from `source` (`deezer`,
    /// `youtube`, `spotify`, `wikimedia`).
    pub fn set_artist_photo_from(&self, artist: ArtistId, path: Option<&str>, source: &str) -> Result<()> {
        let aid = artist.to_string();
        self.write(|tx| {
            let changed = tx.execute(
                "INSERT INTO artist_photo(artist_id, path, source, fetched_at) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(artist_id) DO UPDATE SET path = excluded.path,
                    source = excluded.source, fetched_at = excluded.fetched_at
                 WHERE photo_locked = 0",
                params![&aid, path, source, now_ms()],
            )?;
            if changed > 0 && path.is_some() {
                crate::sync::invalidate_picture_src_in(tx, "artist", &aid)?;
            }
            Ok(())
        })
    }

    /// Records "a photo was there but could not be proved this artist's":
    /// not a miss for days, it is asked again by the next session
    /// ([`Library::artists_needing_photo`]'s `unverified_before`).
    pub fn set_artist_photo_unverified(&self, artist: ArtistId) -> Result<()> {
        self.write(|tx| {
            tx.execute(
                "INSERT INTO artist_photo(artist_id, path, source, fetched_at) VALUES (?1, NULL, ?2, ?3)
                 ON CONFLICT(artist_id) DO UPDATE SET path = NULL,
                    source = excluded.source, fetched_at = excluded.fetched_at
                 WHERE photo_locked = 0",
                params![artist.to_string(), UNVERIFIED, now_ms()],
            )?;
            Ok(())
        })
    }

    /// Records "the source could not answer for now" (a 404 in its lookup,
    /// a lookup out of time): asked again after a day, then after twice as
    /// long each time in a row, never later than a miss.
    pub fn set_artist_photo_later(&self, artist: ArtistId) -> Result<()> {
        self.write(|tx| {
            tx.execute(
                "INSERT INTO artist_photo(artist_id, path, source, fetched_at, tries) VALUES (?1, NULL, ?2, ?3, 1)
                 ON CONFLICT(artist_id) DO UPDATE SET path = NULL, source = excluded.source,
                    fetched_at = excluded.fetched_at,
                    tries = CASE WHEN artist_photo.source = excluded.source THEN artist_photo.tries + 1 ELSE 1 END
                 WHERE photo_locked = 0",
                params![artist.to_string(), LATER, now_ms()],
            )?;
            Ok(())
        })
    }

    /// Forgets the photos of `artists` (their files are gone): they are
    /// looked up again as if never tried. A photo the user locked stays.
    pub fn forget_artist_photos(&self, artists: &[ArtistId]) -> Result<usize> {
        if artists.is_empty() {
            return Ok(0);
        }
        self.write(|tx| {
            let mut n = 0;
            for a in artists {
                n += tx.execute(
                    "UPDATE artist_photo SET path = NULL, source = 'deezer', fetched_at = 0
                      WHERE artist_id = ?1 AND photo_locked = 0",
                    [a.to_string()],
                )?;
            }
            Ok(n)
        })
    }

    /// Whether the user chose this artist's photo by hand.
    pub fn artist_photo_locked(&self, artist: ArtistId) -> Result<bool> {
        self.read(|c| {
            Ok(c.query_row(
                "SELECT photo_locked FROM artist_photo WHERE artist_id = ?1",
                [artist.to_string()],
                |r| r.get::<_, bool>(0),
            )
            .optional()?
            .unwrap_or(false))
        })
    }

    /// Stores `bytes` (a JPEG or PNG) as `<dir>/<artist>-custom.<ext>`, makes it
    /// the artist's photo and locks it against background enrichment. Returns
    /// the path.
    pub fn set_custom_artist_photo(
        &self,
        artist: ArtistId,
        dir: &Path,
        bytes: &[u8],
    ) -> Result<PathBuf> {
        let ext = if bytes.starts_with(&[0x89, b'P', b'N', b'G']) { "png" } else { "jpg" };
        std::fs::create_dir_all(dir)?;
        let path = dir.join(format!("{artist}-custom.{ext}"));
        let tmp = path.with_extension("part");
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(&tmp, &path)?;
        let stored = path.display().to_string();
        let aid = artist.to_string();
        self.write(|tx| {
            tx.execute(
                "INSERT INTO artist_photo(artist_id, path, source, fetched_at, photo_locked)
                 VALUES (?1, ?2, 'custom', ?3, 1)
                 ON CONFLICT(artist_id) DO UPDATE SET path = excluded.path,
                    source = 'custom', fetched_at = excluded.fetched_at, photo_locked = 1",
                params![&aid, stored, now_ms()],
            )?;
            crate::sync::invalidate_picture_src_in(tx, "artist", &aid)?;
            Ok(())
        })?;
        Ok(path)
    }

    /// Drops the photo and its lock: the artist becomes "never tried" and the
    /// worker resolves a photo again. A custom file is deleted.
    pub fn clear_artist_photo(&self, artist: ArtistId) -> Result<()> {
        let aid = artist.to_string();
        let old = self.read(|c| {
            Ok(c.query_row(
                "SELECT path FROM artist_photo WHERE artist_id = ?1 AND source = 'custom'",
                [&aid],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten())
        })?;
        self.write(|tx| {
            tx.execute(
                "UPDATE artist_photo SET path = NULL, source = 'deezer', fetched_at = 0,
                        photo_locked = 0 WHERE artist_id = ?1",
                [&aid],
            )?;
            crate::sync::invalidate_picture_src_in(tx, "artist", &aid)?;
            tx.execute("DELETE FROM picture WHERE kind = 'artist' AND id = ?1", [&aid])?;
            Ok(())
        })?;
        if let Some(old) = old {
            let _ = std::fs::remove_file(old);
        }
        Ok(())
    }

    /// Artists with a local track or a library track (a stream one too) and
    /// no photo: never tried, a miss older than `retry_before`, an
    /// unverified one older than `unverified_before` (unix ms), or one asked
    /// again later whose wait is over ([`Library::set_artist_photo_later`]).
    /// Never-tried first, artists with files first, most tracks first. A compilation's
    /// «Various Artists» is nobody and has no photo to look up, a role (an
    /// anime character, [`Library::mark_voice_roles`]) no photo of its own.
    pub fn artists_needing_photo(
        &self,
        retry_before: UnixMs,
        unverified_before: UnixMs,
        limit: u32,
    ) -> Result<Vec<(ArtistId, String)>> {
        self.read(|c| {
            let mut stmt = c.prepare_cached(
                "SELECT a.id, a.name FROM artist a LEFT JOIN artist_photo p ON p.artist_id = a.id
                  WHERE EXISTS (SELECT 1 FROM track_artist ta JOIN track t ON t.id = ta.track_id
                                 WHERE ta.artist_id = a.id
                                   AND (t.has_local = 1 OR (t.in_library = 1 AND t.deleted_at IS NULL)))
                    AND NOT various_artists(a.name)
                    AND NOT EXISTS (SELECT 1 FROM artist_latin l WHERE l.artist_id = a.id AND l.character = 1)
                    AND (p.artist_id IS NULL
                         OR (p.path IS NULL AND p.photo_locked = 0
                             AND (p.fetched_at < ?1 OR (p.source = ?4 AND p.fetched_at < ?3)
                                  OR (p.source = ?5 AND p.fetched_at < ?6 - (?7 << min(max(p.tries - 1, 0), 4)))
                                  OR EXISTS (
                                      SELECT 1 FROM artist_latin l
                                       WHERE l.artist_id = a.id AND l.character = 0
                                         AND ((l.name IS NOT NULL AND trim(l.name) != '' AND l.source != 'romaji')
                                              OR l.wikidata IS NOT NULL)
                                         AND max(l.identified_at, l.fetched_at) > p.fetched_at
                                  )
                                  OR (p.source = 'deezer' AND (
                                      EXISTS (
                                          SELECT 1 FROM artist_latin l
                                           WHERE l.artist_id = a.id AND l.character = 0
                                             AND l.name IS NOT NULL AND trim(l.name) != '' AND l.source != 'romaji'
                                             AND lower(trim(l.name)) != lower(trim(a.name))
                                      )
                                      OR EXISTS (
                                          SELECT 1 FROM artist_alias al
                                           WHERE al.artist_id = a.id AND al.source != 'reading'
                                             AND trim(al.name) != ''
                                             AND lower(trim(al.name)) != lower(trim(a.name))
                                      )
                                      OR (coalesce(trim(a.sort_name), '') != ''
                                          AND lower(trim(a.sort_name)) != lower(trim(a.name)))
                                  )))))
                  ORDER BY p.fetched_at IS NOT NULL,
                           NOT EXISTS (SELECT 1 FROM track_artist ta JOIN track t ON t.id = ta.track_id
                                        WHERE ta.artist_id = a.id AND t.has_local = 1),
                           p.fetched_at,
                           (SELECT COUNT(*) FROM track_artist ta WHERE ta.artist_id = a.id) DESC,
                           a.seq
                  LIMIT ?2",
            )?;
            let rows = stmt.query_map(
                params![retry_before, limit, unverified_before, UNVERIFIED, LATER, now_ms(), DAY_MS],
                |r| Ok((get_id::<ArtistId>(r, 0)?, r.get::<_, String>(1)?)),
            )?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }
}

#[cfg(test)]
mod tests {
    use nikgob_core::model::{Artist, ArtistCredit, Codec, Source, SourceKind, Track};

    use super::*;

    fn artist_with_file(lib: &Library, name: &str, local: bool) -> Artist {
        let a = lib.upsert_artist(&Artist::new(name)).unwrap();
        let t = lib
            .upsert_track(&Track::new("t", ArtistCredit::single(name, Some(a.id))))
            .unwrap();
        if local {
            lib.add_source(
                &Source::new(t.id, SourceKind::LocalFile, format!("{name}.flac"), Codec::Flac)
                    .with_quality(false),
            )
            .unwrap();
        }
        a
    }

    #[test]
    fn photo_roundtrip_and_work_queue() {
        let lib = Library::open_in_memory().unwrap();
        let with = artist_with_file(&lib, "Кино", true);
        let missed = artist_with_file(&lib, "Nobody", true);
        let fresh = artist_with_file(&lib, "Земфира", true);
        // In the library without a file (a liked stream song): asked after
        // the artists with files.
        let remote = artist_with_file(&lib, "Remote", false);
        // A stream song outside the library: its artist is not asked.
        let heard = nikgob_core::streaming::FakeService::youtube().tracks()[4].clone();
        lib.upsert_stream_track(&heard).unwrap();
        // A compilation's artist line names nobody: never asked (Deezer
        // would give its generic picture).
        artist_with_file(&lib, "Various Artists", true);
        artist_with_file(&lib, "Разные исполнители", false);

        lib.set_artist_photo(with.id, Some("artists/kino.jpg")).unwrap();
        lib.set_artist_photo(missed.id, None).unwrap();
        assert_eq!(
            lib.artist_photo(with.id).unwrap().as_deref(),
            Some("artists/kino.jpg")
        );
        assert_eq!(lib.artist_photo(missed.id).unwrap(), None);
        let all = lib.artist_photos().unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[&with.id], "artists/kino.jpg");

        let week_ago = now_ms() - 7 * 86_400_000;
        let ids = |q: Vec<(ArtistId, String)>| q.into_iter().map(|(id, _)| id).collect::<Vec<_>>();
        assert_eq!(ids(lib.artists_needing_photo(week_ago, week_ago, 10).unwrap()), vec![fresh.id, remote.id]);
        // An old miss is retried after the untried ones.
        assert_eq!(
            ids(lib.artists_needing_photo(now_ms() + 1000, week_ago, 10).unwrap()),
            vec![fresh.id, remote.id, missed.id]
        );
    }

    #[test]
    fn an_unverified_photo_is_asked_again_by_the_next_session() {
        let lib = Library::open_in_memory().unwrap();
        let a = artist_with_file(&lib, "Aminé", true);
        let session = now_ms() - 1000;
        lib.set_artist_photo_unverified(a.id).unwrap();
        let week_ago = now_ms() - 7 * 86_400_000;
        // Not again in this session, nor as a miss of days.
        assert!(lib.artists_needing_photo(week_ago, session, 10).unwrap().is_empty());
        // The next session asks again.
        assert_eq!(lib.artists_needing_photo(week_ago, now_ms() + 1000, 10).unwrap().len(), 1);
        // A real miss after that waits its days, even for a new session.
        lib.set_artist_photo(a.id, None).unwrap();
        assert!(lib.artists_needing_photo(week_ago, now_ms() + 1000, 10).unwrap().is_empty());
    }

    #[test]
    fn a_role_gets_no_photo_lookups() {
        let lib = Library::open_in_memory().unwrap();
        let riko = artist_with_file(&lib, "リコ", true);
        let person = artist_with_file(&lib, "富田美憂", true);
        let found = crate::LatinFound { character: true, ..crate::LatinFound::default() };
        lib.set_artist_latin(riko.id, &found).unwrap();
        let week_ago = now_ms() - 7 * 86_400_000;
        let due: Vec<ArtistId> = lib.artists_needing_photo(week_ago, week_ago, 10).unwrap().into_iter().map(|(id, _)| id).collect();
        assert_eq!(due, vec![person.id]);
        assert!(!lib.artist_photo_due(riko.id, week_ago, week_ago).unwrap());
        assert!(lib.artist_photo_due(person.id, week_ago, week_ago).unwrap());
        // Another source is recorded as such.
        lib.set_artist_photo_from(person.id, Some("p.jpg"), "wikimedia").unwrap();
        assert_eq!(lib.artist_photo(person.id).unwrap().as_deref(), Some("p.jpg"));
    }

    #[test]
    fn a_photo_whose_file_is_gone_is_forgotten() {
        let lib = Library::open_in_memory().unwrap();
        let a = artist_with_file(&lib, "Кино", true);
        let b = artist_with_file(&lib, "Земфира", true);
        lib.set_artist_photo(a.id, Some("gone.jpg")).unwrap();
        let dir = tempfile::tempdir().unwrap();
        lib.set_custom_artist_photo(b.id, dir.path(), &[0xFF, 0xD8, 0xFF]).unwrap();
        assert_eq!(lib.forget_artist_photos(&[a.id, b.id]).unwrap(), 1, "a locked photo stays");
        assert_eq!(lib.artist_photo(a.id).unwrap(), None);
        let week_ago = now_ms() - 7 * 86_400_000;
        let due: Vec<ArtistId> = lib.artists_needing_photo(week_ago, week_ago, 10).unwrap().into_iter().map(|(id, _)| id).collect();
        assert_eq!(due, vec![a.id]);
    }

    #[test]
    fn locked_photo_survives_enrichment_and_clear_requeues() {
        let lib = Library::open_in_memory().unwrap();
        let a = artist_with_file(&lib, "Christopher Larkin", true);
        let dir = tempfile::tempdir().unwrap();
        let png = [0x89, b'P', b'N', b'G', 1, 2];
        let path = lib.set_custom_artist_photo(a.id, dir.path(), &png).unwrap();
        assert!(path.extension().is_some_and(|e| e == "png"));
        assert!(lib.artist_photo_locked(a.id).unwrap());

        // Enrichment can neither replace the photo nor record a miss over it.
        lib.set_artist_photo(a.id, Some("deezer.jpg")).unwrap();
        lib.set_artist_photo(a.id, None).unwrap();
        assert_eq!(lib.artist_photo(a.id).unwrap(), Some(path.display().to_string()));
        assert!(lib.artists_needing_photo(now_ms() + 1000, now_ms() + 1000, 10).unwrap().is_empty());

        lib.clear_artist_photo(a.id).unwrap();
        assert!(!path.exists());
        assert!(!lib.artist_photo_locked(a.id).unwrap());
        assert_eq!(lib.artist_photo(a.id).unwrap(), None);
        assert_eq!(lib.artists_needing_photo(now_ms() - 1000, now_ms() - 1000, 10).unwrap().len(), 1);
        lib.set_artist_photo(a.id, Some("deezer.jpg")).unwrap();
        assert_eq!(lib.artist_photo(a.id).unwrap().as_deref(), Some("deezer.jpg"));
    }

    #[test]
    fn migration_drops_unverified_photos_but_keeps_misses() {
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        for sql in &crate::migrations::MIGRATIONS[..2] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 2).unwrap();
        conn.execute(
            "INSERT INTO artist_photo(artist_id, path, fetched_at) VALUES ('a', 'x.jpg', 5), ('b', NULL, 7)",
            [],
        )
        .unwrap();
        crate::migrations::migrate(&mut conn).unwrap();
        let rows: Vec<(String, Option<String>, i64, bool)> = conn
            .prepare_cached("SELECT artist_id, path, fetched_at, photo_locked FROM artist_photo ORDER BY artist_id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(rows[0], ("a".into(), None, 0, false));
        // Still a miss; migration 32 makes it due again.
        assert_eq!(rows[1], ("b".into(), None, 0, false));
    }

    /// Migration 32: every miss of an older library is asked again at the
    /// next start; a photo, and a miss the user locked, stay as they are.
    #[test]
    fn migration_makes_old_misses_due_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.db");
        drop(Library::open(&path).unwrap());
        let recent = now_ms() - 86_400_000;
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            // Before migrations 34 and 35 (their triggers need the library's
            // functions), so they run again.
            crate::sync::rewind_before_mesh(&conn);
            conn.execute(
                "INSERT INTO artist_photo(artist_id, path, source, fetched_at, photo_locked) VALUES
                    ('a', 'a.jpg', 'deezer', ?1, 0), ('b', NULL, 'deezer', ?1, 0),
                    ('c', NULL, 'unverified', ?1, 0), ('d', NULL, 'custom', ?1, 1)",
                [recent],
            )
            .unwrap();
            // Migration 33 adds `tries` again.
            conn.execute_batch("ALTER TABLE artist_photo DROP COLUMN tries").unwrap();
            conn.pragma_update(None, "user_version", 31).unwrap();
        }
        let lib = Library::open(&path).unwrap();
        let rows: Vec<(String, i64)> = lib
            .read(|c| {
                let mut stmt = c.prepare("SELECT artist_id, fetched_at FROM artist_photo ORDER BY artist_id")?;
                let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
                Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .unwrap();
        assert_eq!(rows, vec![("a".into(), recent), ("b".into(), 0), ("c".into(), 0), ("d".into(), recent)]);
    }

    /// Migration 33: a channel banner stored as an artist's image goes, also
    /// from the front of two images (the other stays); a square Google
    /// image, a Deezer image and a file stay.
    #[test]
    fn migration_drops_stored_banners_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.db");
        let ids: Vec<ArtistId> = {
            let lib = Library::open(&path).unwrap();
            ["Banner", "Square", "File", "Deezer", "Two"]
                .iter()
                .map(|n| lib.upsert_artist(&nikgob_core::model::Artist::new(*n)).unwrap().id)
                .collect()
        };
        let images = [
            r#"["https://lh3.googleusercontent.com/b=w2880-h1200-p-l90-rj"]"#,
            r#"["https://lh3.googleusercontent.com/s=w544-h544-l90-rj"]"#,
            r#"["C:/Music/Artists/x.jpg"]"#,
            r#"["https://cdn-images.dzcdn.net/images/artist/a/1000x1000-000000-80-0-0.jpg"]"#,
            r#"["https://lh3.googleusercontent.com/b=w2880-h1200-p-l90-rj", "https://x.invalid/y.jpg"]"#,
        ];
        {
            let conn = rusqlite::Connection::open(&path).unwrap();
            crate::sync::rewind_before_mesh(&conn);
            for (id, json) in ids.iter().zip(images) {
                conn.execute("UPDATE artist SET images = ?2 WHERE id = ?1", params![id.to_string(), json]).unwrap();
            }
            conn.execute_batch("ALTER TABLE artist_photo DROP COLUMN tries").unwrap();
            conn.pragma_update(None, "user_version", 32).unwrap();
        }
        let lib = Library::open(&path).unwrap();
        let now: Vec<String> = ids
            .iter()
            .map(|id| {
                lib.read(|c| Ok(c.query_row("SELECT images FROM artist WHERE id = ?1", [id.to_string()], |r| r.get(0))?))
                    .unwrap()
            })
            .collect();
        assert_eq!(now[0], "[]");
        for i in 1..4 {
            assert_eq!(now[i], images[i]);
        }
        assert_eq!(now[4], r#"["https://x.invalid/y.jpg"]"#);
    }

    /// A lookup the source could not answer is not asked again by the next
    /// session: after a day, then two days the time after, never beyond a
    /// miss's own wait.
    #[test]
    fn a_later_lookup_waits_a_day_then_twice_as_long() {
        let lib = Library::open_in_memory().unwrap();
        let a = artist_with_file(&lib, "Noize MC", true);
        let retry = now_ms() - 14 * DAY_MS;
        let next_session = now_ms() + 1000;
        let due = |lib: &Library| {
            let queued = !lib.artists_needing_photo(retry, next_session, 10).unwrap().is_empty();
            let page = lib.artist_photo_due(a.id, retry, next_session).unwrap();
            assert_eq!(queued, page, "the queue and the artist page agree");
            queued
        };
        let ago = |lib: &Library, ms: UnixMs| {
            lib.write(|tx| {
                tx.execute("UPDATE artist_photo SET fetched_at = ?1", [now_ms() - ms])?;
                Ok(())
            })
            .unwrap();
        };
        lib.set_artist_photo_later(a.id).unwrap();
        assert!(!due(&lib), "not by the next session");
        ago(&lib, DAY_MS + 1000);
        assert!(due(&lib), "after a day");
        lib.set_artist_photo_later(a.id).unwrap();
        ago(&lib, DAY_MS + 1000);
        assert!(!due(&lib), "the second time waits two days");
        ago(&lib, 2 * DAY_MS + 1000);
        assert!(due(&lib));
        for _ in 0..10 {
            lib.set_artist_photo_later(a.id).unwrap();
        }
        ago(&lib, 14 * DAY_MS + 1000);
        assert!(due(&lib), "never beyond a miss's wait");
        // A real miss starts over: the next «later» waits a day again.
        lib.set_artist_photo(a.id, None).unwrap();
        lib.set_artist_photo_later(a.id).unwrap();
        ago(&lib, DAY_MS + 1000);
        assert!(due(&lib));
    }

    /// A miss with `fetched_at = 0` (what migration 32 leaves) is due for
    /// the queue and for an opened artist page alike.
    #[test]
    fn a_miss_of_time_zero_is_due() {
        let lib = Library::open_in_memory().unwrap();
        let a = artist_with_file(&lib, "Noize MC", true);
        lib.set_artist_photo(a.id, None).unwrap();
        let retry = now_ms() - 14 * 86_400_000;
        assert!(lib.artists_needing_photo(retry, now_ms() - 1000, 10).unwrap().is_empty());
        assert!(!lib.artist_photo_due(a.id, retry, now_ms() - 1000).unwrap());
        lib.write(|tx| {
            tx.execute("UPDATE artist_photo SET fetched_at = 0 WHERE path IS NULL AND photo_locked = 0", [])?;
            Ok(())
        })
        .unwrap();
        assert_eq!(lib.artists_needing_photo(retry, now_ms() - 1000, 10).unwrap().len(), 1);
        assert!(lib.artist_photo_due(a.id, retry, now_ms() - 1000).unwrap());
    }

    #[test]
    fn cached_miss_retries_when_latin_name_or_alias_becomes_available() {
        let lib = Library::open_in_memory().unwrap();
        let saso = artist_with_file(&lib, "佐宗綾子", true);
        let eguchi = artist_with_file(&lib, "江口孝宏", true);
        let kana_only = artist_with_file(&lib, "ふじさわ", true);
        let retry = now_ms() - 14 * DAY_MS;
        let session = now_ms() - 1000;

        // Record legacy misses (source = 'deezer') before aliases/Latin names exist.
        for a in [&saso, &eguchi, &kana_only] {
            lib.set_artist_photo(a.id, None).unwrap();
            assert!(!lib.artist_photo_due(a.id, retry, session).unwrap());
        }
        assert!(lib.artists_needing_photo(retry, session, 10).unwrap().is_empty());

        // A romaji guess alone does not invalidate a cached miss.
        lib.set_artist_latin(
            kana_only.id,
            &crate::LatinFound {
                name: Some("Fujisawa".into()),
                source: crate::ROMAJI.into(),
                complete: true,
                ..crate::LatinFound::default()
            },
        )
        .unwrap();
        assert!(!lib.artist_photo_due(kana_only.id, retry, session).unwrap());

        // A verified Latin name on a legacy miss makes the artist due again.
        lib.set_artist_latin(
            saso.id,
            &crate::LatinFound {
                name: Some("Ayako Saso".into()),
                source: "musicbrainz".into(),
                complete: true,
                ..crate::LatinFound::default()
            },
        )
        .unwrap();
        // A merged/known alias on a legacy miss also makes the artist due again.
        lib.write(|tx| crate::aliases::add_alias(tx, &eguchi.id.to_string(), "Takahiro Eguchi", "merged"))
            .unwrap();

        assert!(lib.artist_photo_due(saso.id, retry, session).unwrap());
        assert!(lib.artist_photo_due(eguchi.id, retry, session).unwrap());
        let queued: Vec<ArtistId> = lib
            .artists_needing_photo(retry, session, 10)
            .unwrap()
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert!(queued.contains(&saso.id));
        assert!(queued.contains(&eguchi.id));
        assert!(!queued.contains(&kana_only.id));

        // Recording a full alias-aware miss stops immediate retries (no retry loop).
        lib.set_artist_photo_miss(saso.id).unwrap();
        lib.set_artist_photo_miss(eguchi.id).unwrap();
        assert!(!lib.artist_photo_due(saso.id, retry, session).unwrap());
        assert!(!lib.artist_photo_due(eguchi.id, retry, session).unwrap());
        assert!(lib.artists_needing_photo(retry, session, 10).unwrap().is_empty());

        // When a newer verified Latin name arrives after a full miss, retry once.
        let earlier = now_ms() - 60_000;
        lib.write(|tx| {
            tx.execute(
                "UPDATE artist_photo SET fetched_at = ?1 WHERE artist_id = ?2",
                params![earlier, eguchi.id.to_string()],
            )?;
            Ok(())
        })
        .unwrap();
        lib.set_artist_latin(
            eguchi.id,
            &crate::LatinFound {
                name: Some("Takahiro Eguchi".into()),
                source: "musicbrainz".into(),
                complete: true,
                ..crate::LatinFound::default()
            },
        )
        .unwrap();
        assert!(lib.artist_photo_due(eguchi.id, retry, session).unwrap());
        let queued: Vec<ArtistId> = lib
            .artists_needing_photo(retry, session, 10)
            .unwrap()
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(queued, vec![eguchi.id]);
    }
}
