//! What the bento's tiles read beyond the recommendations' tracks, each in
//! one pass: per track its duration, when
//! it was added, its release's year and title, its place on the album,
//! how much lyrics it has and whether it has a file; and the user's
//! playlists with their tracks.

use std::collections::{HashMap, HashSet};

use nikgob_core::model::{ArtistId, PlaylistId, ReleaseId, TrackId, UnixMs};

use crate::db::Library;
use crate::error::Result;
use crate::types::{TrackFilter, TrackSort, TrackSortKey};
use crate::util::{get_id, get_opt_id};

/// How much lyrics a track has: none, plain, synced by lines, by words.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum LyricsLevel {
    #[default]
    None,
    Plain,
    Lines,
    Words,
}

/// A track as the tiles see it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrackFactsRow {
    pub id: TrackId,
    pub duration_ms: Option<u32>,
    pub added_at: UnixMs,
    pub year: Option<i32>,
    pub album: Option<String>,
    pub disc_no: u32,
    pub track_no: u32,
    pub lyrics: LyricsLevel,
    pub has_local: bool,
}

/// The start of a track's lyrics, to tell the language they are sung in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LyricsSample {
    pub id: TrackId,
    /// Marked instrumental.
    pub instrumental: bool,
    /// The start of the text as kept (LRC, plain, or an online source's
    /// raw body: JSON lines or TTML); empty without any.
    pub text: String,
}

/// A live playlist of the user's with its live tracks, in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlaylistTracks {
    pub id: PlaylistId,
    pub name: String,
    pub tracks: Vec<TrackId>,
}

impl Library {
    /// Every track not deleted, with what the tiles read of it. Lyrics by
    /// words are any online source's lines with word timing; synced, LRC
    /// or any online source's lines; an instrumental mark is none.
    ///
    /// Uses four small sequential scans inside one read snapshot (`release`,
    /// `lyrics_meta`, `lyrics_text_meta`, `track`) joined in Rust, completely
    /// avoiding random B-tree probes and `lyrics` / `lyrics_text` overflow pages.
    pub fn track_facts(&self) -> Result<Vec<TrackFactsRow>> {
        self.read(|c| {
            let mut releases: HashMap<ReleaseId, (Option<i32>, String)> = HashMap::new();
            {
                let mut stmt = c.prepare_cached("SELECT id, year, title FROM release")?;
                let mut rows = stmt.query([])?;
                while let Some(r) = rows.next()? {
                    releases.insert(get_id(r, 0)?, (r.get(1)?, r.get(2)?));
                }
            }
            // Bit flags for `lyrics_meta`: 1 = instrumental, 2 = has_synced, 4 = has_plain.
            let mut lmeta: HashMap<TrackId, u8> = HashMap::new();
            {
                let mut stmt = c.prepare_cached(
                    "SELECT track_id, instrumental, has_synced, has_plain FROM lyrics_meta",
                )?;
                let mut rows = stmt.query([])?;
                while let Some(r) = rows.next()? {
                    let inst: bool = r.get(1)?;
                    let synced: bool = r.get(2)?;
                    let plain: bool = r.get(3)?;
                    let bits = u8::from(inst) | (u8::from(synced) << 1) | (u8::from(plain) << 2);
                    if bits != 0 {
                        lmeta.insert(get_id(r, 0)?, bits);
                    }
                }
            }
            // Bit flags for `lyrics_text_meta`: 1 = has_words, 2 = has_lines.
            let mut tmeta: HashMap<TrackId, u8> = HashMap::new();
            {
                let mut stmt = c.prepare_cached(
                    "SELECT track_id, has_words, has_lines FROM lyrics_text_meta WHERE has_words = 1 OR has_lines = 1",
                )?;
                let mut rows = stmt.query([])?;
                while let Some(r) = rows.next()? {
                    let tid: TrackId = get_id(r, 0)?;
                    let words: bool = r.get(1)?;
                    let lines: bool = r.get(2)?;
                    let bits = u8::from(words) | (u8::from(lines) << 1);
                    *tmeta.entry(tid).or_insert(0) |= bits;
                }
            }
            let mut stmt = c.prepare_cached(
                "SELECT id, duration_ms, added_at, release_id, disc_no, track_no, has_local
                   FROM track
                  WHERE deleted_at IS NULL",
            )?;
            let mut rows = stmt.query([])?;
            let mut out = Vec::with_capacity(releases.len() * 8);
            while let Some(r) = rows.next()? {
                let id: TrackId = get_id(r, 0)?;
                let release_id: Option<ReleaseId> = get_opt_id(r, 3)?;
                let (year, album) = match release_id.and_then(|rid| releases.get(&rid)) {
                    Some((y, title)) => (*y, Some(title.clone())),
                    None => (None, None),
                };
                let lm = lmeta.get(&id).copied().unwrap_or(0);
                let tm = tmeta.get(&id).copied().unwrap_or(0);
                let lyrics = if (lm & 1) != 0 {
                    LyricsLevel::None
                } else if (tm & 1) != 0 {
                    LyricsLevel::Words
                } else if (lm & 2) != 0 || (tm & 2) != 0 {
                    LyricsLevel::Lines
                } else if (lm & 4) != 0 {
                    LyricsLevel::Plain
                } else {
                    LyricsLevel::None
                };
                out.push(TrackFactsRow {
                    id,
                    duration_ms: r
                        .get::<_, Option<i64>>(1)?
                        .map(|d| d.clamp(0, i64::from(u32::MAX)) as u32),
                    added_at: r.get(2)?,
                    year,
                    album,
                    disc_no: r.get(4)?,
                    track_no: r.get(5)?,
                    lyrics,
                    has_local: r.get(6)?,
                });
            }
            Ok(out)
        })
    }

    /// Cheap metadata-only fingerprint of `lyrics` and `lyrics_text` (touches
    /// zero text bodies) so recommendation caches can verify whether
    /// [`Self::lyrics_samples`] needs to be re-read.
    pub fn lyrics_stamp(&self) -> Result<u64> {
        self.read(|c| {
            let (l_cnt, l_max, l_inst, l_sync, l_plain): (i64, i64, i64, i64, i64) = c.query_row(
                "SELECT COUNT(*),
                        COALESCE(MAX(fetched_at), 0),
                        COALESCE(SUM(instrumental), 0),
                        COALESCE(SUM(has_synced), 0),
                        COALESCE(SUM(has_plain), 0)
                   FROM lyrics_meta",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )?;
            let (lt_cnt, lt_max, m_words, m_lines): (i64, i64, i64, i64) = c.query_row(
                "SELECT COUNT(*),
                        COALESCE(MAX(fetched_at), 0),
                        COALESCE(SUM(has_words), 0),
                        COALESCE(SUM(has_lines), 0)
                   FROM lyrics_text_meta",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )?;
            let m_cnt = lt_cnt;
            let mut h: u64 = 0xcbf2_9ce4_8422_2325;
            for v in [l_cnt, l_max, l_inst, l_sync, l_plain, lt_cnt, lt_max, m_cnt, m_words, m_lines] {
                for b in v.to_le_bytes() {
                    h ^= u64::from(b);
                    h = h.wrapping_mul(0x0100_0000_01b3);
                }
            }
            Ok(h)
        })
    }

    /// Every track with a lyrics row: the instrumental mark and the start
    /// of the text (the language of «Миксы для тебя»).
    ///
    /// Performs sequential B-tree scans (`NOT INDEXED` on `lyrics` and
    /// `lyrics_text`) inside one snapshot instead of per-track random lookups
    /// into large `WITHOUT ROWID` tables.
    pub fn lyrics_samples(&self) -> Result<Vec<LyricsSample>> {
        self.read(|c| {
            let mut live: HashSet<TrackId> = HashSet::new();
            {
                let mut stmt = c.prepare_cached("SELECT id FROM track WHERE deleted_at IS NULL")?;
                let mut rows = stmt.query([])?;
                while let Some(r) = rows.next()? {
                    live.insert(get_id(r, 0)?);
                }
            }
            if live.is_empty() {
                return Ok(Vec::new());
            }
            let mut by_id: HashMap<TrackId, (bool, String)> = HashMap::with_capacity(live.len() / 2);
            {
                let mut stmt = c.prepare_cached(
                    "SELECT track_id, instrumental,
                            CASE WHEN synced IS NOT NULL AND synced != '' THEN substr(synced, 1, 1500)
                                 WHEN plain IS NOT NULL AND plain != '' THEN substr(plain, 1, 1500)
                                 ELSE '' END
                       FROM lyrics NOT INDEXED",
                )?;
                let mut rows = stmt.query([])?;
                while let Some(r) = rows.next()? {
                    let tid: TrackId = get_id(r, 0)?;
                    if live.contains(&tid) {
                        by_id.insert(tid, (r.get(1)?, r.get(2)?));
                    }
                }
            }
            {
                let mut stmt = c.prepare_cached(
                    "SELECT track_id, substr(body, 1, 6000)
                       FROM lyrics_text NOT INDEXED
                      WHERE body IS NOT NULL AND body != '[]'",
                )?;
                let mut rows = stmt.query([])?;
                while let Some(r) = rows.next()? {
                    let tid: TrackId = get_id(r, 0)?;
                    if !live.contains(&tid) {
                        continue;
                    }
                    match by_id.entry(tid) {
                        std::collections::hash_map::Entry::Vacant(v) => {
                            v.insert((false, r.get(1)?));
                        }
                        std::collections::hash_map::Entry::Occupied(mut o) if o.get().1.is_empty() => {
                            o.get_mut().1 = r.get(1)?;
                        }
                        std::collections::hash_map::Entry::Occupied(_) => {}
                    }
                }
            }
            {
                let mut stmt = c.prepare_cached("SELECT DISTINCT track_id FROM lyrics_text_meta")?;
                let mut rows = stmt.query([])?;
                while let Some(r) = rows.next()? {
                    let tid: TrackId = get_id(r, 0)?;
                    if live.contains(&tid) {
                        by_id.entry(tid).or_insert_with(|| (false, String::new()));
                    }
                }
            }
            Ok(by_id
                .into_iter()
                .map(|(id, (instrumental, text))| LyricsSample { id, instrumental, text })
                .collect())
        })
    }

    /// The user's live playlists with their live tracks, in playlist order.
    pub fn playlist_tracks(&self) -> Result<Vec<PlaylistTracks>> {
        self.read(|c| {
            let mut stmt = c.prepare_cached(
                "SELECT p.id, p.name, e.track_id FROM playlist p
                   JOIN playlist_entry e ON e.playlist_id = p.id AND e.deleted = 0
                  WHERE p.deleted = 0
                  ORDER BY p.seq, e.position, e.id",
            )?;
            let rows = stmt.query_map([], |r| Ok((get_id::<PlaylistId>(r, 0)?, r.get::<_, String>(1)?, get_id::<TrackId>(r, 2)?)))?;
            let mut out: Vec<PlaylistTracks> = Vec::new();
            for row in rows {
                let (id, name, track) = row?;
                match out.last_mut() {
                    Some(p) if p.id == id => p.tracks.push(track),
                    _ => out.push(PlaylistTracks { id, name, tracks: vec![track] }),
                }
            }
            Ok(out)
        })
    }

    /// Every library track id matching `filter` in `sort` order, without
    /// hydrating full `TrackRow` records (used to build full-library queues).
    pub fn track_ids_filtered(&self, sort: TrackSort, filter: TrackFilter) -> Result<Vec<TrackId>> {
        let d = if sort.desc { "DESC" } else { "ASC" };
        let order = match sort.key {
            TrackSortKey::Title => format!("t.title_key {d}, t.seq {d}"),
            TrackSortKey::Artist => format!(
                "t.artist_key {d}, t.album_key {d}, t.disc_no {d}, t.track_no {d}, t.seq {d}"
            ),
            TrackSortKey::Album => {
                format!("t.album_key {d}, t.disc_no {d}, t.track_no {d}, t.seq {d}")
            }
            TrackSortKey::Added => format!("t.added_at {d}, t.seq {d}"),
            TrackSortKey::Duration => format!("t.duration_ms {d}, t.seq {d}"),
            TrackSortKey::Quality => format!("t.active_quality {d}, t.seq {d}"),
        };
        let where_ = match filter {
            TrackFilter::All => "WHERE t.deleted_at IS NULL AND t.in_library = 1",
            TrackFilter::LocalOnly => concat!(
                "WHERE t.deleted_at IS NULL AND t.in_library = 1 AND (t.has_local = 1 OR ",
                recording_local_expr!(),
                ")"
            ),
            TrackFilter::NoLocalFile => concat!(
                "WHERE t.deleted_at IS NULL AND t.in_library = 1 AND t.has_local = 0 AND NOT ",
                recording_local_expr!()
            ),
        };
        self.read(|c| {
            let mut stmt = c.prepare_cached(&format!("SELECT t.id FROM track t {where_} ORDER BY {order}"))?;
            let rows = stmt.query_map([], |r| get_id::<TrackId>(r, 0))?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    /// Library track counts per credited artist via SQL `GROUP BY` (avoids
    /// hydrating 50k+ `RecTrack` rows during `LoadLibrary`).
    pub fn artist_library_track_counts(&self, only_local: bool) -> Result<HashMap<ArtistId, u32>> {
        let sql = if only_local {
            "SELECT ta.artist_id, COUNT(*)
               FROM track_artist ta
               JOIN track t ON t.id = ta.track_id
              WHERE t.deleted_at IS NULL AND t.in_library = 1 AND t.has_local = 1
              GROUP BY ta.artist_id"
        } else {
            "SELECT ta.artist_id, COUNT(*)
               FROM track_artist ta
               JOIN track t ON t.id = ta.track_id
              WHERE t.deleted_at IS NULL AND t.in_library = 1
              GROUP BY ta.artist_id"
        };
        self.read(|c| {
            let mut stmt = c.prepare_cached(sql)?;
            let rows = stmt.query_map([], |r| Ok((get_id::<ArtistId>(r, 0)?, r.get::<_, i64>(1)?.max(0) as u32)))?;
            let mut out = HashMap::new();
            for row in rows {
                let (id, count) = row?;
                out.insert(id, count);
            }
            Ok(out)
        })
    }

    /// Top `limit` most-played releases (`plays + completes - skips >= 3`,
    /// excluding guest plays and merging recording twins onto `recording_spare.canon`)
    /// computed directly in SQL without hydrating 50k+ `RecTrack` rows.
    pub fn often_played_releases(&self, limit: usize) -> Result<Vec<ReleaseId>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        self.read(|c| {
            let mut stmt = c.prepare_cached(
                "SELECT t.release_id,
                        SUM(CASE e.type WHEN 'start' THEN 1 WHEN 'complete' THEN 1 WHEN 'skip' THEN -1 ELSE 0 END) AS score
                   FROM event e
                   LEFT JOIN recording_spare s ON s.track_id = e.track_id
                   JOIN track t ON t.id = coalesce(s.canon, e.track_id)
                  WHERE coalesce(e.actor, 'owner') <> 'guest'
                    AND t.deleted_at IS NULL
                    AND t.release_id IS NOT NULL
                  GROUP BY t.release_id
                 HAVING score >= 3
                  ORDER BY score DESC, t.release_id ASC
                  LIMIT ?1",
            )?;
            let rows = stmt.query_map([limit as i64], |r| get_id::<ReleaseId>(r, 0))?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }
}
