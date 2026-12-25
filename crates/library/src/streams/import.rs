//! What the cold-start imports and the sync of the services need from the
//! library: listening history without duplicates,
//! "seen" tracks, keys that make a second import of the same file a no-op,
//! the tracks still waiting for their metadata, and a small cache.
//!
//! * History events are deduplicated by `(ts, track, type)` and get an id
//!   derived from the same triple ([`event_id`]), so importing a file twice,
//!   or on two devices, stores each play once.
//! * A history entry with an id in a service becomes a stream track (outside
//!   the library). One without (the old Spotify history has no uris) is
//!   matched by artist and title to a known track, else it becomes a "seen"
//!   track: a bare `track` row without any source, marked by an
//!   `external_id` row of the pseudo service [`SEEN_SERVICE`] whose remote id
//!   is the folded artist and title. The marker keeps it out of the library
//!   (see the module docs above) and finds it again on the next import.
//! * Import keys (`external_id` rows of the pseudo service `import`) remember
//!   what an export file created (a playlist by its name) or which track a
//!   video of it turned out to be (`youtube:<id>`), for the same reason.
//! * A song saved in a service's own library (YouTube Music's «music
//!   library songs») is no like: a row of the pseudo service
//!   [`SAVED_SERVICE`] marks its track, which teaches the recommendations
//!   and stays where it was (outside the library, if a stream). No pseudo
//!   service is ever returned by [`Library::external_ids`]: unknown
//!   services are skipped there.

use std::collections::{HashMap, HashSet, VecDeque};

use nikgob_core::model::{
    Event, EventId, EventType, LikeTarget, Palette, ReleaseId, Track, TrackId, UnixMs, Uuid,
};
use nikgob_core::streaming::{AlbumRef, ArtistRef, EntityKind, Service, StreamTrack};
use rusqlite::{Connection, OptionalExtension, params};

use super::{credit_for, linked, parse, refresh_in_library, release_for, upsert_stream_track_in};
use crate::catalog::upsert_track_in;
use crate::db::Library;
use crate::error::Result;
use crate::events::insert_event;
use crate::util::{meta_get, meta_set, sort_key};

/// Pseudo service of the marker of a "seen" track (no id in any service).
pub(crate) const SEEN_SERVICE: &str = "seen";
/// Pseudo service of the import keys.
const IMPORT_SERVICE: &str = "import";
/// Pseudo service of the marks of songs saved in a service's library.
pub(crate) const SAVED_SERVICE: &str = "saved";
/// One-time repair key for deduplicating overlapping Spotify Account Data
/// (`StreamingHistory_music_*.json`, minute-precision) vs Extended Streaming
/// History (`Streaming_History_Audio_*.json`, second-precision) plays.
const SPOTIFY_OVERLAP_REPAIR_KEY: &str = "spotify_history_overlap_dedup.v1";
const SPOTIFY_HISTORY_CTX: &str = "import:spotify_history";
const SPOTIFY_ACCOUNT_HISTORY_CTX: &str = "import:spotify_history_account";
const YOUTUBE_HISTORY_CTX: &str = "import:youtube_history";
const YOUTUBE_TAKEOUT_CTX: &str = "import:youtube_takeout";
const YOUTUBE_RECENT_CTX: &str = "import:youtube_recent";
const MINUTE_MS: i64 = 60_000;
const DAY_MS: i64 = 86_400_000;
/// Window (±5 min) within which a real local play deduplicates an exact-timestamp
/// YouTube Takeout play of the same song.
const YT_LOCAL_OVERLAP_MS: i64 = 5 * 60_000;
/// Sub-2 s rounding tolerance for deduplicating Takeout HTML (second precision)
/// against Takeout JSON (millisecond precision) for the same play.
const YT_TAKEOUT_DUP_MS: i64 = 2_000;
/// Account Data's `old_play` always marks plays >= 30s as `Complete`.
const ACCOUNT_COMPLETE_FLOOR_MS: u32 = 30_000;
/// Minimum Tier-1 (`>= 60s`) overlap matches required before Tier-2 (`< 60s`)
/// deduplicates legacy untagged Account Data rows on non-`seen` tracks.
const TIER2_MIN_EVIDENCE: usize = 5;

/// Every mark of a song saved in a service's library: the service, the
/// song's id there and its track (the user-data export).
pub(crate) fn saved_marks_in(conn: &rusqlite::Connection) -> Result<Vec<(String, String, String)>> {
    let mut stmt = conn.prepare_cached(
        "SELECT remote_id, local_id FROM external_id WHERE service = ?1 AND kind = 'track' ORDER BY remote_id, local_id",
    )?;
    let rows = stmt.query_map([SAVED_SERVICE], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    let mut out = Vec::new();
    for row in rows {
        let (key, track) = row?;
        if let Some((service, id)) = key.split_once(':') {
            out.push((service.to_owned(), id.to_owned(), track));
        }
    }
    Ok(out)
}

/// Marks `track` as the song `id` saved in `service`'s library (nothing for
/// a track the library lacks).
pub(crate) fn put_saved_mark_in(conn: &rusqlite::Connection, service: &str, id: &str, track: &str) -> Result<bool> {
    if !super::exists(conn, "track", track)? {
        return Ok(false);
    }
    set_key(conn, SAVED_SERVICE, EntityKind::Track, &format!("{service}:{id}"), track)?;
    Ok(true)
}

/// A library track as an import compares the songs of an export with it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MatchRow {
    pub id: TrackId,
    pub title: String,
    /// The credit line, then each credited artist and its aliases.
    pub artists: Vec<String>,
    pub album: Option<String>,
    pub has_local: bool,
    pub duration_ms: Option<u32>,
}
/// Prefix of the cache keys in `meta`.
pub(super) const CACHE_PREFIX: &str = "cache.";

/// `meta` key of [`Library::drop_imported_non_music`].
pub(crate) const NON_MUSIC_KEY: &str = "imported_non_music_entries_dropped.v1";

/// The cache key under which an import keeps what the services said a
/// video of an export is (its song, or `-`: none agrees).
fn song_cache_key(service: &str, id: &str) -> String {
    format!("{CACHE_PREFIX}import.song.{service}:{id}")
}

/// The entries of the playlists an import brought that the import of today
/// leaves out of a music playlist as no music, as `(entry, track, title,
/// playlist)`: a YouTube video with nothing that says it is music — no
/// file, no like, no mark of a saved song, never played (an import keeps
/// only the plays that are music), no id in another service and no song
/// of an import key; the services were asked for its song and none agrees
/// (every YouTube id of it cached as `-`); its title is known and says
/// nothing of music (`music_title`). A playlist synced both ways is left
/// alone: its service's playlist would lose them too.
fn imported_non_music_in(
    conn: &rusqlite::Connection,
    music_title: &dyn Fn(&str) -> bool,
) -> Result<Vec<(String, String, String, String)>> {
    let mut stmt = conn.prepare_cached(
        "SELECT e.id, t.id, t.title, p.name FROM playlist_entry e
           JOIN playlist p ON p.id = e.playlist_id
           JOIN track t ON t.id = e.track_id
          WHERE e.deleted = 0 AND p.deleted = 0
            AND p.id IN (SELECT local_id FROM external_id WHERE service = ?1 AND kind = 'playlist')
            AND NOT EXISTS (SELECT 1 FROM playlist_remote r WHERE r.playlist_id = p.id AND r.sync_mode = 'two_way')
            AND NOT EXISTS (SELECT 1 FROM source s WHERE s.track_id = t.id AND s.kind = 'local_file')
            AND NOT EXISTS (SELECT 1 FROM likes l WHERE l.target_kind = 'track' AND l.target_id = t.id
                               AND l.deleted = 0)
            AND NOT EXISTS (SELECT 1 FROM event v WHERE v.track_id = t.id)
            AND NOT EXISTS (SELECT 1 FROM external_id x WHERE x.kind = 'track' AND x.local_id = t.id
                               AND x.service NOT IN ('youtube', ?2))
            AND EXISTS (SELECT 1 FROM external_id x WHERE x.kind = 'track' AND x.local_id = t.id
                           AND x.service = 'youtube')
          ORDER BY p.seq, e.position, e.id",
    )?;
    let rows = stmt.query_map(params![IMPORT_SERVICE, SEEN_SERVICE], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?))
    })?;
    let rows: Vec<(String, String, String, String)> = rows.collect::<rusqlite::Result<_>>()?;
    let mut ids = conn.prepare_cached(
        "SELECT remote_id FROM external_id WHERE service = 'youtube' AND kind = 'track' AND local_id = ?1",
    )?;
    let mut out = Vec::new();
    for (entry, track, title, playlist) in rows {
        if title.trim().is_empty() || music_title(&title) {
            continue;
        }
        let videos: Vec<String> = ids.query_map([&track], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        // A video never looked up has its id for a title: unknown, it stays.
        if videos.iter().any(|v| title.trim() == v.as_str()) {
            continue;
        }
        let mut no_song = !videos.is_empty();
        for v in &videos {
            no_song &= meta_get(conn, &song_cache_key("youtube", v))?
                .is_some_and(|c| c.split_once('|').is_some_and(|(_, value)| value == "-"));
        }
        if no_song {
            out.push((entry, track, title, playlist));
        }
    }
    Ok(out)
}

/// FNV-1a over `bytes`, from `seed`.
fn fnv(seed: u64, bytes: &[u8]) -> u64 {
    let mut h = seed;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// The id of an imported event: a UUIDv8 hashed from `(ts, track, type)`,
/// the same on every run and every device.
pub fn event_id(ts: UnixMs, track: TrackId, kind: EventType) -> EventId {
    let key = format!("{ts}|{track}|{}", kind.as_str());
    hash_event_id(&key)
}

/// Deterministic UUIDv8 for the `ordinal`-th (1-based) daily-granularity
/// imported event of `track` on UTC `day`.
fn daily_event_id(day: i64, track: TrackId, kind: EventType, ordinal: usize) -> EventId {
    let key = format!("daily|{day}|{track}|{}|{ordinal}", kind.as_str());
    hash_event_id(&key)
}

fn hash_event_id(key: &str) -> EventId {
    let hi = fnv(0xcbf2_9ce4_8422_2325, key.as_bytes());
    let lo = fnv(0x6c62_272e_07bb_0142, key.as_bytes());
    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&hi.to_be_bytes());
    bytes[8..].copy_from_slice(&lo.to_be_bytes());
    bytes[6] = (bytes[6] & 0x0f) | 0x80; // version 8
    bytes[8] = (bytes[8] & 0x3f) | 0x80; // RFC 4122 variant
    EventId::from_uuid(Uuid::from_bytes(bytes))
}

/// Marker key of a seen track: service, folded artist and title.
fn seen_key(service: Service, artist: &str, title: &str) -> String {
    format!("{}:{}\u{1f}{}", service.as_str(), sort_key(artist), sort_key(title))
}

fn key_local(conn: &rusqlite::Connection, service: &str, kind: EntityKind, key: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT local_id FROM external_id WHERE service = ?1 AND kind = ?2 AND remote_id = ?3",
            params![service, kind.as_str(), key],
            |r| r.get(0),
        )
        .optional()?)
}

fn set_key(conn: &rusqlite::Connection, service: &str, kind: EntityKind, key: &str, local: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO external_id(service, kind, remote_id, local_id) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(service, kind, remote_id) DO UPDATE SET local_id = excluded.local_id",
        params![service, kind.as_str(), key, local],
    )?;
    Ok(())
}

/// A live track with this title whose credit is `artist` or starts with it.
fn by_name(conn: &rusqlite::Connection, artist: &str, title: &str) -> Result<Option<String>> {
    let artist = sort_key(artist);
    Ok(conn
        .query_row(
            "SELECT id FROM track
              WHERE title_key = ?1 AND deleted_at IS NULL
                AND (artist_key = ?2 OR substr(artist_key, 1, length(?2) + 2) = ?2 || ', ')
              ORDER BY has_local DESC, in_library DESC, seq LIMIT 1",
            params![sort_key(title), artist],
            |r| r.get(0),
        )
        .optional()?)
}

fn has_any_source(conn: &Connection, track: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM source WHERE track_id = ?1)",
        [track],
        |r| r.get(0),
    )?)
}

/// Primary artist key extracted from `artist_credit` JSON or `artist_display`,
/// folded via `sort_key` for song-identity matching across `seen` and Spotify tracks.
fn primary_artist_key(credit_json: &str, display: &str) -> String {
    if let Ok(credit) = serde_json::from_str::<nikgob_core::model::ArtistCredit>(credit_json)
        && let Some(first) = credit.0.first()
    {
        let k = sort_key(&first.name);
        if !k.is_empty() {
            return k;
        }
    }
    let head = display
        .split([',', '&'])
        .next()
        .unwrap_or(display)
        .trim();
    sort_key(head)
}

#[derive(Clone, Debug, Default)]
struct SpotifyTrackMeta {
    title_key: String,
    artist_key: String,
    recording_id: Option<String>,
    is_seen_only: bool,
}

impl SpotifyTrackMeta {
    fn same_song(&self, a: TrackId, other: &Self, b: TrackId) -> bool {
        if a == b {
            return true;
        }
        if self.recording_id.is_some() && self.recording_id == other.recording_id {
            return true;
        }
        !self.title_key.is_empty()
            && self.title_key == other.title_key
            && !self.artist_key.is_empty()
            && self.artist_key == other.artist_key
    }
}

fn load_track_meta(conn: &Connection, ids: impl IntoIterator<Item = TrackId>) -> Result<HashMap<TrackId, SpotifyTrackMeta>> {
    let mut out = HashMap::new();
    let mut stmt = conn.prepare_cached(
        "SELECT t.title_key, t.artist_credit, t.artist_display,
                (SELECT rl.recording FROM recording_link rl WHERE rl.track_id = t.id LIMIT 1),
                (EXISTS(SELECT 1 FROM external_id x WHERE x.kind = 'track' AND x.local_id = t.id AND x.service = ?2)
                 AND NOT EXISTS(SELECT 1 FROM source s WHERE s.track_id = t.id))
           FROM track t
          WHERE t.id = ?1",
    )?;
    for id in ids {
        if out.contains_key(&id) {
            continue;
        }
        let meta = stmt
            .query_row(params![id.to_string(), SEEN_SERVICE], |r| {
                let title_key: String = r.get(0)?;
                let credit: String = r.get(1)?;
                let display: String = r.get(2)?;
                let recording_id: Option<String> = r.get(3)?;
                let is_seen_only: bool = r.get(4)?;
                Ok(SpotifyTrackMeta {
                    title_key,
                    artist_key: primary_artist_key(&credit, &display),
                    recording_id,
                    is_seen_only,
                })
            })
            .optional()?
            .unwrap_or_default();
        out.insert(id, meta);
    }
    Ok(out)
}

/// Resolves every `TrackId` in `ids` to all live `TrackId`s in the database
/// representing the same song: itself, any `recording_link` sibling, and any
/// live track with matching non-empty `(title_key, primary_artist_key)`.
fn find_equivalent_tracks_in(
    conn: &Connection,
    ids: impl IntoIterator<Item = TrackId>,
) -> Result<HashMap<TrackId, HashSet<TrackId>>> {
    let mut unique = Vec::new();
    let mut seen = HashSet::new();
    for id in ids {
        if seen.insert(id) {
            unique.push(id);
        }
    }
    let meta = load_track_meta(conn, unique.iter().copied())?;
    let mut rec_stmt = conn.prepare_cached(
        "SELECT b.track_id
           FROM recording_link a
           JOIN recording_link b ON b.recording = a.recording
          WHERE a.track_id = ?1",
    )?;
    let mut title_stmt = conn.prepare_cached(
        "SELECT id, artist_credit, artist_display
           FROM track
          WHERE title_key = ?1 AND deleted_at IS NULL",
    )?;
    let mut out = HashMap::with_capacity(unique.len());
    for id in unique {
        let mut set = HashSet::from([id]);
        {
            let rows = rec_stmt.query_map([id.to_string()], |r| r.get::<_, String>(0))?;
            for row in rows {
                if let Ok(sib) = parse::<TrackId>(&row?) {
                    set.insert(sib);
                }
            }
        }
        if let Some(m) = meta.get(&id)
            && !m.title_key.is_empty()
            && !m.artist_key.is_empty()
        {
            let rows = title_stmt.query_map([&m.title_key], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
            })?;
            for row in rows {
                let (cand_str, credit, display) = row?;
                if primary_artist_key(&credit, &display) == m.artist_key
                    && let Ok(sib) = parse::<TrackId>(&cand_str)
                {
                    set.insert(sib);
                }
            }
        }
        out.insert(id, set);
    }
    Ok(out)
}

#[derive(Clone, Debug)]
struct StoredSpotifyPlay {
    start_id: Option<String>,
    end_id: String,
    track_id: TrackId,
    end_ts: i64,
    ms_played: u32,
    end_type: EventType,
    is_account_ctx: bool,
}

impl StoredSpotifyPlay {
    fn can_be_account(&self) -> bool {
        self.end_ts.rem_euclid(MINUTE_MS) == 0
            && (self.is_account_ctx
                || self.ms_played < ACCOUNT_COMPLETE_FLOOR_MS
                || self.end_type == EventType::Complete)
    }

    fn strictly_richer_than(
        &self,
        e_meta: &SpotifyTrackMeta,
        other: &Self,
        a_meta: &SpotifyTrackMeta,
    ) -> bool {
        if self.is_account_ctx {
            return false;
        }
        other.is_account_ctx
            || self.end_ts.rem_euclid(MINUTE_MS) != 0
            || (a_meta.is_seen_only && !e_meta.is_seen_only)
            || (other.end_type == EventType::Complete && self.end_type == EventType::Skip)
    }
}

/// Loads imported Spotify `(Start, Complete|Skip)` play pairs from `event`
/// (optionally restricted to `end_ts` inside `window`). Richer end events
/// (Extended / non-`:00` / `Skip`) claim shared `Start` events first so a
/// `:00` `Skip` vs `Complete` collision on the same `track_id` never deletes
/// the surviving Extended play's `Start` row.
fn load_stored_spotify_plays(
    conn: &Connection,
    window: Option<(i64, i64)>,
) -> Result<Vec<StoredSpotifyPlay>> {
    let mut ends: Vec<(String, i64, TrackId, EventType, u32, bool)> = Vec::new();
    let mut min_start_ts = i64::MAX;
    let mut max_start_ts = i64::MIN;
    {
        let mut stmt = if window.is_some() {
            conn.prepare_cached(
                "SELECT id, ts, track_id, type, position_ms, context_id
                   FROM event
                  WHERE device = 'import'
                    AND source_kind = 'spotify'
                    AND context_id IN (?1, ?2)
                    AND type IN ('complete', 'skip')
                    AND position_ms IS NOT NULL
                    AND ts >= ?3 AND ts <= ?4
                  ORDER BY ts, id",
            )?
        } else {
            conn.prepare_cached(
                "SELECT id, ts, track_id, type, position_ms, context_id
                   FROM event
                  WHERE device = 'import'
                    AND source_kind = 'spotify'
                    AND context_id IN (?1, ?2)
                    AND type IN ('complete', 'skip')
                    AND position_ms IS NOT NULL
                  ORDER BY ts, id",
            )?
        };
        let map_row = |r: &rusqlite::Row<'_>| {
            let id: String = r.get(0)?;
            let ts: i64 = r.get(1)?;
            let track_str: String = r.get(2)?;
            let kind_str: String = r.get(3)?;
            let pos: i64 = r.get(4)?;
            let ctx: String = r.get(5)?;
            Ok((id, ts, track_str, kind_str, pos, ctx))
        };
        let rows: Vec<_> = match window {
            Some((lo, hi)) => stmt
                .query_map(
                    params![SPOTIFY_HISTORY_CTX, SPOTIFY_ACCOUNT_HISTORY_CTX, lo, hi],
                    map_row,
                )?
                .collect::<rusqlite::Result<_>>()?,
            None => stmt
                .query_map(params![SPOTIFY_HISTORY_CTX, SPOTIFY_ACCOUNT_HISTORY_CTX], map_row)?
                .collect::<rusqlite::Result<_>>()?,
        };
        for (id, ts, track_str, kind_str, pos, ctx) in rows {
            let Ok(track_id) = parse::<TrackId>(&track_str) else { continue };
            let Some(end_type) = EventType::parse(&kind_str) else { continue };
            let ms = u32::try_from(pos.max(0)).unwrap_or(u32::MAX);
            let start_ts = ts.saturating_sub(i64::from(ms));
            min_start_ts = min_start_ts.min(start_ts);
            max_start_ts = max_start_ts.max(start_ts);
            ends.push((id, ts, track_id, end_type, ms, ctx == SPOTIFY_ACCOUNT_HISTORY_CTX));
        }
    }
    if ends.is_empty() {
        return Ok(Vec::new());
    }

    let mut starts: HashMap<(TrackId, i64), VecDeque<String>> = HashMap::new();
    {
        let mut stmt = conn.prepare_cached(
            "SELECT id, ts, track_id
               FROM event
              WHERE device = 'import'
                AND source_kind = 'spotify'
                AND context_id IN (?1, ?2)
                AND type = 'start'
                AND ts >= ?3 AND ts <= ?4
              ORDER BY ts, id",
        )?;
        let rows = stmt.query_map(
            params![SPOTIFY_HISTORY_CTX, SPOTIFY_ACCOUNT_HISTORY_CTX, min_start_ts, max_start_ts],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?)),
        )?;
        for row in rows {
            let (id, ts, track_str) = row?;
            let Ok(track_id) = parse::<TrackId>(&track_str) else { continue };
            starts.entry((track_id, ts)).or_default().push_back(id);
        }
    }

    // Assign shared `start` rows to richer (Extended / non-:00 / Skip) end
    // rows first so removing a duplicate Account `complete` row never deletes
    // a shared Extended `start` row.
    ends.sort_by_key(|(_, ts, _, kind, _, is_acct)| {
        (
            *is_acct,
            ts.rem_euclid(MINUTE_MS) == 0,
            *kind != EventType::Skip,
            *ts,
        )
    });

    let mut out = Vec::with_capacity(ends.len());
    for (end_id, end_ts, track_id, end_type, ms_played, is_account_ctx) in ends {
        let start_ts = end_ts.saturating_sub(i64::from(ms_played));
        let start_id = starts
            .get_mut(&(track_id, start_ts))
            .and_then(VecDeque::pop_front);
        out.push(StoredSpotifyPlay {
            start_id,
            end_id,
            track_id,
            end_ts,
            ms_played,
            end_type,
            is_account_ctx,
        });
    }
    Ok(out)
}

/// Drops a `seen`-only placeholder track when it no longer has any events,
/// sources, likes, or playlist entries (left behind after upgrading/removing
/// duplicate Account Data plays).
fn drop_orphan_seen_track_in(conn: &Connection, track_id: TrackId) -> Result<()> {
    let tid = track_id.to_string();
    let orphan: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM track WHERE id = ?1)
            AND EXISTS(SELECT 1 FROM external_id WHERE kind = 'track' AND local_id = ?1 AND service = ?2)
            AND NOT EXISTS(SELECT 1 FROM source WHERE track_id = ?1)
            AND NOT EXISTS(SELECT 1 FROM event WHERE track_id = ?1)
            AND NOT EXISTS(SELECT 1 FROM likes WHERE target_kind = 'track' AND target_id = ?1 AND deleted = 0)
            AND NOT EXISTS(SELECT 1 FROM playlist_entry WHERE track_id = ?1 AND deleted = 0)",
        params![&tid, SEEN_SERVICE],
        |r| r.get(0),
    )?;
    if !orphan {
        return Ok(());
    }
    let artists: Vec<String> = {
        let mut stmt = conn.prepare_cached("SELECT artist_id FROM track_artist WHERE track_id = ?1")?;
        let rows = stmt.query_map([&tid], |r| r.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    conn.execute("DELETE FROM external_id WHERE kind = 'track' AND local_id = ?1", [&tid])?;
    conn.execute("DELETE FROM track_artist WHERE track_id = ?1", [&tid])?;
    conn.execute("DELETE FROM track WHERE id = ?1", [&tid])?;
    for a in artists {
        crate::repairs::drop_orphan_artist_in(conn, &a)?;
    }
    Ok(())
}

/// Rebuilds `stats_daily` from the cleaned `event` log.
fn rebuild_stats_daily_in(conn: &Connection) -> Result<()> {
    conn.execute("DELETE FROM stats_daily", [])?;
    conn.execute(
        "INSERT OR REPLACE INTO stats_daily (day, plays, completes, skips, early_skips, listened_ms)
         SELECT
             e.ts / 86400000 AS day,
             coalesce(SUM(e.type = 'start'), 0) AS plays,
             coalesce(SUM(e.type = 'complete'), 0) AS completes,
             coalesce(SUM(e.type = 'skip'), 0) AS skips,
             coalesce(SUM(e.type = 'skip' AND coalesce(e.position_ms, 0) < 30000), 0) AS early_skips,
             coalesce(SUM(
                 CASE
                     WHEN e.type = 'complete' THEN MAX(0, coalesce(t.duration_ms, e.position_ms, 0))
                     WHEN e.type = 'skip' THEN MAX(0, coalesce(e.position_ms, 0))
                     ELSE 0
                 END
             ), 0) AS listened_ms
         FROM event e
         LEFT JOIN track t ON t.id = e.track_id
         WHERE coalesce(e.actor, 'owner') <> 'guest'
           AND e.type IN ('start', 'complete', 'skip')
         GROUP BY day",
        [],
    )?;
    Ok(())
}

fn dedup_spotify_history_overlap_in(tx: &Connection) -> Result<(usize, usize)> {
    let plays = load_stored_spotify_plays(tx, None)?;
    if plays.len() < 2 {
        return Ok((0, 0));
    }
    let meta = load_track_meta(tx, plays.iter().map(|p| p.track_id))?;
    let mut ext_buckets: HashMap<(u32, i64), Vec<usize>> = HashMap::new();
    for (idx, p) in plays.iter().enumerate() {
        if !p.is_account_ctx {
            ext_buckets
                .entry((p.ms_played, p.end_ts.div_euclid(MINUTE_MS)))
                .or_default()
                .push(idx);
        }
    }

    let mut consumed = vec![false; plays.len()];
    let mut to_delete: Vec<usize> = Vec::new();
    let mut tier1_matches = 0usize;
    let mut min_window_ts = i64::MAX;
    let mut max_window_ts = i64::MIN;

    let find_match = |a_idx: usize, consumed: &[bool]| -> Option<usize> {
        let a = &plays[a_idx];
        let a_meta = &meta[&a.track_id];
        let m = a.end_ts.div_euclid(MINUTE_MS);
        // Priority 1: floor minute (or exact :00 match); Priority 2: ceil minute.
        for (bucket, require_non_zero_sec) in [(m, false), (m - 1, true)] {
            if let Some(cands) = ext_buckets.get(&(a.ms_played, bucket)) {
                for &e_idx in cands {
                    if e_idx == a_idx || consumed[e_idx] {
                        continue;
                    }
                    let e = &plays[e_idx];
                    if require_non_zero_sec && e.end_ts.rem_euclid(MINUTE_MS) == 0 {
                        continue;
                    }
                    let e_meta = &meta[&e.track_id];
                    if a_meta.same_song(a.track_id, e_meta, e.track_id)
                        && e.strictly_richer_than(e_meta, a, a_meta)
                    {
                        return Some(e_idx);
                    }
                }
            }
        }
        None
    };

    // Tier 1 (`ms_played >= 60_000`): physically impossible for two genuine
    // >= 60 s plays of the same song to end within < 60 s with identical ms.
    let mut tier1_cands: Vec<usize> = plays
        .iter()
        .enumerate()
        .filter(|(_, p)| p.can_be_account() && p.ms_played >= 60_000)
        .map(|(i, _)| i)
        .collect();
    tier1_cands.sort_by_key(|&i| {
        let p = &plays[i];
        (!p.is_account_ctx, !meta[&p.track_id].is_seen_only, p.end_ts)
    });
    for a_idx in tier1_cands {
        if consumed[a_idx] {
            continue;
        }
        if let Some(e_idx) = find_match(a_idx, &consumed) {
            consumed[a_idx] = true;
            consumed[e_idx] = true;
            to_delete.push(a_idx);
            tier1_matches += 1;
            let ts = plays[a_idx].end_ts;
            min_window_ts = min_window_ts.min(ts);
            max_window_ts = max_window_ts.max(ts);
        }
    }

    // Tier 2 (`ms_played < 60_000`): run for explicitly tagged/seen Account
    // rows, or for legacy untagged rows strictly inside a Tier-1-proven
    // overlap window (`>= TIER2_MIN_EVIDENCE` matches).
    let mut tier2_cands: Vec<usize> = plays
        .iter()
        .enumerate()
        .filter(|&(i, p)| {
            if consumed[i] || !p.can_be_account() || p.ms_played >= 60_000 {
                return false;
            }
            p.is_account_ctx
                || meta[&p.track_id].is_seen_only
                || (tier1_matches >= TIER2_MIN_EVIDENCE
                    && p.end_ts >= min_window_ts.saturating_sub(DAY_MS)
                    && p.end_ts <= max_window_ts.saturating_add(DAY_MS))
        })
        .map(|(i, _)| i)
        .collect();
    tier2_cands.sort_by_key(|&i| {
        let p = &plays[i];
        (!p.is_account_ctx, !meta[&p.track_id].is_seen_only, p.end_ts)
    });
    for a_idx in tier2_cands {
        if consumed[a_idx] {
            continue;
        }
        if let Some(e_idx) = find_match(a_idx, &consumed) {
            consumed[a_idx] = true;
            consumed[e_idx] = true;
            to_delete.push(a_idx);
        }
    }

    if to_delete.is_empty() {
        return Ok((0, 0));
    }

    let mut touched_seen: HashSet<TrackId> = HashSet::new();
    for &a_idx in &to_delete {
        let p = &plays[a_idx];
        if let Some(sid) = &p.start_id {
            tx.execute("DELETE FROM event WHERE id = ?1", [sid])?;
        }
        tx.execute("DELETE FROM event WHERE id = ?1", [&p.end_id])?;
        if meta[&p.track_id].is_seen_only {
            touched_seen.insert(p.track_id);
        }
    }
    for tid in touched_seen {
        drop_orphan_seen_track_in(tx, tid)?;
    }
    rebuild_stats_daily_in(tx)?;
    crate::events::edited();
    let n = to_delete.len();
    Ok((n, n))
}

impl Library {
    /// The library tracks of stream tracks, created (outside the library)
    /// only when missing. Unlike [`Self::upsert_stream_tracks`], a track the
    /// library knows by its remote id keeps its metadata: an export file has
    /// less of it than the service gave earlier. When a `seen`-only placeholder
    /// track from an earlier Account Data import matches `(service, artist, title)`,
    /// it is upgraded in place so Extended and Account Data plays share one track.
    pub fn ensure_stream_tracks(&self, tracks: &[StreamTrack]) -> Result<Vec<TrackId>> {
        self.write(|tx| {
            tracks
                .iter()
                .map(|t| match linked(tx, "track", t.id.service, EntityKind::Track, &t.id.id)? {
                    Some(id) => parse(&id),
                    None => {
                        let artist = t.artists.first().map(|a| a.name.as_str()).unwrap_or("");
                        let seen_target = if !artist.is_empty() && !t.title.trim().is_empty() {
                            let key = seen_key(t.id.service, artist, &t.title);
                            match key_local(tx, SEEN_SERVICE, EntityKind::Track, &key)? {
                                Some(id) if super::exists(tx, "track", &id)? && !has_any_source(tx, &id)? => {
                                    tx.execute(
                                        "DELETE FROM external_id WHERE service = ?1 AND kind = 'track' AND local_id = ?2",
                                        params![SEEN_SERVICE, &id],
                                    )?;
                                    Some(parse(&id)?)
                                }
                                _ => None,
                            }
                        } else {
                            None
                        };
                        upsert_stream_track_in(self, tx, t, seen_target)
                    }
                })
                .collect()
        })
    }

    /// A live track called `title` by `artist` (or a credit that starts with
    /// it), local files first.
    pub fn track_by_name(&self, artist: &str, title: &str) -> Result<Option<TrackId>> {
        self.read(|c| by_name(c, artist, title)?.map(|s| parse(&s)).transpose())
    }

    /// The track of a history entry without a remote id: a known track of
    /// that name, else the seen track made for it earlier, else a new seen
    /// track (no source, outside the library; see the module docs).
    pub fn seen_track_by_name(
        &self,
        service: Service,
        artist: &str,
        title: &str,
        album: Option<&str>,
    ) -> Result<TrackId> {
        self.write(|tx| {
            let key = seen_key(service, artist, title);
            if let Some(id) = key_local(tx, SEEN_SERVICE, EntityKind::Track, &key)?
                && super::exists(tx, "track", &id)?
            {
                return parse(&id);
            }
            if let Some(id) = by_name(tx, artist, title)? {
                return parse(&id);
            }
            let artists = [ArtistRef::new(None, artist)];
            let credit = credit_for(tx, &artists)?;
            let release: Option<ReleaseId> = album
                .filter(|a| !a.trim().is_empty())
                .map(|a| release_for(tx, &AlbumRef::new(None, a), &artists))
                .transpose()?;
            let mut track = Track::new(title.to_owned(), credit);
            track.release_id = release;
            let id = upsert_track_in(tx, &track)?.id;
            let tid = id.to_string();
            set_key(tx, SEEN_SERVICE, EntityKind::Track, &key, &tid)?;
            tx.execute("UPDATE track SET in_library = 0 WHERE id = ?1", [&tid])?;
            refresh_in_library(tx, &tid)?;
            Ok(id)
        })
    }

    /// Stores imported events, skipping every one whose `(ts, track, type)`
    /// is stored already (whatever its id). Returns how many were new.
    pub fn import_events(&self, events: &[Event]) -> Result<usize> {
        self.write(|tx| {
            let mut new = 0;
            for e in events {
                let known: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM event WHERE track_id = ?1 AND ts = ?2 AND type = ?3)",
                    params![e.track_id.to_string(), e.ts, e.event_type.as_str()],
                    |r| r.get(0),
                )?;
                if !known && insert_event(tx, e)? {
                    new += 1;
                }
            }
            Ok(new)
        })
    }

    /// Stores imported Spotify plays `(start, end, minute_precision)` while
    /// preventing overlap double-counting between Account Data (`Minute`,
    /// `:00`-truncated `endTime`) and Extended Streaming History (`Exact`,
    /// second-precision `ts`) regardless of import order:
    /// - Importing Account Data after Extended skips coarse plays that match
    ///   an existing exact play 1-to-1 (same song, exact `ms_played`, minute
    ///   rounding window).
    /// - Importing Extended after Account Data upgrades/replaces the matching
    ///   coarse Account `(start, end)` pair in place with the richer Extended
    ///   pair and cleans up any orphaned `seen`-only placeholder tracks.
    /// Returns the number of newly added plays (upgrades do not double-count).
    pub fn import_spotify_plays(&self, plays: &[(Event, Option<Event>, bool)]) -> Result<usize> {
        if plays.is_empty() {
            return Ok(0);
        }
        self.write(|tx| {
            let mut min_end = i64::MAX;
            let mut max_end = i64::MIN;
            for (s, e, _) in plays {
                let ts = e.as_ref().map_or(s.ts, |end| end.ts);
                min_end = min_end.min(ts);
                max_end = max_end.max(ts);
            }
            let window = (
                min_end.saturating_sub(2 * MINUTE_MS),
                max_end.saturating_add(2 * MINUTE_MS),
            );
            let mut stored = load_stored_spotify_plays(tx, Some(window))?;
            let all_track_ids = stored
                .iter()
                .map(|p| p.track_id)
                .chain(plays.iter().map(|(s, _, _)| s.track_id));
            let meta = load_track_meta(tx, all_track_ids)?;

            let mut exact_buckets: HashMap<(u32, i64), Vec<usize>> = HashMap::new();
            let mut coarse_buckets: HashMap<(u32, i64), Vec<usize>> = HashMap::new();
            for (idx, p) in stored.iter().enumerate() {
                let b = p.end_ts.div_euclid(MINUTE_MS);
                if p.can_be_account() {
                    coarse_buckets.entry((p.ms_played, b)).or_default().push(idx);
                }
                if !p.is_account_ctx {
                    exact_buckets.entry((p.ms_played, b)).or_default().push(idx);
                }
            }
            let mut consumed = vec![false; stored.len()];
            let mut exists_stmt = tx.prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM event WHERE track_id = ?1 AND ts = ?2 AND type = ?3)",
            )?;
            let mut new_plays = 0usize;
            let mut upgraded_any = false;
            let mut orphan_seen: HashSet<TrackId> = HashSet::new();

            for (start_ev, end_ev, minute_precision) in plays {
                let tid_str = start_ev.track_id.to_string();
                let start_known: bool = exists_stmt.query_row(
                    params![&tid_str, start_ev.ts, start_ev.event_type.as_str()],
                    |r| r.get(0),
                )?;
                let end_known: bool = match end_ev {
                    Some(end) => exists_stmt.query_row(
                        params![&tid_str, end.ts, end.event_type.as_str()],
                        |r| r.get(0),
                    )?,
                    None => true,
                };
                if start_known && end_known {
                    continue;
                }

                let inc_meta = &meta[&start_ev.track_id];
                if *minute_precision {
                    // Account Data play: skip if an exact Extended play already covers it.
                    if let Some(end) = end_ev
                        && end.ts.rem_euclid(MINUTE_MS) == 0
                        && let Some(ms) = end.position_ms
                    {
                        let m = end.ts.div_euclid(MINUTE_MS);
                        let mut matched_exact = None;
                        'search_exact: for (bucket, require_non_zero_sec) in [(m, false), (m - 1, true)] {
                            if let Some(cands) = exact_buckets.get(&(ms, bucket)) {
                                for &e_idx in cands {
                                    if consumed[e_idx] {
                                        continue;
                                    }
                                    let e = &stored[e_idx];
                                    if require_non_zero_sec && e.end_ts.rem_euclid(MINUTE_MS) == 0 {
                                        continue;
                                    }
                                    let e_meta = &meta[&e.track_id];
                                    if inc_meta.same_song(start_ev.track_id, e_meta, e.track_id) {
                                        matched_exact = Some(e_idx);
                                        break 'search_exact;
                                    }
                                }
                            }
                        }
                        if let Some(e_idx) = matched_exact {
                            consumed[e_idx] = true;
                            continue;
                        }
                    }
                    if insert_event(tx, start_ev)? {
                        new_plays += 1;
                        if let Some(end) = end_ev {
                            let _ = insert_event(tx, end)?;
                            let idx = stored.len();
                            let ms = end.position_ms.unwrap_or(0);
                            stored.push(StoredSpotifyPlay {
                                start_id: Some(start_ev.id.to_string()),
                                end_id: end.id.to_string(),
                                track_id: start_ev.track_id,
                                end_ts: end.ts,
                                ms_played: ms,
                                end_type: end.event_type,
                                is_account_ctx: true,
                            });
                            consumed.push(false);
                            coarse_buckets
                                .entry((ms, end.ts.div_euclid(MINUTE_MS)))
                                .or_default()
                                .push(idx);
                        }
                    }
                    continue;
                }

                // Extended play: upgrade any matching coarse Account Data play in place.
                let mut upgraded = false;
                if let Some(end) = end_ev
                    && let Some(ms) = end.position_ms
                {
                    let floor_m = end.ts.div_euclid(MINUTE_MS);
                    let has_sec = end.ts.rem_euclid(MINUTE_MS) != 0;
                    let buckets: &[(i64, bool)] = if has_sec {
                        &[(floor_m, false), (floor_m + 1, false)]
                    } else {
                        &[(floor_m, true)]
                    };
                    let mut matched_coarse = None;
                    'search_coarse: for &(bucket, need_richer_marker) in buckets {
                        if let Some(cands) = coarse_buckets.get(&(ms, bucket)) {
                            for &a_idx in cands {
                                if consumed[a_idx] {
                                    continue;
                                }
                                let a = &stored[a_idx];
                                let a_meta = &meta[&a.track_id];
                                if !inc_meta.same_song(start_ev.track_id, a_meta, a.track_id) {
                                    continue;
                                }
                                let richer = !need_richer_marker
                                    || a.is_account_ctx
                                    || (a_meta.is_seen_only && !inc_meta.is_seen_only)
                                    || (a.end_type == EventType::Complete && end.event_type == EventType::Skip);
                                if richer {
                                    matched_coarse = Some(a_idx);
                                    break 'search_coarse;
                                }
                            }
                        }
                    }
                    if let Some(a_idx) = matched_coarse {
                        consumed[a_idx] = true;
                        let old = &stored[a_idx];
                        if let Some(sid) = &old.start_id {
                            tx.execute("DELETE FROM event WHERE id = ?1", [sid])?;
                        }
                        tx.execute("DELETE FROM event WHERE id = ?1", [&old.end_id])?;
                        if meta[&old.track_id].is_seen_only && old.track_id != start_ev.track_id {
                            orphan_seen.insert(old.track_id);
                        }
                        upgraded = true;
                        upgraded_any = true;
                    }
                }

                let inserted_start = insert_event(tx, start_ev)?;
                if let Some(end) = end_ev {
                    let end_known: bool = exists_stmt.query_row(
                        params![&tid_str, end.ts, end.event_type.as_str()],
                        |r| r.get(0),
                    )?;
                    if !end_known {
                        let _ = insert_event(tx, end)?;
                    }
                    let idx = stored.len();
                    let ms = end.position_ms.unwrap_or(0);
                    stored.push(StoredSpotifyPlay {
                        start_id: Some(start_ev.id.to_string()),
                        end_id: end.id.to_string(),
                        track_id: start_ev.track_id,
                        end_ts: end.ts,
                        ms_played: ms,
                        end_type: end.event_type,
                        is_account_ctx: false,
                    });
                    consumed.push(false);
                    exact_buckets
                        .entry((ms, end.ts.div_euclid(MINUTE_MS)))
                        .or_default()
                        .push(idx);
                }
                if inserted_start && !upgraded {
                    new_plays += 1;
                }
            }
            drop(exists_stmt);
            for tid in orphan_seen {
                drop_orphan_seen_track_in(tx, tid)?;
            }
            if upgraded_any {
                crate::events::edited();
            }
            Ok(new_plays)
        })
    }

    /// One-time repair (`spotify_history_overlap_dedup.v1`): removes coarse
    /// minute-precision Spotify Account Data plays that duplicate second-precision
    /// Extended Streaming History plays already stored in the database, cleans up
    /// orphaned `seen`-only placeholder tracks, and rebuilds `stats_daily` while
    /// keeping every legitimate repeat play and non-overlapping Account Data play.
    pub fn dedup_spotify_history_overlap(&self) -> Result<usize> {
        Ok(self
            .repair(SPOTIFY_OVERLAP_REPAIR_KEY, |tx| dedup_spotify_history_overlap_in(tx))?
            .unwrap_or(0))
    }

    /// Stores exact-timestamp YouTube / YouTube Music Takeout plays `(start, end)`
    /// with full order-independent deduplication:
    /// - Canonicalizes equivalent HTML (second-precision `.000`) and JSON
    ///   (millisecond-precision) representations within the batch before DB
    ///   matching, preserving the higher-precision timestamp so repeated
    ///   imports of combined HTML+JSON exports add zero duplicates.
    /// - Skips plays already covered 1-to-1 by a real local non-guest `start`
    ///   event of the same song (exact timestamp or within ±5 minutes
    ///   `300_000 ms`), consuming each local event once so a single local play
    ///   never suppresses a legitimate repeat listen.
    /// - Upgrades synthetic day-granularity `FEmusic_history`
    ///   (`import:youtube_recent`) `(start, complete)` pairs 1-to-1 on the same
    ///   `(song, utc_day)` in place with the exact Takeout timestamps (restoring
    ///   accurate hourly rhythm and rebuilding `stats_daily` when upgraded).
    ///
    /// Returns the number of newly added plays (in-place upgrades of
    /// `import:youtube_recent` do not double-count).
    pub fn import_youtube_takeout_plays(&self, plays: &[(Event, Option<Event>)]) -> Result<usize> {
        let mut claimed_local = HashMap::new();
        self.import_youtube_takeout_plays_with_claimed(plays, &mut claimed_local)
    }

    /// Same as [`Self::import_youtube_takeout_plays`], carrying `claimed_local`
    /// (`local_event_id -> ts`) across neighboring transaction batches so a
    /// local play near a batch boundary (e.g., UTC midnight) is never matched
    /// twice across separate transactions.
    pub fn import_youtube_takeout_plays_with_claimed(
        &self,
        plays: &[(Event, Option<Event>)],
        claimed_local: &mut HashMap<String, i64>,
    ) -> Result<usize> {
        if plays.is_empty() {
            return Ok(0);
        }
        struct StoredTakeoutStart {
            track_id: TrackId,
            ts: i64,
            consumed: bool,
        }
        struct StoredLocalStart {
            id: String,
            track_id: TrackId,
            ts: i64,
            consumed: bool,
        }
        struct StoredRecentPlay {
            start_id: String,
            end_id: Option<String>,
            track_id: TrackId,
            day: i64,
            consumed: bool,
        }
        struct RecentComplete {
            id: String,
            ts: i64,
            pos_ms: Option<i64>,
            used: bool,
        }
        let (new_plays, newly_claimed) = self.write(|tx| {
            let equiv = find_equivalent_tracks_in(tx, plays.iter().map(|(s, _)| s.track_id))?;
            let mut ranges: HashMap<TrackId, (i64, i64)> = HashMap::new();
            for (start, end) in plays {
                let day = start.ts.div_euclid(DAY_MS);
                let lo = day.saturating_mul(DAY_MS).saturating_sub(YT_LOCAL_OVERLAP_MS);
                let mut hi = day
                    .saturating_add(1)
                    .saturating_mul(DAY_MS)
                    .saturating_add(YT_LOCAL_OVERLAP_MS);
                if let Some(e) = end {
                    hi = hi.max(e.ts.saturating_add(YT_TAKEOUT_DUP_MS));
                }
                if let Some(sibs) = equiv.get(&start.track_id) {
                    for &sib in sibs {
                        ranges
                            .entry(sib)
                            .and_modify(|(a, b)| {
                                *a = (*a).min(lo);
                                *b = (*b).max(hi);
                            })
                            .or_insert((lo, hi));
                    }
                }
            }

            let mut existing_exact_non_local_starts: HashSet<(TrackId, i64)> = HashSet::new();
            let mut existing_exact_ends: HashSet<(TrackId, i64, EventType)> = HashSet::new();
            let mut existing_takeout_starts: Vec<StoredTakeoutStart> = Vec::new();
            let mut existing_local_starts: Vec<StoredLocalStart> = Vec::new();
            let mut recent_starts: HashMap<(TrackId, i64), Vec<(String, i64)>> = HashMap::new();
            let mut recent_completes: HashMap<(TrackId, i64), Vec<RecentComplete>> = HashMap::new();
            {
                let mut stmt = tx.prepare_cached(
                    "SELECT id, ts, type, position_ms, device, context_id
                       FROM event
                      WHERE track_id = ?1
                        AND ts >= ?2 AND ts <= ?3
                        AND coalesce(actor, 'owner') <> 'guest'
                        AND type IN ('start', 'complete', 'skip')
                      ORDER BY ts, id",
                )?;
                for (&sib, &(lo, hi)) in &ranges {
                    let rows = stmt.query_map(params![sib.to_string(), lo, hi], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, i64>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, Option<i64>>(3)?,
                            r.get::<_, String>(4)?,
                            r.get::<_, Option<String>>(5)?,
                        ))
                    })?;
                    for row in rows {
                        let (id, ts, kind_str, pos_ms, device, ctx) = row?;
                        let Some(kind) = EventType::parse(&kind_str) else {
                            continue;
                        };
                        let is_recent = device == "import" && ctx.as_deref() == Some(YOUTUBE_RECENT_CTX);
                        if is_recent {
                            let day = ts.div_euclid(DAY_MS);
                            match kind {
                                EventType::Start => {
                                    recent_starts.entry((sib, day)).or_default().push((id, ts));
                                }
                                EventType::Complete => {
                                    recent_completes.entry((sib, day)).or_default().push(
                                        RecentComplete {
                                            id,
                                            ts,
                                            pos_ms,
                                            used: false,
                                        },
                                    );
                                }
                                _ => {}
                            }
                            continue;
                        }
                        if device == "import" {
                            if kind == EventType::Start {
                                existing_exact_non_local_starts.insert((sib, ts));
                                if matches!(ctx.as_deref(), Some(YOUTUBE_HISTORY_CTX | YOUTUBE_TAKEOUT_CTX)) {
                                    existing_takeout_starts.push(StoredTakeoutStart {
                                        track_id: sib,
                                        ts,
                                        consumed: false,
                                    });
                                }
                            } else {
                                existing_exact_ends.insert((sib, ts, kind));
                            }
                        } else if kind == EventType::Start {
                            if !claimed_local.contains_key(&id) {
                                existing_local_starts.push(StoredLocalStart {
                                    id,
                                    track_id: sib,
                                    ts,
                                    consumed: false,
                                });
                            }
                        } else {
                            existing_exact_ends.insert((sib, ts, kind));
                        }
                    }
                }
            }

            let mut existing_recent: Vec<StoredRecentPlay> = Vec::new();
            for ((track_id, day), starts) in recent_starts {
                let mut completes = recent_completes.get_mut(&(track_id, day));
                for (start_id, start_ts) in starts {
                    let end_id = completes.as_deref_mut().and_then(|list| {
                        let chosen = list
                            .iter()
                            .position(|c| {
                                !c.used && c.pos_ms.is_some_and(|p| start_ts.saturating_add(p) == c.ts)
                            })
                            .or_else(|| list.iter().position(|c| !c.used && c.ts >= start_ts))
                            .or_else(|| list.iter().position(|c| !c.used));
                        chosen.map(|i| {
                            list[i].used = true;
                            list[i].id.clone()
                        })
                    });
                    existing_recent.push(StoredRecentPlay {
                        start_id,
                        end_id,
                        track_id,
                        day,
                        consumed: false,
                    });
                }
            }

            let mut skip = vec![false; plays.len()];
            let mut newly_claimed: Vec<(String, i64)> = Vec::new();

            // Pass 0a: collapse exact duplicate `(track_id, start.ts)` entries
            // within the incoming batch.
            let mut batch_exact: HashSet<(TrackId, i64)> = HashSet::new();
            for (idx, (start, _)) in plays.iter().enumerate() {
                if !batch_exact.insert((start.track_id, start.ts)) {
                    skip[idx] = true;
                }
            }

            // Pass 0b: canonicalize equivalent HTML (`.000` second-precision)
            // and JSON (millisecond-precision) representations of the same play
            // before DB matching, preserving the higher-precision JSON entry.
            let mut html_json_pairs: Vec<(i64, bool, usize, usize)> = Vec::new();
            for (j_idx, (j_start, _)) in plays.iter().enumerate() {
                if skip[j_idx] || j_start.ts.rem_euclid(1_000) == 0 {
                    continue;
                }
                let sibs = &equiv[&j_start.track_id];
                for (h_idx, (h_start, _)) in plays.iter().enumerate() {
                    if skip[h_idx] || h_idx == j_idx || h_start.ts.rem_euclid(1_000) != 0 {
                        continue;
                    }
                    if !sibs.contains(&h_start.track_id) {
                        continue;
                    }
                    let delta = (j_start.ts - h_start.ts).abs();
                    if delta < YT_TAKEOUT_DUP_MS {
                        html_json_pairs.push((delta, h_start.track_id != j_start.track_id, j_idx, h_idx));
                    }
                }
            }
            html_json_pairs.sort_unstable();
            let mut json_paired = vec![false; plays.len()];
            for (_, _, j_idx, h_idx) in html_json_pairs {
                if !skip[j_idx] && !skip[h_idx] && !json_paired[j_idx] {
                    json_paired[j_idx] = true;
                    skip[h_idx] = true;
                }
            }

            // Pass 1a: exact existing `(track_id, start.ts, Start)` match.
            // Consumes matching Takeout starts and matching local starts so
            // Pass 2 cannot reuse the same local play for a repeat listen.
            for (idx, (start, _)) in plays.iter().enumerate() {
                if skip[idx] {
                    continue;
                }
                if existing_exact_non_local_starts.contains(&(start.track_id, start.ts)) {
                    skip[idx] = true;
                    if let Some(e) = existing_takeout_starts
                        .iter_mut()
                        .find(|e| !e.consumed && e.track_id == start.track_id && e.ts == start.ts)
                    {
                        e.consumed = true;
                    }
                } else if let Some(l) = existing_local_starts
                    .iter_mut()
                    .find(|l| !l.consumed && l.track_id == start.track_id && l.ts == start.ts)
                {
                    skip[idx] = true;
                    l.consumed = true;
                    newly_claimed.push((l.id.clone(), l.ts));
                }
            }

            // Pass 1b: sub-2 s rounding dedup against previously imported Takeout
            // starts (e.g. HTML second-precision vs JSON millisecond-precision).
            let mut takeout_pairs: Vec<(i64, bool, usize, usize)> = Vec::new();
            for (idx, (start, _)) in plays.iter().enumerate() {
                if skip[idx] {
                    continue;
                }
                let sibs = &equiv[&start.track_id];
                for (e_idx, e) in existing_takeout_starts.iter().enumerate() {
                    if e.consumed || !sibs.contains(&e.track_id) {
                        continue;
                    }
                    let delta = (e.ts - start.ts).abs();
                    if delta < YT_TAKEOUT_DUP_MS {
                        takeout_pairs.push((delta, e.track_id != start.track_id, idx, e_idx));
                    }
                }
            }
            takeout_pairs.sort_unstable();
            for (_, _, idx, e_idx) in takeout_pairs {
                if !skip[idx] && !existing_takeout_starts[e_idx].consumed {
                    skip[idx] = true;
                    existing_takeout_starts[e_idx].consumed = true;
                }
            }

            // Pass 2: 1-to-1 closest-match dedup against real local non-guest
            // plays within ±5 min (`YT_LOCAL_OVERLAP_MS`).
            let mut local_pairs: Vec<(i64, bool, usize, usize)> = Vec::new();
            for (idx, (start, _)) in plays.iter().enumerate() {
                if skip[idx] {
                    continue;
                }
                let sibs = &equiv[&start.track_id];
                for (l_idx, l) in existing_local_starts.iter().enumerate() {
                    if l.consumed || !sibs.contains(&l.track_id) {
                        continue;
                    }
                    let delta = (l.ts - start.ts).abs();
                    if delta <= YT_LOCAL_OVERLAP_MS {
                        local_pairs.push((delta, l.track_id != start.track_id, idx, l_idx));
                    }
                }
            }
            local_pairs.sort_unstable();
            for (_, _, idx, l_idx) in local_pairs {
                if !skip[idx] && !existing_local_starts[l_idx].consumed {
                    skip[idx] = true;
                    existing_local_starts[l_idx].consumed = true;
                    newly_claimed.push((
                        existing_local_starts[l_idx].id.clone(),
                        existing_local_starts[l_idx].ts,
                    ));
                }
            }

            // Pass 3: insert remaining Takeout plays (preferring millisecond-
            // precision JSON timestamps over `.000` ms HTML timestamps if both
            // appear in the same batch), upgrading synthetic `import:youtube_recent`
            // plays 1-to-1 per `(song, utc_day)`.
            let mut order: Vec<usize> = (0..plays.len()).filter(|&i| !skip[i]).collect();
            order.sort_by_key(|&i| (plays[i].0.ts.rem_euclid(1_000) == 0, plays[i].0.ts, i));

            let mut inserted_takeout: Vec<(TrackId, i64)> = Vec::new();
            let mut new_plays = 0usize;
            let mut upgraded_any = false;
            for idx in order {
                let (start, end) = &plays[idx];
                let sibs = &equiv[&start.track_id];
                if inserted_takeout
                    .iter()
                    .any(|&(tid, ts)| sibs.contains(&tid) && (ts - start.ts).abs() < YT_TAKEOUT_DUP_MS)
                {
                    continue;
                }
                let day = start.ts.div_euclid(DAY_MS);
                let recent_match = existing_recent
                    .iter()
                    .enumerate()
                    .filter(|(_, r)| !r.consumed && r.day == day && sibs.contains(&r.track_id))
                    .min_by_key(|(ri, r)| (r.track_id != start.track_id, *ri))
                    .map(|(ri, _)| ri);

                if let Some(ri) = recent_match {
                    existing_recent[ri].consumed = true;
                    tx.execute("DELETE FROM event WHERE id = ?1", [&existing_recent[ri].start_id])?;
                    if let Some(eid) = &existing_recent[ri].end_id {
                        tx.execute("DELETE FROM event WHERE id = ?1", [eid])?;
                    }
                    let _ = insert_event(tx, start)?;
                    inserted_takeout.push((start.track_id, start.ts));
                    if let Some(end_ev) = end
                        && !existing_exact_ends.contains(&(end_ev.track_id, end_ev.ts, end_ev.event_type))
                    {
                        let _ = insert_event(tx, end_ev)?;
                        existing_exact_ends.insert((end_ev.track_id, end_ev.ts, end_ev.event_type));
                    }
                    upgraded_any = true;
                    continue;
                }

                if insert_event(tx, start)? {
                    new_plays += 1;
                    inserted_takeout.push((start.track_id, start.ts));
                    if let Some(end_ev) = end
                        && !existing_exact_ends.contains(&(end_ev.track_id, end_ev.ts, end_ev.event_type))
                    {
                        let _ = insert_event(tx, end_ev)?;
                        existing_exact_ends.insert((end_ev.track_id, end_ev.ts, end_ev.event_type));
                    }
                }
            }

            if upgraded_any {
                rebuild_stats_daily_in(tx)?;
                crate::events::edited();
            }
            Ok((new_plays, newly_claimed))
        })?;
        claimed_local.extend(newly_claimed);
        Ok(new_plays)
    }

    /// Stores day-granularity imported plays (`(start, end)` pairs, e.g. from
    /// YouTube Music `FEmusic_history`), matching exact existing `(track_id, ts)`
    /// hits first and then subtracting remaining `(song, utc_day)` multiplicity
    /// against both previously imported (including exact Takeout plays on
    /// equivalent tracks) and local non-guest `start` events on the same UTC day.
    /// New plays receive collision-free daily-ordinal UUIDs so shifted synthetic
    /// timestamps never duplicate or silently drop genuine repeat plays. Returns
    /// how many plays were newly inserted.
    pub fn import_daily_plays(&self, plays: &[(Event, Event)]) -> Result<usize> {
        if plays.is_empty() {
            return Ok(0);
        }
        self.write(|tx| {
            let equiv = find_equivalent_tracks_in(tx, plays.iter().map(|(s, _)| s.track_id))?;
            let mut existing_by_sib_day: HashMap<(TrackId, i64), Vec<(String, i64)>> = HashMap::new();
            {
                let mut ts_stmt = tx.prepare_cached(
                    "SELECT id, ts FROM event
                      WHERE track_id = ?1
                        AND type = 'start'
                        AND ts >= ?2 AND ts < ?3
                        AND coalesce(actor, 'owner') <> 'guest'
                      ORDER BY ts, id",
                )?;
                for (start, _) in plays {
                    let day = start.ts.div_euclid(DAY_MS);
                    let day_start = day.saturating_mul(DAY_MS);
                    let day_end = day_start.saturating_add(DAY_MS);
                    for &sib in &equiv[&start.track_id] {
                        let key = (sib, day);
                        if existing_by_sib_day.contains_key(&key) {
                            continue;
                        }
                        let rows: Vec<(String, i64)> = ts_stmt
                            .query_map(params![sib.to_string(), day_start, day_end], |r| {
                                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
                            })?
                            .collect::<rusqlite::Result<_>>()?;
                        existing_by_sib_day.insert(key, rows);
                    }
                }
            }

            let mut consumed_ids: HashSet<String> = HashSet::new();
            let mut next_ordinals: HashMap<(TrackId, i64), usize> = HashMap::new();
            for (start, _) in plays {
                let day = start.ts.div_euclid(DAY_MS);
                next_ordinals.entry((start.track_id, day)).or_insert_with(|| {
                    existing_by_sib_day
                        .get(&(start.track_id, day))
                        .map_or(0, Vec::len)
                });
            }

            let mut skip = vec![false; plays.len()];
            // Pass 1: match exact existing `(track_id, ts)` rows first so an
            // already-stored timestamp consumes its own slot rather than
            // skipping a genuine new repeat play earlier in the batch.
            for (idx, (start, _)) in plays.iter().enumerate() {
                let day = start.ts.div_euclid(DAY_MS);
                if let Some(rows) = existing_by_sib_day.get(&(start.track_id, day))
                    && let Some((ev_id, _)) = rows
                        .iter()
                        .find(|(id, ts)| *ts == start.ts && !consumed_ids.contains(id))
                {
                    consumed_ids.insert(ev_id.clone());
                    skip[idx] = true;
                }
            }

            // Pass 2: subtract remaining daily multiplicity (same track first,
            // then song-equivalent sibling tracks) and insert genuine new plays
            // with collision-free daily-ordinal UUIDs.
            let mut id_taken_stmt =
                tx.prepare_cached("SELECT EXISTS(SELECT 1 FROM event WHERE id = ?1 OR id = ?2)")?;
            let mut new = 0usize;
            for (idx, (start, end)) in plays.iter().enumerate() {
                if skip[idx] {
                    continue;
                }
                let day = start.ts.div_euclid(DAY_MS);
                let existing_slot = existing_by_sib_day
                    .get(&(start.track_id, day))
                    .and_then(|rows| rows.iter().find(|(id, _)| !consumed_ids.contains(id)))
                    .or_else(|| {
                        equiv[&start.track_id]
                            .iter()
                            .filter(|&&sib| sib != start.track_id)
                            .find_map(|&sib| {
                                existing_by_sib_day
                                    .get(&(sib, day))
                                    .and_then(|rows| rows.iter().find(|(id, _)| !consumed_ids.contains(id)))
                            })
                    })
                    .map(|(id, _)| id.clone());
                if let Some(ev_id) = existing_slot {
                    consumed_ids.insert(ev_id);
                    continue;
                }
                let ord = next_ordinals.entry((start.track_id, day)).or_insert(0);
                let (start_id, end_id) = loop {
                    *ord += 1;
                    let sid = daily_event_id(day, start.track_id, start.event_type, *ord);
                    let eid = daily_event_id(day, end.track_id, end.event_type, *ord);
                    let taken: bool = id_taken_stmt.query_row(
                        params![sid.to_string(), eid.to_string()],
                        |r| r.get(0),
                    )?;
                    if !taken {
                        break (sid, eid);
                    }
                };
                let mut start = start.clone();
                start.id = start_id;
                let mut end = end.clone();
                end.id = end_id;
                if insert_event(tx, &start)? {
                    new += 1;
                    let _ = insert_event(tx, &end)?;
                }
            }
            Ok(new)
        })
    }

    /// `Some(true)` liked, `Some(false)` liked once and unliked since (the
    /// user's choice: an import does not like it again), `None` never.
    pub fn like_state(&self, target: impl Into<LikeTarget>) -> Result<Option<bool>> {
        let target = target.into();
        self.read(|c| {
            Ok(c.query_row(
                "SELECT deleted FROM likes WHERE target_kind = ?1 AND target_id = ?2",
                params![target.kind_str(), target.id_string()],
                |r| r.get::<_, bool>(0),
            )
            .optional()?
            .map(|deleted| !deleted))
        })
    }

    /// The local row an import created for `key` (a playlist of an export
    /// file, by service and name), if it was recorded.
    pub fn import_key(&self, kind: EntityKind, key: &str) -> Result<Option<Uuid>> {
        self.read(|c| key_local(c, IMPORT_SERVICE, kind, key)?.map(|s| parse(&s)).transpose())
    }

    pub fn set_import_key(&self, kind: EntityKind, key: &str, local: Uuid) -> Result<()> {
        self.write(|tx| set_key(tx, IMPORT_SERVICE, kind, key, &local.to_string()))
    }

    /// [`Self::set_import_key`] for many keys in one transaction.
    pub fn set_import_keys(&self, kind: EntityKind, keys: &[(String, Uuid)]) -> Result<()> {
        self.write(|tx| {
            for (key, local) in keys {
                set_key(tx, IMPORT_SERVICE, kind, key, &local.to_string())?;
            }
            Ok(())
        })
    }

    /// Every live track of the library (the oldest first), for an import to
    /// find the songs of an export among them.
    pub fn match_rows(&self) -> Result<Vec<MatchRow>> {
        self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT t.id, t.title, t.artist_display, r.title, t.has_local, t.duration_ms,
                        (SELECT group_concat(a.name, char(31)) FROM track_artist ta
                           JOIN artist a ON a.id = ta.artist_id WHERE ta.track_id = t.id),
                        (SELECT group_concat(al.name, char(31)) FROM track_artist ta
                           JOIN artist_alias al ON al.artist_id = ta.artist_id WHERE ta.track_id = t.id)
                   FROM track t LEFT JOIN release r ON r.id = t.release_id
                  WHERE t.deleted_at IS NULL AND t.in_library = 1
                  ORDER BY t.seq",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, bool>(4)?,
                    r.get::<_, Option<i64>>(5)?,
                    r.get::<_, Option<String>>(6)?,
                    r.get::<_, Option<String>>(7)?,
                ))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (id, title, credit, album, has_local, duration, names, aliases) = row?;
                let mut artists = vec![credit];
                for n in names.iter().chain(&aliases).flat_map(|s| s.split('\u{1f}')) {
                    if !n.is_empty() && !artists.iter().any(|a| a == n) {
                        artists.push(n.to_owned());
                    }
                }
                out.push(MatchRow {
                    id: parse(&id)?,
                    title,
                    artists,
                    album,
                    has_local,
                    duration_ms: duration.and_then(|d| u32::try_from(d).ok()),
                });
            }
            Ok(out)
        })
    }

    /// Marks each track as the song (its id in `service`) saved in that
    /// service's library (see the module docs).
    pub fn mark_saved(&self, service: Service, songs: &[(String, TrackId)]) -> Result<()> {
        self.write(|tx| {
            for (remote, track) in songs {
                let key = format!("{}:{remote}", service.as_str());
                set_key(tx, SAVED_SERVICE, EntityKind::Track, &key, &track.to_string())?;
            }
            Ok(())
        })
    }

    /// The live tracks saved in a service's library, each once.
    pub fn saved_tracks(&self) -> Result<Vec<TrackId>> {
        self.read(|c| {
            let mut stmt = c.prepare_cached(
                "SELECT DISTINCT x.local_id FROM external_id x JOIN track t ON t.id = x.local_id
                  WHERE x.service = ?1 AND x.kind = 'track' AND t.deleted_at IS NULL
                  ORDER BY x.local_id",
            )?;
            let rows = stmt.query_map([SAVED_SERVICE], |r| r.get::<_, String>(0))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(parse(&row?)?);
            }
            Ok(out)
        })
    }

    /// The albums in the library only for the playlists an import brought
    /// (each playlist an import created or synced in, by its import key):
    /// every track of it in the library is a stream without a file and
    /// without a like, in no other playlist, and the album is not liked.
    /// They are in the library and say «стрим», but nobody added them:
    /// «Недавно добавлено» leaves them out.
    pub fn releases_of_imported_playlists(&self) -> Result<std::collections::HashSet<ReleaseId>> {
        self.read(|c| {
            let mut stmt = c.prepare_cached(
                "WITH imported(id) AS (
                     SELECT local_id FROM external_id WHERE service = ?1 AND kind = 'playlist'),
                 brought(id, release_id) AS (
                     SELECT t.id, t.release_id FROM track t
                      WHERE t.in_library = 1 AND t.deleted_at IS NULL AND t.release_id IS NOT NULL
                        AND NOT EXISTS (SELECT 1 FROM source s WHERE s.track_id = t.id AND s.kind = 'local_file')
                        AND NOT EXISTS (SELECT 1 FROM likes l WHERE l.target_kind = 'track' AND l.target_id = t.id
                                           AND l.deleted = 0)
                        AND EXISTS (SELECT 1 FROM playlist_entry e JOIN playlist p ON p.id = e.playlist_id
                                     WHERE e.track_id = t.id AND e.deleted = 0 AND p.deleted = 0
                                       AND p.id IN imported)
                        AND NOT EXISTS (SELECT 1 FROM playlist_entry e JOIN playlist p ON p.id = e.playlist_id
                                         WHERE e.track_id = t.id AND e.deleted = 0 AND p.deleted = 0
                                           AND p.id NOT IN imported))
                 SELECT DISTINCT b.release_id FROM brought b
                  WHERE NOT EXISTS (SELECT 1 FROM track o WHERE o.release_id = b.release_id AND o.in_library = 1
                                       AND o.deleted_at IS NULL AND o.id NOT IN (SELECT id FROM brought))
                    AND NOT EXISTS (SELECT 1 FROM likes l WHERE l.target_kind = 'release'
                                       AND l.target_id = b.release_id AND l.deleted = 0)",
            )?;
            let rows = stmt.query_map([IMPORT_SERVICE], |r| r.get::<_, String>(0))?;
            let mut out = std::collections::HashSet::new();
            for row in rows {
                out.insert(parse(&row?)?);
            }
            Ok(out)
        })
    }

    /// Once per library (`imported_non_music_entries_dropped.v1`): the
    /// entries of the playlists an import brought before it left the
    /// videos that are no music out ([`imported_non_music_in`]; three of
    /// them stayed in «Save» of an old Takeout import) go, each logged.
    /// Entries only: the tracks, their files and other playlists stay.
    /// `music_title` tells a video's title that says it is music. Returns
    /// how many entries went.
    pub fn drop_imported_non_music(&self, music_title: impl Fn(&str) -> bool) -> Result<usize> {
        let device = self.device_id();
        let now = self.tick();
        Ok(self
            .repair(NON_MUSIC_KEY, |tx| {
                let found = imported_non_music_in(tx, &music_title)?;
                for (entry, track, title, playlist) in &found {
                    tx.execute(
                        "UPDATE playlist_entry SET deleted = 1, updated_at = ?2, updated_by = ?3 WHERE id = ?1",
                        params![entry, now, device.as_str()],
                    )?;
                    refresh_in_library(tx, track)?;
                    note!("library: «{title}» ({track}) of the imported playlist «{playlist}» is no music, its entry went");
                }
                Ok((found.len(), found.len()))
            })?
            .unwrap_or(0))
    }

    /// Stream-only tracks of `service` that still lack what the service
    /// knows (an import made them from an export file: no length), as
    /// `(track, remote id)`, oldest first. Unavailable sources are left out.
    pub fn stream_tracks_to_enrich(
        &self,
        service: Service,
        limit: u32,
    ) -> Result<Vec<(TrackId, String)>> {
        self.read(|c| {
            let mut stmt = c.prepare_cached(
                "SELECT t.id, s.locator FROM track t JOIN source s ON s.track_id = t.id
                  WHERE t.duration_ms IS NULL AND t.deleted_at IS NULL AND t.has_local = 0
                    AND s.kind = ?1 AND s.trashed_at IS NULL AND s.available = 1
                  ORDER BY t.seq LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![service.as_str(), limit], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (id, locator) = row?;
                out.push((parse(&id)?, locator));
            }
            Ok(out)
        })
    }

    /// A cached value (discography lookups and the like), with the time it
    /// was stored. Not user data: never exported.
    pub fn cache_get(&self, key: &str) -> Result<Option<(UnixMs, String)>> {
        self.read_one(|c| {
            let Some(v) = meta_get(c, &format!("{CACHE_PREFIX}{key}"))? else {
                return Ok(None);
            };
            Ok(v.split_once('|')
                .and_then(|(at, value)| Some((at.parse().ok()?, value.to_owned()))))
        })
    }

    /// Full cache keys starting with the literal prefix, as passed to cache_get.
    pub fn cache_prefix(&self, prefix: &str) -> Result<std::collections::HashMap<String, (i64, String)>> {
        self.read_one(|c| {
            let mut stmt = c.prepare_cached("SELECT key, value FROM meta WHERE key >= ?1 ORDER BY key")?;
            let prefix = format!("{CACHE_PREFIX}{prefix}");
            let mut rows = stmt.query([&prefix])?;
            let mut out = std::collections::HashMap::new();
            while let Some(row) = rows.next()? {
                let key: String = row.get(0)?;
                if !key.starts_with(&prefix) {
                    break;
                }
                let v: String = row.get(1)?;
                if let Some((at, value)) = v.split_once('|')
                    && let Ok(at) = at.parse()
                {
                    out.insert(key[CACHE_PREFIX.len()..].to_owned(), (at, value.to_owned()));
                }
            }
            Ok(out)
        })
    }

    pub fn cache_put(&self, key: &str, at: UnixMs, value: &str) -> Result<()> {
        self.write(|tx| meta_set(tx, &format!("{CACHE_PREFIX}{key}"), &format!("{at}|{value}")))
    }

    /// [`Self::cache_put`], unless the cached answer of `unless` was put at
    /// `since` or later (a decision taken while the answer was looked up);
    /// whether it was put. One transaction: nothing comes in between.
    pub fn cache_put_unless(&self, key: &str, at: UnixMs, value: &str, unless: &str, since: UnixMs) -> Result<bool> {
        let key = format!("{CACHE_PREFIX}{key}");
        let unless = format!("{CACHE_PREFIX}{unless}");
        self.write(|tx| {
            let newer = meta_get(tx, &unless)?
                .and_then(|v| v.split_once('|').and_then(|(t, _)| t.parse::<UnixMs>().ok()))
                .is_some_and(|t| t >= since);
            if newer {
                return Ok(false);
            }
            meta_set(tx, &key, &format!("{at}|{value}"))?;
            Ok(true)
        })
    }

    /// «Обновить обложку» decided, in one transaction: the release's cover
    /// ref and palette (when given), the cached answers `puts` put at `at`
    /// and `drops` dropped. A lookup that began before it and puts with
    /// [`Self::cache_put_unless`] comes either before all of it or not at all.
    pub fn settle_cover(
        &self,
        release: ReleaseId,
        cover_ref: Option<&str>,
        palette: Option<&Palette>,
        at: UnixMs,
        puts: &[(String, String)],
        drops: &[String],
    ) -> Result<()> {
        self.write(|tx| {
            if let Some(r) = cover_ref {
                let id = release.to_string();
                tx.execute("UPDATE release SET cover_ref = ?2 WHERE id = ?1", params![id, r])?;
                // Drop any stale service web-cover fallback when refreshing cover_ref.
                tx.execute("DELETE FROM meta WHERE key = ?1", [super::web_cover_key(&id)])?;
                // An in-place cover overwrite keeps the same path string, so clear
                // `picture_src` to ensure mesh indexing re-hashes the new file.
                crate::sync::invalidate_picture_src_in(tx, "release", &id)?;
            }
            if let Some(p) = palette {
                tx.execute(
                    "INSERT INTO palette(release_id, seed_argb, scheme_blob, ambient_blur, computed_at)
                     VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(release_id) DO UPDATE SET seed_argb = excluded.seed_argb,
                        scheme_blob = excluded.scheme_blob, ambient_blur = excluded.ambient_blur,
                        computed_at = excluded.computed_at",
                    params![release.to_string(), i64::from(p.seed_argb), p.scheme_blob, p.ambient_blur, at],
                )?;
            }
            for k in drops {
                tx.execute("DELETE FROM meta WHERE key = ?1", [format!("{CACHE_PREFIX}{k}")])?;
            }
            for (k, v) in puts {
                meta_set(tx, &format!("{CACHE_PREFIX}{k}"), &format!("{at}|{v}"))?;
            }
            Ok(())
        })
    }

    /// Forgets the cached answer of `key`.
    pub fn cache_drop(&self, key: &str) -> Result<()> {
        let key = format!("{CACHE_PREFIX}{key}");
        self.write(|tx| {
            tx.execute("DELETE FROM meta WHERE key = ?1", [key])?;
            Ok(())
        })
    }

    /// Forgets the cached answers whose key starts with `prefix` and whose
    /// value is `value`; returns how many went.
    pub fn cache_forget(&self, prefix: &str, value: &str) -> Result<usize> {
        let prefix = format!("{CACHE_PREFIX}{prefix}");
        self.write(|tx| {
            Ok(tx.execute(
                "DELETE FROM meta WHERE substr(key, 1, length(?1)) = ?1
                    AND substr(value, instr(value, '|') + 1) = ?2",
                rusqlite::params![prefix, value],
            )?)
        })
    }
}

#[cfg(test)]
mod tests {
    use nikgob_core::model::{DeviceId, EventContext, SourceKind};
    use nikgob_core::streaming::{FakeService, RemoteId};

    use super::*;
    use crate::TrackFilter;

    fn lib() -> Library {
        Library::open_in_memory().unwrap()
    }

    fn event(track: TrackId, ts: UnixMs, kind: EventType) -> Event {
        Event {
            id: event_id(ts, track, kind),
            ts,
            track_id: track,
            source_kind: Some(SourceKind::Spotify),
            event_type: kind,
            position_ms: Some(1000),
            context: EventContext::Other,
            device: DeviceId::from("import"),
            origin: None,
            context_id: None,
            end_reason: None,
            attention: None,
            volume: None,
            actor: None,
        }
    }

    #[test]
    fn event_ids_are_stable_and_events_are_deduplicated() {
        let lib = lib();
        let t = lib
            .upsert_stream_track(&FakeService::spotify().tracks()[0])
            .unwrap();
        assert_eq!(event_id(5, t, EventType::Start), event_id(5, t, EventType::Start));
        assert_ne!(event_id(5, t, EventType::Start), event_id(5, t, EventType::Skip));
        let batch = [event(t, 5, EventType::Start), event(t, 9, EventType::Complete)];
        assert_eq!(lib.import_events(&batch).unwrap(), 2);
        assert_eq!(lib.import_events(&batch).unwrap(), 0, "the same file again");
        // Same play under another id (an older import): still a duplicate.
        let mut other = event(t, 5, EventType::Start);
        other.id = EventId::new();
        assert_eq!(lib.import_events(&[other]).unwrap(), 0);
        assert_eq!(lib.count_events().unwrap(), 2);
    }

    #[test]
    fn daily_plays_deduplicate_shifted_reimports_and_local_plays() {
        let lib = lib();
        let tracks = FakeService::spotify().tracks();
        let a = lib.upsert_stream_track(&tracks[0]).unwrap();
        let b = lib.upsert_stream_track(&tracks[1]).unwrap();
        let day_start = 20_804i64 * 86_400_000;
        let mk_pair = |track: TrackId, ts: i64, len: u32| {
            let mut s = event(track, ts, EventType::Start);
            s.context_id = Some("import:youtube_recent".into());
            let mut c = event(track, ts + i64::from(len), EventType::Complete);
            c.position_ms = Some(len);
            c.context_id = Some("import:youtube_recent".into());
            (s, c)
        };
        // First import on day: A twice, B once.
        let first = [
            mk_pair(a, day_start + 12 * 3_600_000, 180_000),
            mk_pair(b, day_start + 12 * 3_600_000 - 1_000, 150_000),
            mk_pair(a, day_start + 12 * 3_600_000 - 2_000, 180_000),
        ];
        assert_eq!(lib.import_daily_plays(&first).unwrap(), 3);
        // Re-import on the same UTC day with all synthetic timestamps shifted by -5 s:
        // zero duplicates must be inserted.
        let shifted = [
            mk_pair(a, day_start + 12 * 3_600_000 - 5_000, 180_000),
            mk_pair(b, day_start + 12 * 3_600_000 - 6_000, 150_000),
            mk_pair(a, day_start + 12 * 3_600_000 - 7_000, 180_000),
        ];
        assert_eq!(lib.import_daily_plays(&shifted).unwrap(), 0);
        assert_eq!(lib.count_events().unwrap(), 6);

        // Local play of B on the next UTC day prevents re-importing B on that day.
        let next_day = day_start + 86_400_000;
        let local = Event::new(b, EventType::Start, next_day + 3_600_000, nikgob_core::model::DeviceId("pc".into()));
        lib.record_event_raw(&local).unwrap();
        let next_import = [mk_pair(b, next_day + 12 * 3_600_000, 150_000)];
        assert_eq!(lib.import_daily_plays(&next_import).unwrap(), 0);
    }

    #[test]
    fn daily_plays_match_exact_timestamps_first_and_never_drop_repeat_plays() {
        let lib = lib();
        let tracks = FakeService::spotify().tracks();
        let a = lib.upsert_stream_track(&tracks[0]).unwrap();
        let day_start = 20_805i64 * 86_400_000;
        let t0 = day_start + 12 * 3_600_000;
        let t1 = t0 - 1_000;
        let mk_pair = |track: TrackId, ts: i64, len: u32| {
            let mut s = event(track, ts, EventType::Start);
            s.context_id = Some("import:youtube_recent".into());
            let mut c = event(track, ts + i64::from(len), EventType::Complete);
            c.position_ms = Some(len);
            c.context_id = Some("import:youtube_recent".into());
            (s, c)
        };

        // Pre-existing play at `t1` stored under legacy `event_id(t1, ...)`.
        let (old_s, old_c) = mk_pair(a, t1, 180_000);
        assert_eq!(lib.import_events(&[old_s, old_c]).unwrap(), 2);

        // User plays `a` a second time today; batch lists the new play at `t0`
        // before the previously-stored timestamp `t1`. Matching exact `(track, ts)`
        // first must consume `t1` and insert `t0` instead of skipping `t0` and
        // silently dropping `t1` via UUID collision.
        let batch = [mk_pair(a, t0, 180_000), mk_pair(a, t1, 180_000)];
        assert_eq!(lib.import_daily_plays(&batch).unwrap(), 1);
        assert_eq!(lib.count_events().unwrap(), 4);
        assert_eq!(lib.import_daily_plays(&batch).unwrap(), 0, "re-import is idempotent");

        // Even if a third play clamps onto the exact same synthetic timestamp `t1`
        // (same caller-supplied `event_id`), daily-ordinal UUIDs avoid collisions
        // so the third play is still persisted.
        let clamped_repeat = [
            mk_pair(a, t0, 180_000),
            mk_pair(a, t1, 180_000),
            mk_pair(a, t1, 180_000),
        ];
        assert_eq!(lib.import_daily_plays(&clamped_repeat).unwrap(), 1);
        assert_eq!(lib.count_events().unwrap(), 6);
        assert_eq!(lib.import_daily_plays(&clamped_repeat).unwrap(), 0);
    }

    #[test]
    fn seen_tracks_stay_outside_and_are_found_again() {
        let lib = lib();
        let a = lib
            .seen_track_by_name(Service::Spotify, "Кино", "Звезда по имени Солнце", Some("Звезда"))
            .unwrap();
        let b = lib
            .seen_track_by_name(Service::Spotify, "кино", "звезда по имени солнце", None)
            .unwrap();
        assert_eq!(a, b);
        assert_eq!(lib.track_in_library(a).unwrap(), Some(false));
        assert_eq!(lib.count_tracks(TrackFilter::All).unwrap(), 0);
        assert!(lib.external_ids(EntityKind::Track, *a.as_uuid()).unwrap().is_empty());
        // A repair does not bring it in; a like does.
        assert_eq!(lib.recompute_in_library_all().unwrap(), 0);
        lib.like(a).unwrap();
        assert_eq!(lib.track_in_library(a).unwrap(), Some(true));
        // A known track of that name is taken instead of a new seen one.
        let known = lib.upsert_stream_track(&FakeService::spotify().tracks()[0]).unwrap();
        let by_name = lib
            .seen_track_by_name(Service::Spotify, "Кино", "Группа крови", None)
            .unwrap();
        assert_eq!(by_name, known);
        assert_eq!(lib.track_by_name("кино", "группа крови").unwrap(), Some(known));
    }

    #[test]
    fn ensure_keeps_metadata_and_finds_tracks_to_enrich() {
        let lib = lib();
        let full = FakeService::spotify().tracks()[0].clone();
        let id = lib.upsert_stream_track(&full).unwrap();
        let mut thin = StreamTrack::new(full.id.clone(), "группа крови");
        thin.artists = vec![ArtistRef::new(None, "Кино")];
        assert_eq!(lib.ensure_stream_tracks(&[thin]).unwrap(), vec![id]);
        let t = lib.get_track(id).unwrap().unwrap();
        assert_eq!(t.title, "Группа крови", "metadata kept");
        assert!(lib.stream_tracks_to_enrich(Service::Spotify, 10).unwrap().is_empty());

        let mut bare = StreamTrack::new(RemoteId::new(Service::Spotify, "from-file"), "Song");
        bare.artists = vec![ArtistRef::new(None, "Artist")];
        let bare_id = lib.ensure_stream_tracks(&[bare]).unwrap()[0];
        assert_eq!(
            lib.stream_tracks_to_enrich(Service::Spotify, 10).unwrap(),
            vec![(bare_id, "from-file".to_owned())]
        );
        assert!(lib.stream_tracks_to_enrich(Service::Youtube, 10).unwrap().is_empty());
    }

    #[test]
    fn like_state_import_keys_and_cache() {
        let lib = lib();
        let t = lib.upsert_stream_track(&FakeService::spotify().tracks()[1]).unwrap();
        assert_eq!(lib.like_state(t).unwrap(), None);
        lib.like(t).unwrap();
        assert_eq!(lib.like_state(t).unwrap(), Some(true));
        lib.unlike(t).unwrap();
        assert_eq!(lib.like_state(t).unwrap(), Some(false));

        lib.set_import_keys(EntityKind::Track, &[("youtube:upload00001".to_owned(), *t.as_uuid())]).unwrap();
        assert_eq!(lib.import_key(EntityKind::Track, "youtube:upload00001").unwrap(), Some(*t.as_uuid()));
        assert!(lib.external_ids(EntityKind::Track, *t.as_uuid()).unwrap().iter().all(|r| r.id != "upload00001"));
        let p = lib.create_playlist("Mix").unwrap();
        assert_eq!(lib.import_key(EntityKind::Playlist, "spotify:mix").unwrap(), None);
        lib.set_import_key(EntityKind::Playlist, "spotify:mix", *p.id.as_uuid()).unwrap();
        assert_eq!(
            lib.import_key(EntityKind::Playlist, "spotify:mix").unwrap(),
            Some(*p.id.as_uuid())
        );
        assert!(lib.external_ids(EntityKind::Playlist, *p.id.as_uuid()).unwrap().is_empty());

        assert_eq!(lib.cache_get("disco.x").unwrap(), None);
        lib.cache_put("disco.x", 42, "[1|2]").unwrap();
        assert_eq!(lib.cache_get("disco.x").unwrap(), Some((42, "[1|2]".to_owned())));
    }

    /// Videos that are no music stayed in «Save» of an old
    /// Takeout import. Only the entries of an imported playlist with
    /// nothing that says they are music go, once; the tracks stay.
    #[test]
    fn imported_entries_that_are_no_music_go_once() {
        let lib = lib();
        let video = |id: &str, title: &str| {
            let mut t = StreamTrack::new(RemoteId::new(Service::Youtube, id), title);
            t.artists = vec![ArtistRef::new(None, "Some Channel")];
            lib.ensure_stream_tracks(&[t]).unwrap()[0]
        };
        let asked = |id: &str, value: &str| lib.cache_put(&format!("import.song.youtube:{id}"), 1, value).unwrap();
        let vlog = video("vlog0000001", "Как я провёл лето");
        asked("vlog0000001", "-");
        let clip = video("clip0000001", "Группа крови (music video)");
        asked("clip0000001", "-");
        let liked = video("like0000001", "Обзор клавиатуры");
        asked("like0000001", "-");
        lib.like(liked).unwrap();
        let played = video("play0000001", "Стрим с друзьями");
        asked("play0000001", "-");
        lib.import_events(&[event(played, 1_000, EventType::Start)]).unwrap();
        let unasked = video("ask00000001", "Разбор партии");
        let untitled = video("noti0000001", "noti0000001");
        asked("noti0000001", "-");
        let song = video("song0000009", "Летний вечер");
        asked("song0000009", "{\"some\":\"song\"}");
        let save = lib.create_playlist("Save").unwrap();
        lib.set_import_key(EntityKind::Playlist, "youtube:save", *save.id.as_uuid()).unwrap();
        let all = [vlog, clip, liked, played, unasked, untitled, song];
        lib.playlist_add_many(save.id, &all).unwrap();
        let own = lib.create_playlist("Мой").unwrap();
        lib.playlist_add(own.id, vlog).unwrap();
        let music = |t: &str| t.to_lowercase().contains("music");
        assert_eq!(lib.drop_imported_non_music(music).unwrap(), 1);
        let left: Vec<TrackId> = lib.playlist_entries(save.id, 0, 100).unwrap().iter().map(|e| e.entry.track_id).collect();
        assert_eq!(left, all[1..].to_vec());
        assert_eq!(lib.playlist_len(own.id).unwrap(), 1, "a playlist of the user's own keeps it");
        assert!(lib.get_track(vlog).unwrap().is_some(), "the track stays");
        assert!(lib.meta_value(NON_MUSIC_KEY).unwrap().is_some());
        // Once: put back, it stays.
        lib.playlist_add(save.id, vlog).unwrap();
        assert_eq!(lib.drop_imported_non_music(music).unwrap(), 0);
        assert_eq!(lib.playlist_len(save.id).unwrap(), 7);
    }

    /// The albums only an import's playlists brought; one the user liked,
    /// put a song of in a playlist of their own, or has a file of is the
    /// user's.
    #[test]
    fn albums_brought_by_imported_playlists_are_told_apart() {
        let lib = lib();
        let song = |id: &str, title: &str, album: &str| {
            let mut t = StreamTrack::new(RemoteId::new(Service::Youtube, id), title);
            t.artists = vec![ArtistRef::new(None, "Artist")];
            t.album = Some(AlbumRef::new(None, album));
            lib.ensure_stream_tracks(&[t]).unwrap()[0]
        };
        let release = |t: TrackId| lib.get_track(t).unwrap().unwrap().release_id.unwrap();
        let (a, b, c, d, e) = (
            song("song0000001", "One", "Brought"),
            song("song0000002", "Two", "Liked Song"),
            song("song0000003", "Three", "Own List"),
            song("song0000004", "Four", "Liked Album"),
            song("song0000005", "Five", "Mine"),
        );
        let imported = lib.create_playlist("Save").unwrap();
        lib.set_import_key(EntityKind::Playlist, "youtube:save", *imported.id.as_uuid()).unwrap();
        lib.playlist_add_many(imported.id, &[a, b, c, d]).unwrap();
        lib.like(b).unwrap();
        let own = lib.create_playlist("Мой").unwrap();
        lib.playlist_add(own.id, c).unwrap();
        lib.like(LikeTarget::Release(release(d))).unwrap();
        lib.playlist_add(own.id, e).unwrap();
        assert_eq!(lib.releases_of_imported_playlists().unwrap(), [release(a)].into_iter().collect());
        // A playlist of no import is the user's own.
        let plain = lib.create_playlist("Ещё").unwrap();
        let f = song("song0000006", "Six", "Other");
        lib.playlist_add(plain.id, f).unwrap();
        assert!(!lib.releases_of_imported_playlists().unwrap().contains(&release(f)));
        // The playlist gone: its songs leave the library, nothing to tell.
        lib.delete_playlist(imported.id).unwrap();
        assert!(lib.releases_of_imported_playlists().unwrap().is_empty());
    }

    #[test]
    fn saved_songs_are_marked_apart_from_likes_and_the_library() {
        let lib = lib();
        let mut song = StreamTrack::new(RemoteId::new(Service::Youtube, "savedsong01"), "Song");
        song.artists = vec![ArtistRef::new(None, "Artist")];
        let t = lib.ensure_stream_tracks(&[song]).unwrap()[0];
        let songs = [("savedsong01".to_owned(), t)];
        lib.mark_saved(Service::Youtube, &songs).unwrap();
        lib.mark_saved(Service::Youtube, &songs).unwrap();
        assert_eq!(lib.saved_tracks().unwrap(), vec![t]);
        assert_eq!(lib.track_in_library(t).unwrap(), Some(false), "a saved song is not the library");
        assert_eq!(lib.like_state(t).unwrap(), None);
        assert_eq!(
            lib.external_ids(EntityKind::Track, *t.as_uuid()).unwrap(),
            vec![RemoteId::new(Service::Youtube, "savedsong01")],
            "the mark is no id in a service"
        );
        assert!(lib.match_rows().unwrap().is_empty(), "only the library's tracks are matched");
        lib.like(t).unwrap();
        let rows = lib.match_rows().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].id, rows[0].title.as_str()), (t, "Song"));
        assert_eq!(rows[0].artists, ["Artist"]);
    }

    #[test]
    fn settle_cover_in_place_invalidates_picture_src_for_reindexing() {
        use std::path::Path;
        use nikgob_core::model::{ArtistCredit, Release};

        let lib = lib();
        let mut r = Release::new("LP", ArtistCredit::single("Band", None));
        r.cover_ref = Some("Band/LP/cover.jpg".into());
        let r = lib.upsert_release(&r).unwrap();
        let rid = r.id.to_string();

        // First indexing pass picks up the cover and records its initial hash.
        assert_eq!(
            lib.pictures_to_index(10, 0).unwrap(),
            vec![("release".into(), rid.clone(), "Band/LP/cover.jpg".into())]
        );
        lib.put_picture("release", &rid, "Band/LP/cover.jpg", Some(("h1", Path::new("/lib/Band/LP/cover.jpg"))))
            .unwrap();
        assert!(lib.pictures_to_index(10, 0).unwrap().is_empty());
        let first_page = lib.sync_changes("picture", 0, 10, None).unwrap();
        assert_eq!(first_page.rows.len(), 1);
        assert_eq!(first_page.rows[0].d.as_ref().and_then(|d| d.first()).and_then(serde_json::Value::as_str), Some("h1"));

        // Overwriting cover.jpg in place keeps the same `cover_ref`, yet `settle_cover`
        // invalidates `picture_src` so `pictures_to_index` immediately picks it up again.
        lib.settle_cover(r.id, Some("Band/LP/cover.jpg"), None, 100, &[], &[]).unwrap();
        assert_eq!(
            lib.pictures_to_index(10, 0).unwrap(),
            vec![("release".into(), rid.clone(), "Band/LP/cover.jpg".into())]
        );

        // Re-indexing records the new hash and emits a new change-log entry for sync.
        lib.put_picture("release", &rid, "Band/LP/cover.jpg", Some(("h2", Path::new("/lib/Band/LP/cover.jpg"))))
            .unwrap();
        assert!(lib.pictures_to_index(10, 0).unwrap().is_empty());
        let second_page = lib.sync_changes("picture", first_page.next, 10, None).unwrap();
        assert_eq!(second_page.rows.len(), 1);
        assert_eq!(second_page.rows[0].d.as_ref().and_then(|d| d.first()).and_then(serde_json::Value::as_str), Some("h2"));

        // Direct invalidation helper triggers re-indexing as well.
        lib.invalidate_picture_src("release", &rid).unwrap();
        assert_eq!(
            lib.pictures_to_index(10, 0).unwrap(),
            vec![("release".into(), rid, "Band/LP/cover.jpg".into())]
        );
    }

    fn sp_play_pair(
        track: TrackId,
        end_ts: UnixMs,
        ms_played: u32,
        end_type: EventType,
        context_id: &str,
    ) -> (Event, Event) {
        let start_ts = end_ts - i64::from(ms_played);
        let mut start = event(track, start_ts, EventType::Start);
        start.position_ms = Some(0);
        start.context_id = Some(context_id.to_owned());
        start.origin = Some(nikgob_core::model::EventOrigin::Import);
        let mut end = event(track, end_ts, end_type);
        end.position_ms = Some(ms_played);
        end.context_id = Some(context_id.to_owned());
        end.origin = Some(nikgob_core::model::EventOrigin::Import);
        (start, end)
    }

    #[test]
    fn import_spotify_plays_deduplicates_both_orders_and_upgrades_coarse_account_plays() {
        // Order 1: Account Data imported first (on `seen` tracks), then Extended imported later.
        let lib1 = lib();
        let base_min: i64 = 1_764_590_400_000; // exact minute boundary
        let seen1 = lib1.seen_track_by_name(Service::Spotify, "Кино", "Группа крови", None).unwrap();
        let seen2 = lib1.seen_track_by_name(Service::Spotify, "Daft Punk", "One More Time", None).unwrap();
        let (as1, ae1) = sp_play_pair(seen1, base_min, 180_000, EventType::Complete, SPOTIFY_ACCOUNT_HISTORY_CTX);
        let (as2, ae2) = sp_play_pair(seen2, base_min + 600_000, 45_000, EventType::Complete, SPOTIFY_ACCOUNT_HISTORY_CTX);
        assert_eq!(
            lib1.import_spotify_plays(&[(as1, Some(ae1), true), (as2, Some(ae2), true)]).unwrap(),
            2
        );
        assert_eq!(lib1.count_events().unwrap(), 4);

        // `ensure_stream_tracks` upgrades `seen1` in place; `real2` simulates a distinct
        // real Spotify track (cross-track_id song match) and tests `:00` Skip upgrading Complete.
        let mut st1 = StreamTrack::new(RemoteId::new(Service::Spotify, "sp-kino-1"), "Группа крови");
        st1.artists = vec![ArtistRef::new(None, "Кино")];
        let upgraded1 = lib1.ensure_stream_tracks(&[st1]).unwrap()[0];
        assert_eq!(upgraded1, seen1, "seen placeholder upgraded in place");
        let mut st2 = StreamTrack::new(RemoteId::new(Service::Spotify, "sp-daft-1"), "One More Time");
        st2.artists = vec![ArtistRef::new(None, "Daft Punk")];
        let real2 = lib1.upsert_stream_track(&st2).unwrap();
        assert_ne!(real2, seen2);

        let (es1, ee1) = sp_play_pair(upgraded1, base_min + 43_000, 180_000, EventType::Complete, SPOTIFY_HISTORY_CTX);
        let (es2, ee2) = sp_play_pair(real2, base_min + 600_000, 45_000, EventType::Skip, SPOTIFY_HISTORY_CTX);
        assert_eq!(
            lib1.import_spotify_plays(&[(es1, Some(ee1), false), (es2, Some(ee2), false)]).unwrap(),
            0,
            "upgrading existing Account plays must not add duplicate plays"
        );
        assert_eq!(lib1.count_events().unwrap(), 4);
        assert!(lib1.get_track(seen2).unwrap().is_none(), "orphaned seen track cleaned up");
        let evs1 = lib1.events_of_track(upgraded1, 10).unwrap();
        assert!(evs1.iter().any(|e| e.event_type == EventType::Complete && e.ts == base_min + 43_000));
        let evs2 = lib1.events_of_track(real2, 10).unwrap();
        assert!(evs2.iter().any(|e| e.event_type == EventType::Skip && e.ts == base_min + 600_000));
        assert!(!evs2.iter().any(|e| e.event_type == EventType::Complete));

        // Order 2: Extended imported first, then Account Data (floor + ceil + 1 non-overlapping).
        let lib2 = lib();
        let sp = FakeService::spotify().tracks();
        let t1 = lib2.upsert_stream_track(&sp[0]).unwrap();
        let t2 = lib2.upsert_stream_track(&sp[1]).unwrap();
        let (es1, ee1) = sp_play_pair(t1, base_min + 43_000, 180_000, EventType::Complete, SPOTIFY_HISTORY_CTX);
        let (es2, ee2) = sp_play_pair(t2, base_min + 300_000 + 55_000, 150_000, EventType::Complete, SPOTIFY_HISTORY_CTX);
        assert_eq!(
            lib2.import_spotify_plays(&[(es1, Some(ee1), false), (es2, Some(ee2), false)]).unwrap(),
            2
        );
        // Account Data: t1 truncated to floor minute, t2 rounded up to ceil minute, plus a brand-new play.
        let (as1, ae1) = sp_play_pair(t1, base_min, 180_000, EventType::Complete, SPOTIFY_ACCOUNT_HISTORY_CTX);
        let (as2, ae2) = sp_play_pair(t2, base_min + 360_000, 150_000, EventType::Complete, SPOTIFY_ACCOUNT_HISTORY_CTX);
        let (as3, ae3) = sp_play_pair(t1, base_min + 7_200_000, 180_000, EventType::Complete, SPOTIFY_ACCOUNT_HISTORY_CTX);
        assert_eq!(
            lib2.import_spotify_plays(&[
                (as1, Some(ae1), true),
                (as2, Some(ae2), true),
                (as3, Some(ae3), true),
            ])
            .unwrap(),
            1,
            "overlapping Account plays skipped, non-overlapping play kept"
        );
        assert_eq!(lib2.count_events().unwrap(), 6);
    }

    #[test]
    fn dedup_spotify_history_overlap_heals_already_doubled_db_without_dropping_repeats() {
        let lib = lib();
        let base_min: i64 = 1_764_590_400_000;
        let sp = FakeService::spotify().tracks();
        let t0 = lib.upsert_stream_track(&sp[0]).unwrap();
        let t1 = lib.upsert_stream_track(&sp[1]).unwrap();

        // Simulate legacy pre-fix DB where BOTH Account Data and Extended were
        // written via `import_events` under `import:spotify_history`, including
        // a separate `seen`-only track created before Extended.
        let seen_t0 = lib
            .write(|tx| {
                let id = TrackId::new();
                let mut tr = Track::new(sp[0].title.clone(), nikgob_core::model::ArtistCredit::single("Кино", None));
                tr.id = id;
                upsert_track_in(tx, &tr)?;
                set_key(tx, SEEN_SERVICE, EntityKind::Track, &seen_key(Service::Spotify, "Кино", &sp[0].title), &id.to_string())?;
                tx.execute("UPDATE track SET in_library = 0 WHERE id = ?1", [id.to_string()])?;
                Ok(id)
            })
            .unwrap();

        let mut legacy_events = Vec::new();
        let mut push_pair = |track: TrackId, end_ts: i64, ms: u32, kind: EventType| {
            let (s, e) = sp_play_pair(track, end_ts, ms, kind, SPOTIFY_HISTORY_CTX);
            legacy_events.push(s);
            legacy_events.push(e);
        };

        // 5 Tier-1 (>= 60s) overlapping plays (including a legitimate back-to-back repeat
        // of t0 4 minutes apart, a cross-track_id `seen_t0` duplicate, and a ceil-minute duplicate).
        for i in 0..5i64 {
            let m = base_min + i * 240_000;
            let acc_track = if i == 0 { seen_t0 } else { t0 };
            let acc_end = if i == 4 { m + 60_000 } else { m };
            push_pair(acc_track, acc_end, 180_000, EventType::Complete);
            push_pair(t0, m + 37_000, 180_000, EventType::Complete);
        }
        // 1 Tier-2 (< 60s) overlapping skip inside the proven overlap window.
        let skip_min = base_min + 1_800_000;
        push_pair(t1, skip_min, 15_000, EventType::Skip);
        push_pair(t1, skip_min + 22_000, 15_000, EventType::Skip);
        // 1 `:00` Skip (Extended) vs `:00` Complete (Account) collision on same track_id.
        let coll_min = base_min + 2_400_000;
        push_pair(t1, coll_min, 45_000, EventType::Complete);
        push_pair(t1, coll_min, 45_000, EventType::Skip);
        // 1 non-overlapping Account play (no Extended counterpart) -> must survive.
        push_pair(t1, base_min + 3 * DAY_MS, 200_000, EventType::Complete);

        lib.import_events(&legacy_events).unwrap();
        let plays_before: i64 = lib
            .read_one(|c| Ok(c.query_row("SELECT coalesce(sum(plays), 0) FROM stats_daily", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(plays_before, 14);

        let removed = lib.dedup_spotify_history_overlap().unwrap();
        assert_eq!(removed, 7, "5 Tier-1 + 1 Tier-2 + 1 :00 Complete/Skip collision");
        assert_eq!(lib.dedup_spotify_history_overlap().unwrap(), 0, "one-time repair is idempotent");
        assert!(lib.get_track(seen_t0).unwrap().is_none(), "orphaned seen track cleaned up");

        // Surviving plays: 5 Extended t0 (incl. back-to-back repeats) + 1 Extended skip +
        // 1 Extended :00 Skip (shared Start preserved!) + 1 non-overlapping Account play = 8 plays.
        let plays_after: i64 = lib
            .read_one(|c| Ok(c.query_row("SELECT coalesce(sum(plays), 0) FROM stats_daily", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(plays_after, 8);
        assert_eq!(lib.count_events().unwrap(), 16);
    }

    #[test]
    fn dedup_spotify_history_overlap_never_drops_legitimate_extended_only_short_repeats() {
        let lib = lib();
        let base_min: i64 = 1_764_590_400_000;
        let t = lib.upsert_stream_track(&FakeService::spotify().tracks()[0]).unwrap();
        // User never imported Account Data; legitimately skipped the same song at :00 and :25.
        let (s1, e1) = sp_play_pair(t, base_min, 5_000, EventType::Skip, SPOTIFY_HISTORY_CTX);
        let (s2, e2) = sp_play_pair(t, base_min + 25_000, 5_000, EventType::Skip, SPOTIFY_HISTORY_CTX);
        lib.import_events(&[s1, e1, s2, e2]).unwrap();

        assert_eq!(lib.dedup_spotify_history_overlap().unwrap(), 0);
        assert_eq!(lib.count_events().unwrap(), 4, "both genuine skips stay intact");
    }

    fn yt_takeout_pair(
        track: TrackId,
        start_ts: UnixMs,
        end: Option<(EventType, u32)>,
    ) -> (Event, Option<Event>) {
        let mut s = event(track, start_ts, EventType::Start);
        s.source_kind = Some(SourceKind::Youtube);
        s.position_ms = Some(0);
        s.origin = Some(nikgob_core::model::EventOrigin::Import);
        s.context_id = Some(YOUTUBE_HISTORY_CTX.to_owned());
        let e = end.map(|(kind, ms)| {
            let mut ev = event(track, start_ts + i64::from(ms), kind);
            ev.source_kind = Some(SourceKind::Youtube);
            ev.position_ms = Some(ms);
            ev.origin = Some(nikgob_core::model::EventOrigin::Import);
            ev.context_id = Some(YOUTUBE_HISTORY_CTX.to_owned());
            ev
        });
        (s, e)
    }

    fn yt_recent_pair(track: TrackId, start_ts: UnixMs, len: u32) -> (Event, Event) {
        let mut s = event(track, start_ts, EventType::Start);
        s.source_kind = Some(SourceKind::Youtube);
        s.position_ms = Some(0);
        s.origin = Some(nikgob_core::model::EventOrigin::Import);
        s.context_id = Some(YOUTUBE_RECENT_CTX.to_owned());
        let mut c = event(track, start_ts + i64::from(len), EventType::Complete);
        c.source_kind = Some(SourceKind::Youtube);
        c.position_ms = Some(len);
        c.origin = Some(nikgob_core::model::EventOrigin::Import);
        c.context_id = Some(YOUTUBE_RECENT_CTX.to_owned());
        (s, c)
    }

    #[test]
    fn youtube_takeout_import_is_idempotent_and_dedups_html_json_rounding() {
        let lib1 = lib();
        let yt = FakeService::youtube().tracks();
        let t = lib1.upsert_stream_track(&yt[0]).unwrap();
        let ts_json = 20_400 * DAY_MS + 19 * 3_600_000 + 42 * 60_000 + 15_789;
        let ts_html = 20_400 * DAY_MS + 19 * 3_600_000 + 42 * 60_000 + 15_000;

        let batch = [yt_takeout_pair(t, ts_json, Some((EventType::Complete, 180_000)))];
        assert_eq!(lib1.import_youtube_takeout_plays(&batch).unwrap(), 1);
        assert_eq!(lib1.import_youtube_takeout_plays(&batch).unwrap(), 0, "re-import is idempotent");

        // Second-precision HTML export of the same play (< 2 s away) must not duplicate.
        let html_batch = [yt_takeout_pair(t, ts_html, Some((EventType::Complete, 180_000)))];
        assert_eq!(lib1.import_youtube_takeout_plays(&html_batch).unwrap(), 0);
        assert_eq!(lib1.count_events().unwrap(), 2);

        // Both HTML and JSON in the same batch: JSON millisecond timestamp wins,
        // and importing the combined batch TWICE is strictly idempotent with 0 duplicates.
        let lib2 = lib();
        let t2 = lib2.upsert_stream_track(&yt[0]).unwrap();
        let combined = [
            yt_takeout_pair(t2, ts_html, Some((EventType::Complete, 180_000))),
            yt_takeout_pair(t2, ts_json, Some((EventType::Complete, 180_000))),
        ];
        assert_eq!(lib2.import_youtube_takeout_plays(&combined).unwrap(), 1);
        assert_eq!(
            lib2.import_youtube_takeout_plays(&combined).unwrap(),
            0,
            "re-importing combined HTML+JSON batch must not insert the HTML twin"
        );
        let evs = lib2.events_of_track(t2, 10).unwrap();
        assert_eq!(evs.len(), 2);
        assert!(evs.iter().any(|e| e.event_type == EventType::Start && e.ts == ts_json));
        assert!(evs.iter().all(|e| e.event_type != EventType::Skip));
    }

    #[test]
    fn youtube_takeout_upgrades_femusic_history_and_dedups_both_orders_with_hourly_stats() {
        let day = 20_405i64;
        let day_start = day * DAY_MS;

        // Order 1: FEmusic_history imported first (2 synthetic plays on day),
        // then Takeout imported with 3 exact plays on the same day.
        let lib1 = lib();
        let yt = FakeService::youtube().tracks();
        let t = lib1.upsert_stream_track(&yt[0]).unwrap();
        let recent = [
            yt_recent_pair(t, day_start + 12 * 3_600_000, 180_000),
            yt_recent_pair(t, day_start + 12 * 3_600_000 - 1_000, 180_000),
        ];
        assert_eq!(lib1.import_daily_plays(&recent).unwrap(), 2);
        let rep_before = lib1.listening_report(day_start, day_start + DAY_MS, 10, 0).unwrap();
        assert_eq!(rep_before.plays, 2);
        assert_eq!(rep_before.by_hour.iter().sum::<u32>(), 0, "synthetic recent excluded from by_hour");

        let t1 = day_start + 9 * 3_600_000 + 15_123;
        let t2 = day_start + 12 * 3_600_000; // exact collision with synthetic noon timestamp!
        let t3 = day_start + 21 * 3_600_000 + 30_456;
        let takeout = [
            yt_takeout_pair(t, t3, Some((EventType::Complete, 180_000))),
            yt_takeout_pair(t, t2, Some((EventType::Skip, 45_000))),
            yt_takeout_pair(t, t1, Some((EventType::Complete, 180_000))),
        ];
        // 2 upgraded in place + 1 genuinely new play = 1 new play, 3 total plays!
        assert_eq!(lib1.import_youtube_takeout_plays(&takeout).unwrap(), 1);
        assert_eq!(lib1.import_youtube_takeout_plays(&takeout).unwrap(), 0, "re-import adds 0");
        assert_eq!(lib1.count_events().unwrap(), 6, "no orphaned synthetic completes left");

        let rep_after = lib1.listening_report(day_start, day_start + DAY_MS, 10, 0).unwrap();
        assert_eq!(rep_after.plays, 3);
        assert_eq!(rep_after.completes, 2);
        assert_eq!(rep_after.skips, 1);
        assert_eq!(rep_after.by_hour[9], 1);
        assert_eq!(rep_after.by_hour[12], 1);
        assert_eq!(rep_after.by_hour[21], 1);
        assert_eq!(rep_after.by_hour.iter().sum::<u32>(), 3, "Takeout exact timestamps enter hourly rhythm");
        let daily = lib1.stats_daily_summary(day, day).unwrap();
        assert_eq!(daily.total_plays, 3);
        assert_eq!(daily.total_completes, 2);
        assert_eq!(daily.total_skips, 1);

        // Order 2: Takeout imported first on a local library copy, then FEmusic_history
        // arrives for the YouTube stream copy of the exact same song on the same UTC day.
        let lib2 = lib();
        let artist_name = yt[0]
            .artists
            .first()
            .map(|a| a.name.clone())
            .unwrap_or_else(|| "Кино".into());
        let local_credit = nikgob_core::model::ArtistCredit::single(artist_name, None);
        let mut local_track = Track::new(yt[0].title.clone(), local_credit);
        local_track.duration_ms = Some(180_000);
        let local_id = lib2.upsert_track(&local_track).unwrap().id;
        let yt_id = lib2.upsert_stream_track(&yt[0]).unwrap();
        assert_ne!(local_id, yt_id);

        assert_eq!(
            lib2.import_youtube_takeout_plays(&[yt_takeout_pair(
                local_id,
                t1,
                Some((EventType::Complete, 180_000))
            )])
            .unwrap(),
            1
        );
        assert_eq!(
            lib2.import_daily_plays(&[yt_recent_pair(yt_id, day_start + 12 * 3_600_000, 180_000)])
                .unwrap(),
            0,
            "FEmusic_history after Takeout must not double-count across same-song tracks"
        );
        assert_eq!(lib2.count_events().unwrap(), 2);
    }

    #[test]
    fn youtube_takeout_dedups_local_plays_within_five_minutes_closest_first() {
        let lib = lib();
        let yt = FakeService::youtube().tracks();
        let t = lib.upsert_stream_track(&yt[0]).unwrap();
        let base = 20_410 * DAY_MS + 14 * 3_600_000;

        // One real local play at 14:00:00 and one guest play at 15:00:00 (guest must NOT block Takeout!).
        let local = Event::new(t, EventType::Start, base, DeviceId("pc".into()));
        lib.record_event_raw(&local).unwrap();
        let mut guest = Event::new(t, EventType::Start, base + 3_600_000, DeviceId("tv".into()));
        guest.actor = Some(nikgob_core::settings::ApiActor::Guest);
        lib.record_event_raw(&guest).unwrap();

        // Reverse-chronological Takeout batch:
        // - 15:00:10 (near guest play -> MUST be imported!)
        // - 14:10:00 (> 5 min from local -> MUST be imported!)
        // - 14:03:00 (3 min from local, second play -> MUST survive because 14:00:15 is closer!)
        // - 14:00:15 (15 s from local -> MUST be skipped as duplicate of local 14:00:00!)
        let batch = [
            yt_takeout_pair(t, base + 3_600_000 + 10_000, Some((EventType::Complete, 180_000))),
            yt_takeout_pair(t, base + 10 * 60_000, Some((EventType::Complete, 180_000))),
            yt_takeout_pair(t, base + 3 * 60_000, Some((EventType::Complete, 180_000))),
            yt_takeout_pair(t, base + 15_000, Some((EventType::Complete, 180_000))),
        ];
        assert_eq!(lib.import_youtube_takeout_plays(&batch).unwrap(), 3);
        let starts: Vec<i64> = lib
            .events_of_track(t, 20)
            .unwrap()
            .into_iter()
            .filter(|e| e.event_type == EventType::Start)
            .map(|e| e.ts)
            .collect();
        assert_eq!(starts.len(), 4, "1 local + 3 distinct Takeout plays");
        assert!(!starts.contains(&(base + 15_000)), "closest play within ±5 min was deduplicated");
        assert!(starts.contains(&(base + 3 * 60_000)), "genuine second play was not stolen");
        assert!(starts.contains(&(base + 3_600_000 + 10_000)), "guest play did not suppress owner Takeout");
    }

    #[test]
    fn youtube_takeout_exact_local_match_consumes_local_play_so_repeat_listen_survives() {
        let lib = lib();
        let yt = FakeService::youtube().tracks();
        let t = lib.upsert_stream_track(&yt[0]).unwrap();
        let noon = 20_415 * DAY_MS + 12 * 3_600_000;

        // Local play at 12:00 for a 3-minute track.
        let local = Event::new(t, EventType::Start, noon, DeviceId("pc".into()));
        lib.record_event_raw(&local).unwrap();

        // Takeout has an exact match at 12:00 AND a legitimate repeat listen at 12:03.
        let batch = [
            yt_takeout_pair(t, noon, Some((EventType::Complete, 180_000))),
            yt_takeout_pair(t, noon + 3 * 60_000, Some((EventType::Complete, 180_000))),
        ];
        assert_eq!(
            lib.import_youtube_takeout_plays(&batch).unwrap(),
            1,
            "12:00 deduped against local play, 12:03 repeat listen imported"
        );
        assert_eq!(
            lib.import_youtube_takeout_plays(&batch).unwrap(),
            0,
            "re-importing is idempotent"
        );
        let starts: Vec<i64> = lib
            .events_of_track(t, 10)
            .unwrap()
            .into_iter()
            .filter(|e| e.event_type == EventType::Start)
            .map(|e| e.ts)
            .collect();
        assert_eq!(starts.len(), 2);
        assert!(starts.contains(&noon));
        assert!(starts.contains(&(noon + 3 * 60_000)));
    }

    #[test]
    fn youtube_takeout_carries_claimed_local_ids_across_utc_midnight_batches() {
        let lib = lib();
        let yt = FakeService::youtube().tracks();
        let t = lib.upsert_stream_track(&yt[0]).unwrap();
        let midnight = 20_420 * DAY_MS;

        // One real local play right at UTC midnight (00:00:00).
        let local = Event::new(t, EventType::Start, midnight, DeviceId("pc".into()));
        lib.record_event_raw(&local).unwrap();

        // Two separate batches spanning UTC midnight, both within ±5 min of 00:00:00:
        // Batch 1 (Day 1 23:58:00) claims the local play; Batch 2 (Day 2 00:01:00)
        // must NOT reuse that claimed local play and must be imported.
        let mut claimed = HashMap::new();
        let batch_day1 = [yt_takeout_pair(t, midnight - 2 * 60_000, Some((EventType::Complete, 180_000)))];
        let batch_day2 = [yt_takeout_pair(t, midnight + 60_000, Some((EventType::Complete, 180_000)))];
        assert_eq!(
            lib.import_youtube_takeout_plays_with_claimed(&batch_day1, &mut claimed).unwrap(),
            0
        );
        assert_eq!(claimed.len(), 1);
        assert_eq!(
            lib.import_youtube_takeout_plays_with_claimed(&batch_day2, &mut claimed).unwrap(),
            1,
            "claimed local play cannot suppress second listen across batch boundary"
        );
        let starts: Vec<i64> = lib
            .events_of_track(t, 10)
            .unwrap()
            .into_iter()
            .filter(|e| e.event_type == EventType::Start)
            .map(|e| e.ts)
            .collect();
        assert_eq!(starts.len(), 2);
        assert!(starts.contains(&midnight));
        assert!(starts.contains(&(midnight + 60_000)));
    }
}
