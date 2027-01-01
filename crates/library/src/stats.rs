//! Reports over the history and the files for the local API: what was
//! listened to in a period, the songs loved once and not played lately,
//! and the health of the library (sizes, formats, texts, fake lossless
//! files, masters without a copy elsewhere). Reads only.

use nikgob_core::model::{ArtistId, ReleaseId, TrackId, UnixMs};
use rusqlite::{Connection, params};

use crate::db::Library;
use crate::error::Result;
use crate::util::get_id;

/// A skip before this far into a song is an early one.
pub const EARLY_SKIP_MS: i64 = 30_000;

/// One song of a report.
#[derive(Clone, Debug, PartialEq)]
pub struct StatTrack {
    pub id: TrackId,
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub plays: u32,
    pub completes: u32,
    pub skips: u32,
    /// The last start or end of it (unix ms).
    pub last_played: Option<UnixMs>,
    pub liked: bool,
}

/// An artist of a report, by the first credited artist of its songs.
#[derive(Clone, Debug, PartialEq)]
pub struct StatArtist {
    pub id: Option<ArtistId>,
    pub name: String,
    pub plays: u32,
}

/// An album of a report.
#[derive(Clone, Debug, PartialEq)]
pub struct StatAlbum {
    pub id: ReleaseId,
    pub title: String,
    pub artist: String,
    pub plays: u32,
}

/// What was listened to in `[from_ms, to_ms)`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ListeningReport {
    pub from_ms: UnixMs,
    pub to_ms: UnixMs,
    /// Songs started.
    pub plays: u32,
    /// Played to their end.
    pub completes: u32,
    pub skips: u32,
    /// Skipped before [`EARLY_SKIP_MS`].
    pub early_skips: u32,
    /// Time heard: songs played to the end at their length, skipped ones
    /// up to where they were left.
    pub listened_ms: i64,
    /// Different songs started.
    pub distinct_tracks: u32,
    pub top_tracks: Vec<StatTrack>,
    pub top_artists: Vec<StatArtist>,
    pub top_albums: Vec<StatAlbum>,
    /// Songs started in each hour of the day (local time by the offset
    /// asked for), 0–23.
    pub by_hour: [u32; 24],
    /// Songs started on each device (its id), most first.
    pub by_device: Vec<(String, u32)>,
    /// Songs started from each kind of place (`album`, `playlist`,
    /// `radio`…), most first.
    pub by_context: Vec<(String, u32)>,
}

/// A single UTC day's compact aggregated listening counters (stored in `stats_daily`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DailyStat {
    /// UTC day index (`unix_ms / 86_400_000`).
    pub day: i64,
    pub plays: u32,
    pub completes: u32,
    pub skips: u32,
    pub early_skips: u32,
    pub listened_ms: i64,
}

/// Compact summary over a range of UTC days `[from_day, to_day]` from `stats_daily`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DailyRollupSummary {
    pub days: Vec<DailyStat>,
    pub total_plays: u32,
    pub total_completes: u32,
    pub total_skips: u32,
    pub total_early_skips: u32,
    pub total_listened_ms: i64,
    pub active_days: u32,
}

/// Files of one kind of format.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FormatCount {
    /// `lossless`, `opus`, `mp3`, `aac`, `vorbis`, `other`.
    pub group: String,
    pub files: u32,
    pub bytes: i64,
}

/// A local file the spectrum check found to be made from a lossy one.
#[derive(Clone, Debug, PartialEq)]
pub struct FakeLossless {
    pub track: TrackId,
    pub title: String,
    pub artist: String,
    /// `transcoded` or `upsampled`.
    pub verdict: String,
    /// What it was likely made from (`lossy:320`…).
    pub origin: String,
}

/// The state of the library's files and texts.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LibraryHealth {
    /// Songs of the library (not in the Trash).
    pub tracks: u32,
    /// Of them, with a file here.
    pub local_tracks: u32,
    pub albums: u32,
    pub artists: u32,
    pub playlists: u32,
    pub liked_tracks: u32,
    /// Songs in the Trash.
    pub trashed_tracks: u32,
    /// What the songs' files take (the file each plays from).
    pub local_bytes: i64,
    /// The length of the songs with a file.
    pub local_ms: i64,
    pub formats: Vec<FormatCount>,
    /// Songs with a file and no timed text known (none from LRCLIB or
    /// another source kept).
    pub without_synced_lyrics: u32,
    /// Local files the spectrum check found to be made from a lossy file.
    pub fake_lossless: u32,
    /// The first of them.
    pub fake_lossless_examples: Vec<FakeLossless>,
    /// Lossless masters kept, and what they take.
    pub masters: u32,
    pub masters_bytes: i64,
    /// Masters no other device holds a checked copy of.
    pub masters_without_replica: u32,
    /// Files the library knows that are not there.
    pub missing_files: u32,
}

/// The format group of a codec as stored (`flac`, `opus`, `mp3`…).
pub fn format_group(codec: &str) -> &'static str {
    match codec.to_ascii_lowercase().as_str() {
        "flac" | "alac" | "wav" | "aiff" | "ape" | "wavpack" | "wv" | "dsd" | "pcm" => "lossless",
        "opus" => "opus",
        "mp3" => "mp3",
        "aac" | "m4a" | "mp4" => "aac",
        "vorbis" | "ogg" => "vorbis",
        _ => "other",
    }
}

fn count(c: &Connection, sql: &str) -> Result<u32> {
    Ok(c.query_row(sql, [], |r| r.get::<_, i64>(0))?.max(0) as u32)
}

fn u(v: i64) -> u32 {
    u32::try_from(v.max(0)).unwrap_or(u32::MAX)
}

/// A song of the `track` table read with its stats: columns `t.id,
/// t.title, t.artist_display, r.title, plays, completes, skips, last,
/// liked` from `base`.
fn stat_track(r: &rusqlite::Row<'_>) -> rusqlite::Result<StatTrack> {
    Ok(StatTrack {
        id: get_id(r, 0)?,
        title: r.get(1)?,
        artist: r.get(2)?,
        album: r.get(3)?,
        plays: u(r.get(4)?),
        completes: u(r.get(5)?),
        skips: u(r.get(6)?),
        last_played: r.get(7)?,
        liked: r.get::<_, i64>(8)? != 0,
    })
}

const LIKED_SQL: &str = "EXISTS(SELECT 1 FROM likes l WHERE l.target_kind = 'track' AND l.target_id = t.id AND l.deleted = 0)";

impl Library {
    /// What was listened to in `[from_ms, to_ms)`: the totals, the first
    /// `limit` songs, artists and albums, the hours of the day (shifted by
    /// `tz_offset_s` from UTC), the devices and the places plays came from.
    pub fn listening_report(&self, from_ms: UnixMs, to_ms: UnixMs, limit: u32, tz_offset_s: i64) -> Result<ListeningReport> {
        self.read(|c| {
            let mut rep = ListeningReport { from_ms, to_ms, ..Default::default() };
            let (plays, completes, skips, early, distinct): (i64, i64, i64, i64, i64) = c.query_row(
                "SELECT coalesce(SUM(type = 'start'), 0), coalesce(SUM(type = 'complete'), 0), coalesce(SUM(type = 'skip'), 0),
                        coalesce(SUM(type = 'skip' AND coalesce(position_ms, 0) < ?3), 0),
                        COUNT(DISTINCT CASE WHEN type = 'start' THEN track_id END)
                   FROM event WHERE ts >= ?1 AND ts < ?2 AND coalesce(actor, 'owner') <> 'guest'",
                params![from_ms, to_ms, EARLY_SKIP_MS],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )?;
            rep.plays = u(plays);
            rep.completes = u(completes);
            rep.skips = u(skips);
            rep.early_skips = u(early);
            rep.distinct_tracks = u(distinct);
            rep.listened_ms = c.query_row(
                "SELECT coalesce(SUM(CASE WHEN e.type = 'complete' THEN coalesce(t.duration_ms, e.position_ms, 0)
                                          WHEN e.type = 'skip' THEN coalesce(e.position_ms, 0) ELSE 0 END), 0)
                   FROM event e LEFT JOIN track t ON t.id = e.track_id
                  WHERE e.ts >= ?1 AND e.ts < ?2 AND coalesce(e.actor, 'owner') <> 'guest'",
                params![from_ms, to_ms],
                |r| r.get(0),
            )?;
            {
                let mut stmt = c.prepare_cached(&format!(
                    "SELECT t.id, t.title, t.artist_display, r.title, s.plays, s.completes, s.skips, s.last, {LIKED_SQL}
                       FROM (SELECT track_id, SUM(type = 'start') AS plays, SUM(type = 'complete') AS completes,
                                    SUM(type = 'skip') AS skips, MAX(ts) AS last
                               FROM event WHERE ts >= ?1 AND ts < ?2 AND coalesce(actor, 'owner') <> 'guest' GROUP BY track_id) s
                       JOIN track t ON t.id = s.track_id
                       LEFT JOIN release r ON r.id = t.release_id
                      WHERE s.plays > 0
                      ORDER BY s.plays DESC, s.completes DESC, s.last DESC
                      LIMIT ?3"
                ))?;
                rep.top_tracks = stmt.query_map(params![from_ms, to_ms, limit], stat_track)?.collect::<rusqlite::Result<_>>()?;
            }
            {
                let mut stmt = c.prepare_cached(
                    "SELECT a.id, coalesce(a.name, x.display), x.plays FROM
                       (SELECT (SELECT ta.artist_id FROM track_artist ta WHERE ta.track_id = s.track_id ORDER BY ta.position LIMIT 1) AS artist,
                               MAX(t.artist_display) AS display, SUM(s.plays) AS plays
                          FROM (SELECT track_id, COUNT(*) AS plays FROM event
                                 WHERE type = 'start' AND ts >= ?1 AND ts < ?2 AND coalesce(actor, 'owner') <> 'guest'
                                 GROUP BY track_id) s
                          JOIN track t ON t.id = s.track_id
                         GROUP BY artist, CASE WHEN artist IS NULL THEN t.artist_display END) x
                       LEFT JOIN artist a ON a.id = x.artist
                      ORDER BY x.plays DESC LIMIT ?3",
                )?;
                rep.top_artists = stmt
                    .query_map(params![from_ms, to_ms, limit], |r| {
                        let id: Option<String> = r.get(0)?;
                        Ok(StatArtist { id: id.and_then(|s| s.parse().ok()), name: r.get(1)?, plays: u(r.get(2)?) })
                    })?
                    .collect::<rusqlite::Result<_>>()?;
            }
            {
                let mut stmt = c.prepare_cached(
                    "SELECT r.id, r.title, r.artist_display, SUM(s.plays) AS plays
                       FROM (SELECT track_id, COUNT(*) AS plays FROM event
                              WHERE type = 'start' AND ts >= ?1 AND ts < ?2 AND coalesce(actor, 'owner') <> 'guest'
                              GROUP BY track_id) s
                       JOIN track t ON t.id = s.track_id
                       JOIN release r ON r.id = t.release_id
                      GROUP BY r.id ORDER BY plays DESC LIMIT ?3",
                )?;
                rep.top_albums = stmt
                    .query_map(params![from_ms, to_ms, limit], |r| {
                        Ok(StatAlbum { id: get_id(r, 0)?, title: r.get(1)?, artist: r.get(2)?, plays: u(r.get(3)?) })
                    })?
                    .collect::<rusqlite::Result<_>>()?;
            }
            {
                // Exclude synthetic day-granularity imports (`import:youtube_recent`)
                // whose timestamps carry no real hour-of-day.
                let mut stmt = c.prepare_cached(
                    "SELECT ((ts / 1000 + ?3) % 86400 + 86400) % 86400 / 3600 AS h, COUNT(*)
                       FROM event
                      WHERE type = 'start'
                        AND ts >= ?1 AND ts < ?2
                        AND coalesce(actor, 'owner') <> 'guest'
                        AND coalesce(context_id, '') <> 'import:youtube_recent'
                      GROUP BY h",
                )?;
                let rows = stmt.query_map(params![from_ms, to_ms, tz_offset_s], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?;
                for row in rows {
                    let (h, n) = row?;
                    if let Some(slot) = usize::try_from(h).ok().and_then(|h| rep.by_hour.get_mut(h)) {
                        *slot = u(n);
                    }
                }
            }
            for (col, out) in [("device", &mut rep.by_device), ("context", &mut rep.by_context)] {
                let mut stmt = c.prepare(&format!(
                    "SELECT {col}, COUNT(*) AS n FROM event WHERE type = 'start' AND ts >= ?1 AND ts < ?2 AND coalesce(actor, 'owner') <> 'guest' GROUP BY {col} ORDER BY n DESC LIMIT 20"
                ))?;
                *out = stmt.query_map(params![from_ms, to_ms], |r| Ok((r.get::<_, String>(0)?, u(r.get(1)?))))?.collect::<rusqlite::Result<_>>()?;
            }
            Ok(rep)
        })
    }

    /// Songs loved once and not played lately: liked or started at least
    /// `min_plays` times, last heard before `before_ms` (a liked song never
    /// played counts once it was liked before then), most played first.
    pub fn forgotten_gems(&self, before_ms: UnixMs, min_plays: u32, limit: u32) -> Result<Vec<StatTrack>> {
        self.read(|c| {
            let mut stmt = c.prepare_cached(&format!(
                "SELECT t.id, t.title, t.artist_display, r.title, coalesce(s.plays, 0), coalesce(s.completes, 0), coalesce(s.skips, 0),
                        s.last, {LIKED_SQL} AS liked
                   FROM track t
                   LEFT JOIN (SELECT track_id, SUM(type = 'start') AS plays, SUM(type = 'complete') AS completes,
                                     SUM(type = 'skip') AS skips, MAX(CASE WHEN type IN ('start', 'complete') THEN ts END) AS last
                                FROM event WHERE coalesce(actor, 'owner') <> 'guest' GROUP BY track_id) s ON s.track_id = t.id
                   LEFT JOIN release r ON r.id = t.release_id
                  WHERE t.deleted_at IS NULL
                    AND (coalesce(s.plays, 0) >= ?2 OR {LIKED_SQL})
                    AND (s.last < ?1 OR (s.last IS NULL AND EXISTS(SELECT 1 FROM likes l WHERE l.target_kind = 'track'
                                                                     AND l.target_id = t.id AND l.deleted = 0 AND l.updated_at < ?1)))
                  ORDER BY coalesce(s.plays, 0) DESC, liked DESC, s.last DESC
                  LIMIT ?3"
            ))?;
            Ok(stmt.query_map(params![before_ms, min_plays, limit], stat_track)?.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// The state of the library's files and texts; `examples` fake lossless
    /// files named at most.
    pub fn library_health(&self, examples: u32) -> Result<LibraryHealth> {
        let me = self.device_id();
        self.read(|c| {
            let mut h = LibraryHealth {
                tracks: count(c, "SELECT COUNT(*) FROM track WHERE deleted_at IS NULL")?,
                local_tracks: count(c, "SELECT COUNT(*) FROM track WHERE deleted_at IS NULL AND has_local = 1")?,
                albums: count(
                    c,
                    "SELECT COUNT(*) FROM release r WHERE EXISTS(SELECT 1 FROM track t WHERE t.release_id = r.id AND t.deleted_at IS NULL)",
                )?,
                artists: count(
                    c,
                    "SELECT COUNT(*) FROM artist a WHERE EXISTS(SELECT 1 FROM track_artist ta JOIN track t ON t.id = ta.track_id
                                                               WHERE ta.artist_id = a.id AND t.deleted_at IS NULL)",
                )?,
                playlists: count(c, "SELECT COUNT(*) FROM playlist WHERE deleted = 0")?,
                liked_tracks: count(c, "SELECT COUNT(*) FROM likes WHERE target_kind = 'track' AND deleted = 0")?,
                trashed_tracks: count(c, "SELECT COUNT(*) FROM track WHERE deleted_at IS NOT NULL")?,
                without_synced_lyrics: count(
                    c,
                    "SELECT COUNT(*) FROM track t WHERE t.deleted_at IS NULL AND t.has_local = 1
                        AND NOT EXISTS(SELECT 1 FROM lyrics l WHERE l.track_id = t.id AND l.synced IS NOT NULL)
                        AND NOT EXISTS(SELECT 1 FROM lyrics_text x WHERE x.track_id = t.id AND x.body IS NOT NULL AND json_valid(x.body)
                                       AND ((json_type(x.body) = 'array' AND json_array_length(x.body) > 0)
                                            OR (json_type(x.body) = 'object' AND json_array_length(x.body, '$.lines') > 0
                                                AND COALESCE(json_extract(x.body, '$.weak'), 0) = 0)))",
                )?,
                masters: count(c, "SELECT COUNT(*) FROM master")?,
                masters_without_replica: c.query_row(
                    "SELECT COUNT(*) FROM master m
                      WHERE NOT EXISTS(
                          SELECT 1 FROM replica r
                           WHERE r.file_hash = m.file_hash
                             AND r.verified_at IS NOT NULL
                             AND r.node_id <> ?1
                             AND (r.node_id LIKE 'cloud:%'
                                  OR EXISTS (SELECT 1 FROM node n WHERE n.id = r.node_id AND n.scope = 'owner'))
                      )",
                    [me.as_str()],
                    |r| r.get(0),
                )?,
                missing_files: count(
                    c,
                    "SELECT COUNT(*) FROM source s JOIN track t ON t.id = s.track_id
                      WHERE s.kind = 'local_file' AND s.trashed_at IS NULL AND s.available = 0 AND t.deleted_at IS NULL",
                )?,
                ..Default::default()
            };
            h.masters_bytes = c.query_row("SELECT coalesce(SUM(size_bytes), 0) FROM master", [], |r| r.get(0))?;
            h.local_ms = c.query_row(
                "SELECT coalesce(SUM(duration_ms), 0) FROM track WHERE deleted_at IS NULL AND has_local = 1",
                [],
                |r| r.get(0),
            )?;
            // The file each song plays from.
            let mut stmt = c.prepare_cached(
                "SELECT s.codec, COUNT(*), coalesce(SUM(s.size_bytes), 0) FROM source s JOIN track t ON t.id = s.track_id
                  WHERE s.kind = 'local_file' AND s.is_active = 1 AND s.trashed_at IS NULL AND t.deleted_at IS NULL
                  GROUP BY s.codec",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)))?;
            for row in rows {
                let (codec, files, bytes) = row?;
                let group = format_group(&codec);
                h.local_bytes += bytes;
                match h.formats.iter_mut().find(|f| f.group == group) {
                    Some(f) => {
                        f.files += u(files);
                        f.bytes += bytes;
                    }
                    None => h.formats.push(FormatCount { group: group.to_owned(), files: u(files), bytes }),
                }
            }
            h.formats.sort_by(|a, b| b.bytes.cmp(&a.bytes));
            const FAKES: &str = "FROM source_quality q JOIN source s ON s.id = q.source_id JOIN track t ON t.id = s.track_id
                  WHERE q.verdict IN ('transcoded', 'upsampled') AND s.kind = 'local_file' AND s.trashed_at IS NULL
                    AND t.deleted_at IS NULL";
            h.fake_lossless = count(c, &format!("SELECT COUNT(DISTINCT s.id) {FAKES}"))?;
            let mut stmt = c.prepare(&format!("SELECT t.id, t.title, t.artist_display, q.verdict, q.origin {FAKES} ORDER BY t.artist_key, t.title_key LIMIT ?1"))?;
            h.fake_lossless_examples = stmt
                .query_map([examples], |r| {
                    Ok(FakeLossless { track: get_id(r, 0)?, title: r.get(1)?, artist: r.get(2)?, verdict: r.get(3)?, origin: r.get(4)? })
                })?
                .collect::<rusqlite::Result<_>>()?;
            Ok(h)
        })
    }

    /// Reads the compact daily listening rollup over `[from_day, to_day]` (inclusive,
    /// where `day = unix_ms / 86_400_000`), avoiding full scans of the `event` table.
    pub fn stats_daily_summary(&self, from_day: i64, to_day: i64) -> Result<DailyRollupSummary> {
        self.read(|c| {
            let mut stmt = c.prepare_cached(
                "SELECT day, plays, completes, skips, early_skips, listened_ms
                   FROM stats_daily
                  WHERE day >= ?1 AND day <= ?2
                  ORDER BY day ASC",
            )?;
            let days: Vec<DailyStat> = stmt
                .query_map(params![from_day, to_day], |r| {
                    Ok(DailyStat {
                        day: r.get(0)?,
                        plays: u(r.get(1)?),
                        completes: u(r.get(2)?),
                        skips: u(r.get(3)?),
                        early_skips: u(r.get(4)?),
                        listened_ms: r.get::<_, i64>(5)?.max(0),
                    })
                })?
                .collect::<rusqlite::Result<_>>()?;
            let mut sum = DailyRollupSummary::default();
            for d in &days {
                sum.total_plays = sum.total_plays.saturating_add(d.plays);
                sum.total_completes = sum.total_completes.saturating_add(d.completes);
                sum.total_skips = sum.total_skips.saturating_add(d.skips);
                sum.total_early_skips = sum.total_early_skips.saturating_add(d.early_skips);
                sum.total_listened_ms = sum.total_listened_ms.saturating_add(d.listened_ms);
                if d.plays > 0 || d.completes > 0 || d.skips > 0 {
                    sum.active_days += 1;
                }
            }
            sum.days = days;
            Ok(sum)
        })
    }

    /// Aggregates daily listening counters over local-timezone days
    /// `[from_day, to_day]` (inclusive, where `day = floor((ts + tz_offset_ms) / 86_400_000)`),
    /// matching [`Self::listening_report`]'s local-day boundaries and using
    /// current `track.duration_ms` values.
    pub fn stats_daily_local(&self, from_day: i64, to_day: i64, tz_offset_s: i64) -> Result<DailyRollupSummary> {
        let tz_ms = tz_offset_s.saturating_mul(1000);
        let from_ms = from_day.saturating_mul(86_400_000).saturating_sub(tz_ms);
        let to_ms = to_day.saturating_add(1).saturating_mul(86_400_000).saturating_sub(tz_ms);
        self.read(|c| {
            let mut stmt = c.prepare_cached(
                "SELECT CASE
                            WHEN (e.ts + ?3) >= 0 THEN (e.ts + ?3) / 86400000
                            ELSE ((e.ts + ?3) - 86399999) / 86400000
                        END AS day,
                        coalesce(SUM(e.type = 'start'), 0) AS plays,
                        coalesce(SUM(e.type = 'complete'), 0) AS completes,
                        coalesce(SUM(e.type = 'skip'), 0) AS skips,
                        coalesce(SUM(e.type = 'skip' AND coalesce(e.position_ms, 0) < ?4), 0) AS early_skips,
                        coalesce(SUM(
                            CASE
                                WHEN e.type = 'complete' THEN MAX(0, coalesce(t.duration_ms, e.position_ms, 0))
                                WHEN e.type = 'skip' THEN MAX(0, coalesce(e.position_ms, 0))
                                ELSE 0
                            END
                        ), 0) AS listened_ms
                   FROM event e
                   LEFT JOIN track t ON t.id = e.track_id
                  WHERE e.ts >= ?1 AND e.ts < ?2
                    AND coalesce(e.actor, 'owner') <> 'guest'
                    AND e.type IN ('start', 'complete', 'skip')
                  GROUP BY day
                  ORDER BY day ASC",
            )?;
            let days: Vec<DailyStat> = stmt
                .query_map(params![from_ms, to_ms, tz_ms, EARLY_SKIP_MS], |r| {
                    Ok(DailyStat {
                        day: r.get(0)?,
                        plays: u(r.get(1)?),
                        completes: u(r.get(2)?),
                        skips: u(r.get(3)?),
                        early_skips: u(r.get(4)?),
                        listened_ms: r.get::<_, i64>(5)?.max(0),
                    })
                })?
                .collect::<rusqlite::Result<_>>()?;
            let mut sum = DailyRollupSummary::default();
            for d in &days {
                sum.total_plays = sum.total_plays.saturating_add(d.plays);
                sum.total_completes = sum.total_completes.saturating_add(d.completes);
                sum.total_skips = sum.total_skips.saturating_add(d.skips);
                sum.total_early_skips = sum.total_early_skips.saturating_add(d.early_skips);
                sum.total_listened_ms = sum.total_listened_ms.saturating_add(d.listened_ms);
                if d.plays > 0 || d.completes > 0 || d.skips > 0 {
                    sum.active_days += 1;
                }
            }
            sum.days = days;
            Ok(sum)
        })
    }
}

#[cfg(test)]
mod tests {
    use nikgob_core::model::{Artist, ArtistCredit, Codec, DeviceId, Event, EventType, LikeTarget, Release, Source, SourceKind, Track};

    use super::*;

    const DAY: i64 = 24 * 3600 * 1000;

    fn song(lib: &Library, a: &Artist, rel: &Release, title: &str, ms: u32, codec: Codec) -> Track {
        let mut t = Track::new(title, ArtistCredit::single(a.name.clone(), Some(a.id)));
        t.release_id = Some(rel.id);
        t.duration_ms = Some(ms);
        let t = lib.upsert_track(&t).unwrap();
        let mut s = Source::new(t.id, SourceKind::LocalFile, format!("/m/{title}.x"), codec);
        s.size_bytes = Some(1_000);
        lib.add_source(&s.with_quality(false)).unwrap();
        t
    }

    fn play(lib: &Library, t: &Track, ts: i64, end: EventType, at: u32) {
        let dev = DeviceId("pc".into());
        lib.record_event_raw(&Event::new(t.id, EventType::Start, ts, dev.clone())).unwrap();
        let mut e = Event::new(t.id, end, ts + i64::from(at), dev);
        e.position_ms = Some(at);
        lib.record_event_raw(&e).unwrap();
    }

    #[test]
    fn stats_daily_tracks_owner_plays_ignores_guests_and_duplicates() {
        let lib = Library::open_in_memory().unwrap();
        let a = lib.upsert_artist(&Artist::new("Кино")).unwrap();
        let rel = lib.upsert_release(&Release::new("Группа крови", ArtistCredit::single("Кино", Some(a.id)))).unwrap();
        let x = song(&lib, &a, &rel, "Группа крови", 200_000, Codec::Flac);
        let y = song(&lib, &a, &rel, "Закрой за мной дверь", 180_000, Codec::Mp3);
        let d1 = 20_000i64;
        let d2 = 20_001i64;
        play(&lib, &x, d1 * DAY + 1_000, EventType::Complete, 200_000);
        play(&lib, &y, d1 * DAY + 500_000, EventType::Skip, 12_000);
        play(&lib, &x, d2 * DAY + 2_000, EventType::Skip, 90_000);

        // Guest event must NOT affect daily stats.
        let mut guest_start = Event::new(x.id, EventType::Start, d1 * DAY + 900_000, DeviceId("api".into()));
        guest_start.actor = Some(nikgob_core::settings::ApiActor::Guest);
        lib.record_event_raw(&guest_start).unwrap();
        let mut guest_done = Event::new(x.id, EventType::Complete, d1 * DAY + 1_100_000, DeviceId("api".into()));
        guest_done.actor = Some(nikgob_core::settings::ApiActor::Guest);
        lib.record_event_raw(&guest_done).unwrap();

        // Duplicate event id must be ignored idempotently.
        let dup = Event::new(x.id, EventType::Start, d2 * DAY + 5_000, DeviceId("pc".into()));
        assert!(lib.record_event_raw(&dup).unwrap());
        assert!(!lib.record_event_raw(&dup).unwrap());

        let sum = lib.stats_daily_summary(d1, d2).unwrap();
        assert_eq!(sum.active_days, 2);
        assert_eq!(sum.days.len(), 2);
        assert_eq!(sum.days[0], DailyStat { day: d1, plays: 2, completes: 1, skips: 1, early_skips: 1, listened_ms: 212_000 });
        assert_eq!(sum.days[1], DailyStat { day: d2, plays: 2, completes: 0, skips: 1, early_skips: 0, listened_ms: 90_000 });
        assert_eq!(sum.total_plays, 4);
        assert_eq!(sum.total_completes, 1);
        assert_eq!(sum.total_skips, 2);
        assert_eq!(sum.total_early_skips, 1);
        assert_eq!(sum.total_listened_ms, 302_000);

        // Device-sync style SQL upsert (insert + update) and delete must also keep stats_daily exact.
        let sync_id = "00000000-0000-0000-0000-000000000099";
        let d3 = 20_002i64;
        lib.write(|tx| {
            tx.execute(
                "INSERT INTO event (id, ts, track_id, type, position_ms, context, device, actor)
                 VALUES (?1, ?2, ?3, 'complete', 200000, 'library', 'phone', NULL)
                 ON CONFLICT(id) DO UPDATE SET ts = excluded.ts, type = excluded.type, actor = excluded.actor",
                params![sync_id, d3 * DAY + 10_000, x.id.to_string()],
            )?;
            Ok(())
        })
        .unwrap();
        let sum = lib.stats_daily_summary(d1, d3).unwrap();
        assert_eq!(sum.active_days, 3);
        assert_eq!(sum.days[2], DailyStat { day: d3, plays: 0, completes: 1, skips: 0, early_skips: 0, listened_ms: 200_000 });

        // Sync update reclassifying event as guest removes its rollup contribution and prunes empty day.
        lib.write(|tx| {
            tx.execute(
                "INSERT INTO event (id, ts, track_id, type, position_ms, context, device, actor)
                 VALUES (?1, ?2, ?3, 'complete', 200000, 'library', 'phone', 'guest')
                 ON CONFLICT(id) DO UPDATE SET ts = excluded.ts, type = excluded.type, actor = excluded.actor",
                params![sync_id, d3 * DAY + 10_000, x.id.to_string()],
            )?;
            Ok(())
        })
        .unwrap();
        let sum = lib.stats_daily_summary(d1, d3).unwrap();
        assert_eq!(sum.active_days, 2);
        assert_eq!(sum.days.len(), 2);

        // Re-promote back to owner and then DELETE via sync.
        lib.write(|tx| {
            tx.execute("UPDATE event SET actor = NULL WHERE id = ?1", [sync_id])?;
            Ok(())
        })
        .unwrap();
        assert_eq!(lib.stats_daily_summary(d1, d3).unwrap().active_days, 3);
        lib.write(|tx| {
            tx.execute("DELETE FROM event WHERE id = ?1", [sync_id])?;
            Ok(())
        })
        .unwrap();
        let sum = lib.stats_daily_summary(d1, d3).unwrap();
        assert_eq!(sum.active_days, 2);
        assert_eq!(sum.total_listened_ms, 302_000);

        // A day with only a skip event (0 plays, 0 completes, 1 skip) must still count as active.
        let d4 = 20_003i64;
        let mut only_skip = Event::new(x.id, EventType::Skip, d4 * DAY + 30_000, DeviceId("pc".into()));
        only_skip.position_ms = Some(15_000);
        lib.record_event_raw(&only_skip).unwrap();
        let sum = lib.stats_daily_summary(d1, d4).unwrap();
        assert_eq!(sum.active_days, 3);
        assert_eq!(
            sum.days.last().copied(),
            Some(DailyStat { day: d4, plays: 0, completes: 0, skips: 1, early_skips: 1, listened_ms: 15_000 })
        );
    }

    #[test]
    fn a_period_has_its_plays_skips_and_time() {
        let lib = Library::open_in_memory().unwrap();
        let a = lib.upsert_artist(&Artist::new("Кино")).unwrap();
        let rel = lib.upsert_release(&Release::new("Группа крови", ArtistCredit::single("Кино", Some(a.id)))).unwrap();
        let x = song(&lib, &a, &rel, "Группа крови", 200_000, Codec::Flac);
        let y = song(&lib, &a, &rel, "Закрой за мной дверь", 180_000, Codec::Mp3);
        let t0 = 100 * DAY;
        for i in 0..3 {
            play(&lib, &x, t0 + i * 3_600_000, EventType::Complete, 200_000);
        }
        play(&lib, &y, t0 + 10 * 3_600_000, EventType::Skip, 10_000);
        // Outside the period.
        play(&lib, &y, t0 - 5 * DAY, EventType::Complete, 180_000);
        let r = lib.listening_report(t0, t0 + DAY, 10, 0).unwrap();
        assert_eq!((r.plays, r.completes, r.skips, r.early_skips, r.distinct_tracks), (4, 3, 1, 1, 2));
        assert_eq!(r.listened_ms, 3 * 200_000 + 10_000);
        assert_eq!(r.top_tracks[0].id, x.id);
        assert_eq!(r.top_tracks[0].plays, 3);
        assert_eq!(r.top_artists[0].name, "Кино");
        assert_eq!(r.top_artists[0].plays, 4);
        assert_eq!(r.top_albums[0].id, rel.id);
        assert_eq!(r.by_hour.iter().sum::<u32>(), 4);
        assert_eq!(r.by_hour[0], 1);
        assert_eq!(r.by_device, vec![("pc".to_owned(), 4)]);
        // Shifted by the local offset (+3 h).
        let r = lib.listening_report(t0, t0 + DAY, 10, 3 * 3600).unwrap();
        assert_eq!(r.by_hour[3], 1);
        assert_eq!(r.by_hour[13], 1);
    }

    #[test]
    fn youtube_recent_imports_are_excluded_from_by_hour_and_local_days_respect_tz() {
        let lib = Library::open_in_memory().unwrap();
        let a = lib.upsert_artist(&Artist::new("Кино")).unwrap();
        let rel = lib.upsert_release(&Release::new("Группа крови", ArtistCredit::single("Кино", Some(a.id)))).unwrap();
        let x = song(&lib, &a, &rel, "Группа крови", 200_000, Codec::Flac);
        let d_utc = 20_000i64;
        // Real play at 23:00 UTC on day 20_000 -> in UTC+2 that is 01:00 local on day 20_001!
        let late_utc = d_utc * DAY + 23 * 3_600_000;
        play(&lib, &x, late_utc, EventType::Complete, 200_000);
        // Synthetic YouTube recent import at 12:00 UTC on day 20_000 -> must NOT enter by_hour.
        let dev = DeviceId("import".into());
        let mut yt_s = Event::new(x.id, EventType::Start, d_utc * DAY + 12 * 3_600_000, dev.clone());
        yt_s.context_id = Some("import:youtube_recent".into());
        lib.record_event_raw(&yt_s).unwrap();
        let mut yt_c = Event::new(x.id, EventType::Complete, d_utc * DAY + 12 * 3_600_000 + 200_000, dev);
        yt_c.position_ms = Some(200_000);
        yt_c.context_id = Some("import:youtube_recent".into());
        lib.record_event_raw(&yt_c).unwrap();

        let rep = lib.listening_report(d_utc * DAY, (d_utc + 2) * DAY, 10, 2 * 3600).unwrap();
        assert_eq!(rep.plays, 2, "both plays count in total plays");
        assert_eq!(rep.listened_ms, 400_000, "both plays count in total listened_ms");
        assert_eq!(rep.by_hour.iter().sum::<u32>(), 1, "only real play enters Listening rhythm");
        assert_eq!(rep.by_hour[1], 1, "23:00 UTC + 2h = 01:00 local");

        let local = lib.stats_daily_local(d_utc, d_utc + 2, 2 * 3600).unwrap();
        assert_eq!(local.active_days, 2);
        assert_eq!(local.days[0].day, d_utc);
        assert_eq!(local.days[0].plays, 1);
        assert_eq!(local.days[1].day, d_utc + 1);
        assert_eq!(local.days[1].plays, 1);
        assert_eq!(local.days[1].listened_ms, 200_000);
    }

    /// A guest's plays are kept on the device, but never read: not in the
    /// history the recommendations learn from, not in what was played
    /// lately, not in a song's plays, not in the reports.
    #[test]
    fn guest_plays_never_enter_recs_recent_or_stats() {
        let lib = Library::open_in_memory().unwrap();
        let a = lib.upsert_artist(&Artist::new("Кино")).unwrap();
        let rel = lib.upsert_release(&Release::new("Группа крови", ArtistCredit::single("Кино", Some(a.id)))).unwrap();
        let x = song(&lib, &a, &rel, "Группа крови", 200_000, Codec::Flac);
        let y = song(&lib, &a, &rel, "Звезда по имени Солнце", 220_000, Codec::Flac);
        let t0 = 100 * DAY;
        play(&lib, &x, t0, EventType::Complete, 200_000);
        let snapshot = |lib: &Library| {
            (
                lib.listening_events().unwrap(),
                lib.recent_events(50).unwrap(),
                lib.track_stats(x.id).unwrap(),
                lib.track_stats(y.id).unwrap(),
                lib.all_track_stats().unwrap(),
                lib.count_events().unwrap(),
                lib.events_of_track(y.id, 10).unwrap(),
            )
        };
        let before = snapshot(&lib);
        let report = lib.listening_report(t0 - DAY, t0 + DAY, 10, 0).unwrap();
        for (k, t) in [&x, &y, &y].into_iter().enumerate() {
            for (ty, at) in [(EventType::Start, 0), (EventType::Complete, 200_000)] {
                let mut e = Event::new(t.id, ty, t0 + 3_600_000 * (k as i64 + 1) + i64::from(at), DeviceId("pc".into()));
                e.position_ms = Some(at);
                e.actor = Some(nikgob_core::settings::ApiActor::Guest);
                lib.record_event_raw(&e).unwrap();
            }
        }
        let n: i64 = lib.read(|c| Ok(c.query_row("SELECT count(*) FROM event", [], |r| r.get(0))?)).unwrap();
        assert_eq!(n, 8, "kept on the device");
        let after = snapshot(&lib);
        assert_eq!(after.0, before.0, "the history");
        assert_eq!(after.1, before.1, "played lately");
        assert_eq!((after.2.plays, after.2.completes), (before.2.plays, before.2.completes), "a song's plays");
        assert_eq!(after.3.plays, 0);
        assert_eq!(after.4.len(), before.4.len());
        assert_eq!(after.5, before.5);
        assert!(after.6.is_empty());
        let again = lib.listening_report(t0 - DAY, t0 + DAY, 10, 0).unwrap();
        assert_eq!((again.plays, again.completes, again.listened_ms), (report.plays, report.completes, report.listened_ms));
        assert_eq!(again.top_tracks.len(), report.top_tracks.len());
        assert_eq!(again.by_hour, report.by_hour);
    }

    #[test]
    fn a_song_loved_long_ago_and_not_lately_is_a_gem() {
        let lib = Library::open_in_memory().unwrap();
        let a = lib.upsert_artist(&Artist::new("A")).unwrap();
        let rel = lib.upsert_release(&Release::new("R", ArtistCredit::single("A", Some(a.id)))).unwrap();
        let old = song(&lib, &a, &rel, "Old", 100_000, Codec::Opus);
        let fresh = song(&lib, &a, &rel, "Fresh", 100_000, Codec::Opus);
        let rare = song(&lib, &a, &rel, "Rare", 100_000, Codec::Opus);
        let now = 400 * DAY;
        for i in 0..6 {
            play(&lib, &old, now - 200 * DAY + i, EventType::Complete, 100_000);
            play(&lib, &fresh, now - DAY + i, EventType::Complete, 100_000);
        }
        play(&lib, &rare, now - 200 * DAY, EventType::Complete, 100_000);
        let gems = lib.forgotten_gems(now - 90 * DAY, 5, 10).unwrap();
        assert_eq!(gems.iter().map(|g| g.id).collect::<Vec<_>>(), vec![old.id]);
        assert_eq!(gems[0].plays, 6);
        // A liked song played once long ago is one too.
        lib.like(LikeTarget::Track(rare.id)).unwrap();
        let gems = lib.forgotten_gems(now - 90 * DAY, 5, 10).unwrap();
        assert!(gems.iter().any(|g| g.id == rare.id && g.liked));
    }

    #[test]
    fn the_health_counts_files_by_format() {
        let lib = Library::open_in_memory().unwrap();
        let a = lib.upsert_artist(&Artist::new("A")).unwrap();
        let rel = lib.upsert_release(&Release::new("R", ArtistCredit::single("A", Some(a.id)))).unwrap();
        let one = song(&lib, &a, &rel, "One", 100_000, Codec::Flac);
        let two = song(&lib, &a, &rel, "Two", 100_000, Codec::Mp3);
        let three = song(&lib, &a, &rel, "Three", 100_000, Codec::Mp3);
        // Only timed lines count: a cached miss (`[]`), a plain text, weak
        // (guessed) times and a plain-only lookup do not.
        lib.put_lyrics_text(one.id, "lyricsplus", Some("[]")).unwrap();
        lib.put_lyrics_text(two.id, "genius", Some(r#"{"lines":[],"weak":false,"plain":"la"}"#)).unwrap();
        lib.put_lyrics_text(two.id, "recognized", Some(r#"{"lines":[{"text":"la"}],"weak":true,"plain":null}"#)).unwrap();
        lib.put_lyrics(one.id, None, Some("la"), false).unwrap();
        let h = lib.library_health(5).unwrap();
        assert_eq!((h.tracks, h.local_tracks, h.albums, h.artists), (3, 3, 1, 1));
        assert_eq!(h.local_bytes, 3_000);
        assert_eq!(h.local_ms, 300_000);
        assert_eq!(h.without_synced_lyrics, 3);
        lib.put_lyrics_text(three.id, "lyricsplus", Some(r#"[{"text":"la"}]"#)).unwrap();
        assert_eq!(lib.library_health(5).unwrap().without_synced_lyrics, 2, "timed lines count");
        assert_eq!(h.fake_lossless, 0);
        assert_eq!(h.masters_without_replica, 0);
        let mp3 = h.formats.iter().find(|f| f.group == "mp3").unwrap();
        assert_eq!((mp3.files, mp3.bytes), (2, 2_000));
        assert_eq!(h.formats.iter().find(|f| f.group == "lossless").map(|f| f.files), Some(1));
        assert_eq!(format_group("FLAC"), "lossless");
        assert_eq!(format_group("opus"), "opus");
        assert_eq!(format_group("xyz"), "other");
    }

    #[test]
    fn masters_without_replica_ignores_self_guest_and_unverified_receipts() {
        use nikgob_core::model::{Master, Replica};
        let lib = Library::open_in_memory().unwrap();
        let a = lib.upsert_artist(&Artist::new("A")).unwrap();
        let rel = lib.upsert_release(&Release::new("R", ArtistCredit::single("A", Some(a.id)))).unwrap();
        let t = song(&lib, &a, &rel, "One", 100_000, Codec::Flac);
        let hash = "a".repeat(64);
        let m = Master {
            track_id: t.id,
            codec: Codec::Flac,
            file_hash: hash.clone(),
            size_bytes: 1_000,
            origin: None,
            file_path: None,
            replicas: Vec::new(),
        };
        lib.put_master(&m).unwrap();
        assert_eq!(lib.library_health(5).unwrap().masters_without_replica, 1);

        // Self-receipt does not count as an off-device backup.
        let me = lib.device_id();
        lib.put_replica(&Replica { file_hash: hash.clone(), node_id: me, verified_at: Some(1) }).unwrap();
        assert_eq!(lib.library_health(5).unwrap().masters_without_replica, 1);

        // Guest peer and forgotten/unregistered peer do not count.
        lib.put_nodes(&[crate::NodeRow { id: "guest-1".into(), name: "Guest".into(), kind: "phone".into(), scope: "guest".into(), profile: "full".into(), ..Default::default() }]).unwrap();
        lib.put_replica(&Replica { file_hash: hash.clone(), node_id: "guest-1".into(), verified_at: Some(1) }).unwrap();
        lib.put_replica(&Replica { file_hash: hash.clone(), node_id: "forgotten-peer".into(), verified_at: Some(1) }).unwrap();
        assert_eq!(lib.library_health(5).unwrap().masters_without_replica, 1);

        // Unverified owner peer does not count.
        lib.put_nodes(&[crate::NodeRow { id: "owner-1".into(), name: "Pi".into(), kind: "pi".into(), scope: "owner".into(), profile: "full".into(), ..Default::default() }]).unwrap();
        lib.put_replica(&Replica { file_hash: hash.clone(), node_id: "owner-1".into(), verified_at: None }).unwrap();
        assert_eq!(lib.library_health(5).unwrap().masters_without_replica, 1);

        // Verified owner peer counts.
        lib.put_replica(&Replica { file_hash: hash.clone(), node_id: "owner-1".into(), verified_at: Some(2) }).unwrap();
        assert_eq!(lib.library_health(5).unwrap().masters_without_replica, 0);

        // Verified cloud replica also counts independently.
        let t2 = song(&lib, &a, &rel, "Two", 100_000, Codec::Flac);
        let hash2 = "b".repeat(64);
        lib.put_master(&Master { track_id: t2.id, file_hash: hash2.clone(), ..m }).unwrap();
        assert_eq!(lib.library_health(5).unwrap().masters_without_replica, 1);
        lib.put_replica(&Replica { file_hash: hash2, node_id: "cloud:gdrive".into(), verified_at: Some(3) }).unwrap();
        assert_eq!(lib.library_health(5).unwrap().masters_without_replica, 0);
    }
}
