//! Backup bookkeeping: lossless masters and their replicas, torrent downloads
//! and the wishlist (tables `master`, `replica`, `download`, `wishlist`).
//!
//! These rows carry no foreign keys and are not part of the userdata export:
//! masters/downloads are rebuilt from `.musiclib/masters` sidecars and the
//! torrent client, so they stay out of the CRDT-synced user data.

use std::collections::{HashMap, HashSet};

use nikgob_core::model::{
    ArtistCredit, ArtistId, Codec, DeviceId, Download, DownloadStatus, Master, ReleaseId, Replica,
    SeedPolicy, SourceOrigin, TrackId, WishlistId, WishlistItem, WishlistOrigin, WishlistScope,
    WishlistStatus,
};
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::catalog::origin_columns;
use crate::db::Library;
use crate::error::{LibraryError, Result};
use crate::util::{get_enum, get_id, get_json, get_opt_id, now_ms};

const MASTER_COLS: &str =
    "track_id, codec, file_hash, size_bytes, origin_kind, origin_info_hash, origin_path, file_path";

/// Reads a master row (without replicas).
fn master_from_row(row: &Row<'_>) -> rusqlite::Result<Master> {
    let origin = match row.get::<_, Option<String>>(4)?.as_deref() {
        Some("torrent") => Some(SourceOrigin::Torrent {
            info_hash: row.get::<_, Option<String>>(5)?.unwrap_or_default(),
            path_in_torrent: row.get::<_, Option<String>>(6)?.unwrap_or_default(),
        }),
        Some("stream") => Some(SourceOrigin::Stream),
        Some(_) => Some(SourceOrigin::Inbox),
        None => None,
    };
    Ok(Master {
        track_id: get_id(row, 0)?,
        codec: Codec::parse(&row.get::<_, String>(1)?),
        file_hash: row.get(2)?,
        size_bytes: row.get::<_, i64>(3)? as u64,
        origin,
        file_path: row.get(7)?,
        replicas: Vec::new(),
    })
}

fn replicas_of(conn: &Connection, file_hash: &str) -> Result<Vec<Replica>> {
    let mut stmt = conn.prepare_cached(
        "SELECT file_hash, node_id, verified_at FROM replica WHERE file_hash = ?1 ORDER BY node_id",
    )?;
    let rows = stmt.query_map([file_hash], |r| {
        Ok(Replica {
            file_hash: r.get(0)?,
            node_id: DeviceId(r.get(1)?),
            verified_at: r.get(2)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Loads replicas for every master in the list.
fn with_replicas(conn: &Connection, mut masters: Vec<Master>) -> Result<Vec<Master>> {
    for m in &mut masters {
        m.replicas = replicas_of(conn, &m.file_hash)?;
    }
    Ok(masters)
}

fn upsert_replica(conn: &Connection, r: &Replica) -> Result<()> {
    conn.execute(
        "INSERT INTO replica(file_hash, node_id, verified_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(file_hash, node_id) DO UPDATE SET verified_at = excluded.verified_at",
        params![r.file_hash, r.node_id.as_str(), r.verified_at],
    )?;
    Ok(())
}

const DOWNLOAD_COLS: &str = "info_hash, magnet, torrent_file, selected_files, status, \
    seed_policy, bytes_up, bytes_down, wishlist_id, created_at, updated_at";

fn download_from_row(row: &Row<'_>) -> rusqlite::Result<Download> {
    Ok(Download {
        info_hash: row.get(0)?,
        magnet: row.get(1)?,
        torrent_file: row.get(2)?,
        selected_files: get_json(row, 3)?,
        status: get_enum::<DownloadStatus>(row, 4)?,
        seed_policy: get_enum::<SeedPolicy>(row, 5)?,
        bytes_up: row.get::<_, i64>(6)? as u64,
        bytes_down: row.get::<_, i64>(7)? as u64,
        wishlist_id: get_opt_id::<WishlistId>(row, 8)?,
        created_at: row.get(9)?,
        updated_at: row.get(10)?,
    })
}

const WISHLIST_COLS: &str = "id, title, artist, recording_mbid, isrc, spotify_id, youtube_id, \
    status, candidates_json, created_at, updated_at, track_id, release_id, scope, origin, \
    attempts, next_try_at, note, better_than";

fn wishlist_from_row(row: &Row<'_>) -> rusqlite::Result<WishlistItem> {
    Ok(WishlistItem {
        id: get_id(row, 0)?,
        title: row.get(1)?,
        artist: row.get(2)?,
        recording_mbid: row.get(3)?,
        isrc: row.get(4)?,
        spotify_id: row.get(5)?,
        youtube_id: row.get(6)?,
        status: get_enum::<WishlistStatus>(row, 7)?,
        candidates_json: row.get(8)?,
        created_at: row.get(9)?,
        updated_at: row.get(10)?,
        track_id: get_opt_id(row, 11)?,
        release_id: get_opt_id(row, 12)?,
        scope: get_enum::<WishlistScope>(row, 13)?,
        origin: get_enum::<WishlistOrigin>(row, 14)?,
        attempts: row.get::<_, i64>(15)?.max(0) as u32,
        next_try_at: row.get(16)?,
        note: row.get(17)?,
        better_than: row.get(18)?,
    })
}


// ------------------------------------------------- wishlist and the files

/// Statuses of an item that did not start: no search, download or
/// «Подтверди» of the pipeline is under way.
const UNSTARTED: &str = "('new', 'waiting', 'no_torrent')";

/// SQL: the track `col` has a file better than audio saved from a stream
/// (that copy keeps its item searching for a torrent).
fn has_file(col: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM source s WHERE s.track_id = {col} AND s.kind = 'local_file'
                   AND s.trashed_at IS NULL AND s.available = 1 AND s.quality_score > {})",
        nikgob_core::model::score::SAVED_STREAM
    )
}

/// SQL: another live track of the recording of the track `col` (the same
/// song on another album, see `recordings`) has a file: a track item of it
/// needs no download.
pub(crate) fn has_recording_file(col: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM recording_link ra
                   JOIN recording_link rb ON rb.recording = ra.recording AND rb.track_id != ra.track_id
                   JOIN track rt ON rt.id = rb.track_id
                  WHERE ra.track_id = {col} AND rt.deleted_at IS NULL AND {})",
        has_file("rb.track_id")
    )
}

/// SQL: the track `col` has a file, or the same recording on another album
/// has one.
fn has_song_file(col: &str) -> String {
    format!("({} OR {})", has_file(col), has_recording_file(col))
}

/// SQL: every live track of the release `col` has a file (or its recording
/// on another album does), and the release knows its whole tracklist (no count,
/// or as many tracks as it says).
fn release_has_files(col: &str) -> String {
    format!(
        "(EXISTS (SELECT 1 FROM track t WHERE t.release_id = {col} AND t.deleted_at IS NULL)
          AND NOT EXISTS (SELECT 1 FROM track t WHERE t.release_id = {col} AND t.deleted_at IS NULL
                           AND NOT {})
          AND coalesce((SELECT total_tracks FROM release r WHERE r.id = {col}), 0)
              <= (SELECT count(*) FROM track t WHERE t.release_id = {col} AND t.deleted_at IS NULL))",
        has_song_file("t.id")
    )
}

/// The unstarted items of `track` are «Скачано» once it has a file, and an
/// unstarted album item of its release once every track of it has one
/// (an import, a rescan, a merge into the track with the file). Items the
/// pipeline handles settle there, and so do the ones that look for a better
/// copy of a file (they have one from the start). Returns how many items it
/// settled.
pub(crate) fn settle_wishlist_in(tx: &Connection, track: &str) -> Result<usize> {
    let now = now_ms();
    let mut n = tx.execute(
        &format!(
            "UPDATE wishlist SET status = 'done', next_try_at = NULL, note = 'Скачано', updated_at = ?2
              WHERE scope = 'track' AND track_id = ?1 AND status IN {UNSTARTED} AND origin != 'upgrade' AND {}",
            has_song_file("?1")
        ),
        params![track, now],
    )?;
    // The same recording on another album wished for as a track: this file
    // is its song too.
    n += tx.execute(
        &format!(
            "UPDATE wishlist SET status = 'done', next_try_at = NULL, note = 'Скачано', updated_at = ?2
              WHERE scope = 'track' AND status IN {UNSTARTED} AND origin != 'upgrade'
                AND track_id IN (SELECT rb.track_id FROM recording_link ra
                                   JOIN recording_link rb ON rb.recording = ra.recording AND rb.track_id != ra.track_id
                                  WHERE ra.track_id = ?1)
                AND {}",
            has_file("?1")
        ),
        params![track, now],
    )?;
    let mut releases: Vec<String> = Vec::new();
    {
        let mut s = tx.prepare(
            "SELECT DISTINCT release_id FROM track
              WHERE release_id IS NOT NULL AND deleted_at IS NULL
                AND (id = ?1
                     OR id IN (SELECT rb.track_id FROM recording_link ra
                                 JOIN recording_link rb ON rb.recording = ra.recording
                                WHERE ra.track_id = ?1))",
        )?;
        for r in s.query_map([track], |r| r.get::<_, String>(0))? {
            releases.push(r?);
        }
    }
    for r in releases {
        n += tx.execute(
            &format!(
                "UPDATE wishlist SET status = 'done', next_try_at = NULL, note = 'Скачано', updated_at = ?2
                  WHERE scope = 'album' AND release_id = ?1 AND status IN {UNSTARTED} AND origin != 'upgrade' AND {}",
                release_has_files("?1")
            ),
            params![r, now],
        )?;
    }
    Ok(n)
}

/// Every unstarted item whose track (every track of whose album) has a file
/// is «Скачано». Returns how many it settled.
pub(crate) fn settle_downloaded_in(tx: &Connection) -> Result<usize> {
    let now = now_ms();
    let tracks = tx.execute(
        &format!(
            "UPDATE wishlist SET status = 'done', next_try_at = NULL, note = 'Скачано', updated_at = ?1
              WHERE scope = 'track' AND track_id IS NOT NULL AND status IN {UNSTARTED} AND origin != 'upgrade' AND {}",
            has_song_file("wishlist.track_id")
        ),
        [now],
    )?;
    let albums = tx.execute(
        &format!(
            "UPDATE wishlist SET status = 'done', next_try_at = NULL, note = 'Скачано', updated_at = ?1
              WHERE scope = 'album' AND release_id IS NOT NULL AND status IN {UNSTARTED} AND origin != 'upgrade' AND {}",
            release_has_files("wishlist.release_id")
        ),
        [now],
    )?;
    Ok(tracks + albums)
}

/// SQL: the track item `w` is covered by an open album item of its release
/// (the album's search takes the track along). Track items explicitly queued
/// as `new` are only covered while the album item itself is actively running
/// or immediately due — if the album wish is backed off or `no_torrent`, a
/// manual per-track download or automatic album-to-track fallback runs freely.
fn covered_by_album(w: &str) -> String {
    format!(
        "({w}.scope = 'track' AND {w}.status IN {UNSTARTED} AND EXISTS (
            SELECT 1 FROM wishlist a
             WHERE a.scope = 'album' AND a.id != {w}.id
               AND a.status NOT IN ('done', 'dismissed', 'failed') AND a.origin != 'upgrade'
               AND ({w}.status != 'new'
                    OR a.status IN ('searching', 'downloading', 'confirm')
                    OR (a.status = 'new' AND a.next_try_at IS NULL))
               AND a.release_id = coalesce({w}.release_id, (SELECT t.release_id FROM track t WHERE t.id = {w}.track_id))))"
    )
}

/// An album item takes the history of the unstarted track items of its
/// album it covers: the oldest one's date and the most searches. Returns
/// how many album items changed.
pub(crate) fn fold_track_items_in(tx: &Connection) -> Result<usize> {
    let open_album = "a.scope = 'album' AND a.release_id IS NOT NULL AND a.status NOT IN ('done', 'dismissed', 'failed')";
    let covered = format!(
        "SELECT w.created_at, w.attempts FROM wishlist w
          WHERE w.scope = 'track' AND w.status IN {UNSTARTED}
            AND coalesce(w.release_id, (SELECT t.release_id FROM track t WHERE t.id = w.track_id)) = a.release_id"
    );
    Ok(tx.execute(
        &format!(
            "UPDATE wishlist AS a SET
                created_at = min(a.created_at, coalesce((SELECT min(c.created_at) FROM ({covered}) c), a.created_at)),
                attempts = max(a.attempts, coalesce((SELECT max(c.attempts) FROM ({covered}) c), 0))
              WHERE {open_album}
                AND (a.created_at > coalesce((SELECT min(c.created_at) FROM ({covered}) c), a.created_at)
                  OR a.attempts < coalesce((SELECT max(c.attempts) FROM ({covered}) c), 0))"
        ),
        [],
    )?)
}

/// Per-track metadata loaded in batch for [`Library::wishlist_publish_meta`].
#[derive(Clone, Debug, Default)]
pub struct WishlistTrackMeta {
    pub release_id: Option<ReleaseId>,
    pub artist_id: Option<ArtistId>,
    /// True when the track's active source is a local temporary stream copy
    /// (`quality_score <= SAVED_STREAM`) and no other recording has a real file.
    pub has_saved_copy: bool,
    /// True when another live track of the same recording has a real local file.
    pub recording_has_file: bool,
}

/// Batched read-only snapshot of everything `publish_wishlist` needs in a
/// single SQLite read lock.
#[derive(Clone, Debug, Default)]
pub struct WishlistPublishMeta {
    /// Non-covered wishlist items, oldest first.
    pub items: Vec<WishlistItem>,
    pub tracks: HashMap<TrackId, WishlistTrackMeta>,
    /// `release_id -> (title, artist_display, first_artist_id)`.
    pub releases: HashMap<ReleaseId, (String, String, Option<ArtistId>)>,
    /// `artist_id -> name`.
    pub artists: HashMap<ArtistId, String>,
}

fn wishlist_covered_in(c: &Connection) -> Result<HashSet<WishlistId>> {
    let sql = format!(
        "SELECT w.id FROM wishlist w
          WHERE (w.status IN {UNSTARTED} AND w.origin != 'upgrade' AND (
                   (w.scope = 'track' AND w.track_id IS NOT NULL AND {})
                OR (w.scope = 'album' AND w.release_id IS NOT NULL AND {})))
             OR {}",
        has_song_file("w.track_id"),
        release_has_files("w.release_id"),
        covered_by_album("w")
    );
    let mut stmt = c.prepare_cached(&sql)?;
    let rows = stmt.query_map([], |r| get_id(r, 0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

impl Library {
    // ------------------------------------------------------------ masters

    /// Inserts or replaces the master of `master.track_id` and upserts its
    /// replicas (replicas not listed are left alone).
    pub fn put_master(&self, master: &Master) -> Result<()> {
        self.write(|tx| put_master_in(tx, master))
    }

    /// [`Self::put_master`], on the disk when it returns (see
    /// `Library::write_durable`): a master's source is deleted only after it.
    pub fn put_master_durable(&self, master: &Master) -> Result<()> {
        self.write_durable(|tx| put_master_in(tx, master))
    }
}

fn put_master_in(tx: &Connection, master: &Master) -> Result<()> {
    let (kind, info_hash, path) = match master.origin.as_ref().map(origin_columns) {
        Some((k, h, p)) => (Some(k), h, p),
        None => (None, None, None),
    };
    tx.execute(
        "INSERT INTO master(track_id, codec, file_hash, size_bytes,
                            origin_kind, origin_info_hash, origin_path, file_path)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(track_id) DO UPDATE SET
            codec = excluded.codec, file_hash = excluded.file_hash,
            size_bytes = excluded.size_bytes, origin_kind = excluded.origin_kind,
            origin_info_hash = excluded.origin_info_hash,
            origin_path = excluded.origin_path, file_path = excluded.file_path",
        params![
            master.track_id.to_string(),
            master.codec.as_str(),
            master.file_hash,
            master.size_bytes as i64,
            kind,
            info_hash,
            path,
            master.file_path
        ],
    )?;
    for r in &master.replicas {
        upsert_replica(tx, r)?;
    }
    Ok(())
}

impl Library {
    /// The master of a track, with its replicas.
    pub fn get_master(&self, track: TrackId) -> Result<Option<Master>> {
        self.read(|c| {
            let m = c
                .query_row(
                    &format!("SELECT {MASTER_COLS} FROM master WHERE track_id = ?1"),
                    [track.to_string()],
                    master_from_row,
                )
                .optional()?;
            Ok(with_replicas(c, m.into_iter().collect())?.pop())
        })
    }

    /// All masters that came out of the torrent `info_hash`.
    pub fn masters_of_torrent(&self, info_hash: &str) -> Result<Vec<Master>> {
        self.read(|c| {
            let mut stmt = c.prepare_cached(&format!(
                "SELECT {MASTER_COLS} FROM master
                  WHERE origin_kind = 'torrent' AND origin_info_hash = ?1
                  ORDER BY origin_path, track_id"
            ))?;
            let masters = stmt
                .query_map([info_hash], master_from_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            with_replicas(c, masters)
        })
    }

    /// Masters no other verified owner device or cloud target holds a replica of yet, up to `limit`.
    pub fn masters_without_replicas(&self, limit: usize) -> Result<Vec<Master>> {
        let me = self.device_id();
        self.read(|c| {
            let mut stmt = c.prepare_cached(&format!(
                "SELECT {MASTER_COLS} FROM master m
                  WHERE NOT EXISTS (
                      SELECT 1 FROM replica r
                       WHERE r.file_hash = m.file_hash
                         AND r.verified_at IS NOT NULL
                         AND r.node_id <> ?2
                         AND (r.node_id LIKE 'cloud:%'
                              OR EXISTS (SELECT 1 FROM node n WHERE n.id = r.node_id AND n.scope = 'owner'))
                  )
                  ORDER BY track_id LIMIT ?1"
            ))?;
            let masters = stmt
                .query_map(params![limit as i64, me.as_str()], master_from_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(masters)
        })
    }

    /// Each master file here and its bytes: a file several masters share
    /// (a disc image) once, by the largest size one of them tells.
    pub fn master_sizes(&self) -> Result<Vec<(String, u64)>> {
        self.read(|c| {
            let mut stmt = c.prepare_cached("SELECT file_hash, max(size_bytes) FROM master GROUP BY file_hash ORDER BY file_hash")?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get::<_, i64>(1)?.max(0) as u64)))?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    /// The files a verified copy on device `node` is noted for.
    pub fn replica_hashes(&self, node: &str) -> Result<HashSet<String>> {
        self.read(|c| {
            let mut stmt = c.prepare_cached("SELECT file_hash FROM replica WHERE node_id = ?1 AND verified_at IS NOT NULL")?;
            let rows = stmt.query_map([node], |r| r.get(0))?;
            Ok(rows.collect::<rusqlite::Result<HashSet<_>>>()?)
        })
    }

    /// Updates the in-torrent path of a torrent-origin master (the file was
    /// moved out of the torrent folder; the origin stays the torrent).
    /// Durably: the payload is deleted right after.
    pub fn set_master_origin_path(&self, track: TrackId, path: &str) -> Result<()> {
        self.write_durable(|tx| {
            let kind: Option<Option<String>> = tx
                .query_row(
                    "SELECT origin_kind FROM master WHERE track_id = ?1",
                    [track.to_string()],
                    |r| r.get(0),
                )
                .optional()?;
            match kind {
                None => Err(LibraryError::not_found("master", track)),
                Some(Some(k)) if k == "torrent" => {
                    tx.execute(
                        "UPDATE master SET origin_path = ?2 WHERE track_id = ?1",
                        params![track.to_string(), path],
                    )?;
                    Ok(())
                }
                Some(_) => Err(LibraryError::Invalid(format!(
                    "master {track} does not come from a torrent"
                ))),
            }
        })
    }

    /// Sets where the master of `track` is kept under its name in the
    /// masters folder (a torrent's master taken out of `Downloads/`: its
    /// in-torrent path too, as [`Self::set_master_origin_path`] does).
    /// Durably: the payload is deleted right after.
    pub fn set_master_file(&self, track: TrackId, path: &str) -> Result<()> {
        self.write_durable(|tx| {
            let n = tx.execute(
                "UPDATE master SET file_path = ?2,
                        origin_path = CASE WHEN origin_kind = 'torrent' THEN ?2 ELSE origin_path END
                  WHERE track_id = ?1",
                params![track.to_string(), path],
            )?;
            if n == 0 {
                return Err(LibraryError::not_found("master", track));
            }
            Ok(())
        })
    }

    /// The paths masters of the file `file_hash` are kept at by name (see
    /// [`Master::file_path`]), the oldest row first.
    pub fn master_files_of_hash(&self, file_hash: &str) -> Result<Vec<String>> {
        self.read(|c| {
            let mut stmt = c.prepare_cached(
                "SELECT DISTINCT file_path FROM master WHERE file_hash = ?1 AND file_path IS NOT NULL ORDER BY file_path",
            )?;
            let rows = stmt.query_map([file_hash], |r| r.get(0))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// How many masters keep their file by name at `path`.
    pub fn masters_at(&self, path: &str) -> Result<usize> {
        self.read(|c| {
            let n: i64 = c.query_row("SELECT count(*) FROM master WHERE file_path = ?1", [path], |r| r.get(0))?;
            Ok(n.max(0) as usize)
        })
    }

    /// The paths of every master kept by name, once each.
    pub fn master_file_paths(&self) -> Result<Vec<String>> {
        self.read(|c| {
            let mut stmt = c.prepare("SELECT DISTINCT file_path FROM master WHERE file_path IS NOT NULL")?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
        })
    }

    /// Atomically rewrites `origin_path` and `file_path` for every master
    /// living anywhere under `old_dir` (both flat `{file_hash}.<ext>` masters
    /// and named album-folder masters) to point at the corresponding relative
    /// path under `new_dir`. Returns the number of rows updated.
    pub fn relocate_master_paths(
        &self,
        old_dir: &std::path::Path,
        new_dir: &std::path::Path,
    ) -> Result<usize> {
        self.write(|tx| {
            let rows: Vec<(String, Option<String>, Option<String>)> = {
                let mut stmt = tx.prepare_cached(
                    "SELECT track_id, origin_path, file_path FROM master
                      WHERE origin_path IS NOT NULL OR file_path IS NOT NULL",
                )?;
                let mapped = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
                mapped.collect::<rusqlite::Result<_>>()?
            };
            let mut updated = 0usize;
            for (track_id, origin_path, file_path) in rows {
                let new_origin = origin_path
                    .as_deref()
                    .and_then(|s| std::path::Path::new(s).strip_prefix(old_dir).ok())
                    .map(|rel| new_dir.join(rel).to_string_lossy().into_owned());
                let new_file = file_path
                    .as_deref()
                    .and_then(|s| std::path::Path::new(s).strip_prefix(old_dir).ok())
                    .map(|rel| new_dir.join(rel).to_string_lossy().into_owned());
                if new_origin.is_some() || new_file.is_some() {
                    tx.execute(
                        "UPDATE master
                            SET origin_path = COALESCE(?2, origin_path),
                                file_path   = COALESCE(?3, file_path)
                          WHERE track_id = ?1",
                        params![track_id, new_origin, new_file],
                    )?;
                    updated += 1;
                }
            }
            Ok(updated)
        })
    }

    /// How many tracks have the file `file_hash` as their master (the
    /// image of a single-file rip is the master of all its tracks).
    pub fn master_users(&self, file_hash: &str) -> Result<usize> {
        self.read(|c| {
            let n: i64 = c.query_row("SELECT count(*) FROM master WHERE file_hash = ?1", [file_hash], |r| r.get(0))?;
            Ok(n.max(0) as usize)
        })
    }

    /// Inserts or updates one replica.
    pub fn put_replica(&self, replica: &Replica) -> Result<()> {
        self.write(|tx| upsert_replica(tx, replica))
    }

    /// Removes the master and, when no other master shares its file, the
    /// replicas. Returns whether a master existed.
    pub fn delete_master(&self, track: TrackId) -> Result<bool> {
        self.write(|tx| {
            let hash: Option<String> = tx
                .query_row(
                    "SELECT file_hash FROM master WHERE track_id = ?1",
                    [track.to_string()],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(hash) = hash else {
                return Ok(false);
            };
            tx.execute(
                "DELETE FROM master WHERE track_id = ?1",
                [track.to_string()],
            )?;
            tx.execute(
                "DELETE FROM replica WHERE file_hash = ?1
                   AND NOT EXISTS (SELECT 1 FROM master WHERE file_hash = ?1)",
                [hash],
            )?;
            Ok(true)
        })
    }

    // ---------------------------------------------------------- downloads

    /// Inserts or updates a download by `info_hash` (`created_at` of an
    /// existing row is kept).
    pub fn put_download(&self, d: &Download) -> Result<()> {
        let selected = serde_json::to_string(&d.selected_files)?;
        self.write(|tx| {
            tx.execute(
                "INSERT INTO download(info_hash, magnet, torrent_file, selected_files, status,
                                      seed_policy, bytes_up, bytes_down, wishlist_id,
                                      created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                 ON CONFLICT(info_hash) DO UPDATE SET
                    magnet = excluded.magnet, torrent_file = excluded.torrent_file,
                    selected_files = excluded.selected_files, status = excluded.status,
                    seed_policy = excluded.seed_policy, bytes_up = excluded.bytes_up,
                    bytes_down = excluded.bytes_down, wishlist_id = excluded.wishlist_id,
                    updated_at = excluded.updated_at",
                params![
                    d.info_hash,
                    d.magnet,
                    d.torrent_file,
                    selected,
                    d.status.as_str(),
                    d.seed_policy.as_str(),
                    d.bytes_up as i64,
                    d.bytes_down as i64,
                    d.wishlist_id.map(|w| w.to_string()),
                    d.created_at,
                    d.updated_at
                ],
            )?;
            Ok(())
        })
    }

    pub fn get_download(&self, info_hash: &str) -> Result<Option<Download>> {
        self.read(|c| {
            Ok(c.query_row(
                &format!("SELECT {DOWNLOAD_COLS} FROM download WHERE info_hash = ?1"),
                [info_hash],
                download_from_row,
            )
            .optional()?)
        })
    }

    /// All downloads, newest first.
    pub fn list_downloads(&self) -> Result<Vec<Download>> {
        self.read(|c| {
            let mut stmt = c.prepare_cached(&format!(
                "SELECT {DOWNLOAD_COLS} FROM download ORDER BY created_at DESC, info_hash"
            ))?;
            let rows = stmt
                .query_map([], download_from_row)?
                .collect::<rusqlite::Result<_>>()?;
            Ok(rows)
        })
    }

    /// Stores the torrent client's progress and bumps `updated_at`.
    pub fn update_download_progress(
        &self,
        info_hash: &str,
        status: DownloadStatus,
        bytes_up: u64,
        bytes_down: u64,
    ) -> Result<()> {
        self.write(|tx| {
            let n = tx.execute(
                "UPDATE download SET status = ?2, bytes_up = ?3, bytes_down = ?4, updated_at = ?5
                  WHERE info_hash = ?1",
                params![
                    info_hash,
                    status.as_str(),
                    bytes_up as i64,
                    bytes_down as i64,
                    now_ms()
                ],
            )?;
            if n == 0 {
                return Err(LibraryError::not_found("download", info_hash));
            }
            Ok(())
        })
    }

    /// Returns whether the download existed.
    pub fn delete_download(&self, info_hash: &str) -> Result<bool> {
        self.write(|tx| {
            Ok(tx.execute("DELETE FROM download WHERE info_hash = ?1", [info_hash])? > 0)
        })
    }

    // ----------------------------------------------------------- wishlist

    /// Inserts or updates a wishlist item (`created_at` of an existing row is kept).
    pub fn put_wishlist_item(&self, w: &WishlistItem) -> Result<()> {
        self.write(|tx| {
            tx.execute(
                "INSERT INTO wishlist(id, title, artist, recording_mbid, isrc, spotify_id,
                                      youtube_id, status, candidates_json, created_at, updated_at,
                                      track_id, release_id, scope, origin, attempts, next_try_at,
                                      note, better_than)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
                         ?17, ?18, ?19)
                 ON CONFLICT(id) DO UPDATE SET
                    title = excluded.title, artist = excluded.artist,
                    recording_mbid = excluded.recording_mbid, isrc = excluded.isrc,
                    spotify_id = excluded.spotify_id, youtube_id = excluded.youtube_id,
                    status = excluded.status, candidates_json = excluded.candidates_json,
                    updated_at = excluded.updated_at, track_id = excluded.track_id,
                    release_id = excluded.release_id, scope = excluded.scope,
                    origin = excluded.origin, attempts = excluded.attempts,
                    next_try_at = excluded.next_try_at, note = excluded.note,
                    better_than = excluded.better_than",
                params![
                    w.id.to_string(),
                    w.title,
                    w.artist,
                    w.recording_mbid,
                    w.isrc,
                    w.spotify_id,
                    w.youtube_id,
                    w.status.as_str(),
                    w.candidates_json,
                    w.created_at,
                    w.updated_at,
                    w.track_id.map(|t| t.to_string()),
                    w.release_id.map(|r| r.to_string()),
                    w.scope.as_str(),
                    w.origin.as_str(),
                    w.attempts,
                    w.next_try_at,
                    w.note,
                    w.better_than
                ],
            )?;
            Ok(())
        })
    }

    pub fn get_wishlist_item(&self, id: WishlistId) -> Result<Option<WishlistItem>> {
        self.read_one(|c| {
            Ok(c.query_row(
                &format!("SELECT {WISHLIST_COLS} FROM wishlist WHERE id = ?1"),
                [id.to_string()],
                wishlist_from_row,
            )
            .optional()?)
        })
    }

    /// Wishlist items in one status, oldest first.
    pub fn list_wishlist_by_status(&self, status: WishlistStatus) -> Result<Vec<WishlistItem>> {
        self.read(|c| {
            let mut stmt = c.prepare_cached(&format!(
                "SELECT {WISHLIST_COLS} FROM wishlist WHERE status = ?1 ORDER BY created_at, id"
            ))?;
            let rows = stmt
                .query_map([status.as_str()], wishlist_from_row)?
                .collect::<rusqlite::Result<_>>()?;
            Ok(rows)
        })
    }

    /// Every wishlist item, oldest first.
    pub fn list_wishlist(&self) -> Result<Vec<WishlistItem>> {
        self.wishlist_where("1 ORDER BY created_at, id", rusqlite::params![])
    }

    /// Items for a track, oldest first.
    pub fn wishlist_for_track(&self, track: TrackId) -> Result<Vec<WishlistItem>> {
        self.wishlist_where("track_id = ?1 ORDER BY created_at, id", rusqlite::params![track.to_string()])
    }

    /// Items for an album, oldest first.
    pub fn wishlist_for_release(&self, release: ReleaseId) -> Result<Vec<WishlistItem>> {
        self.wishlist_where("release_id = ?1 ORDER BY created_at, id", rusqlite::params![release.to_string()])
    }

    /// Items in `status` whose `next_try_at` is unset or not after `now`,
    /// oldest first, at most `limit`. The ones that look for a better copy
    /// of a file are left out: they go at their own pace ([`Self::upgrades_due`]).
    pub fn wishlist_due(
        &self,
        status: WishlistStatus,
        now: nikgob_core::model::UnixMs,
        limit: u32,
    ) -> Result<Vec<WishlistItem>> {
        self.wishlist_where(
            "status = ?1 AND origin != 'upgrade' AND (next_try_at IS NULL OR next_try_at <= ?2)
              ORDER BY created_at, id LIMIT ?3",
            rusqlite::params![status.as_str(), now, limit],
        )
    }

    /// Items that look for a better copy of a file and are due: new ones,
    /// and those whose next search (`next_try_at`) came; the longest
    /// waiting first, at most `limit`.
    pub fn upgrades_due(&self, now: nikgob_core::model::UnixMs, limit: u32) -> Result<Vec<WishlistItem>> {
        self.wishlist_where(
            "origin = 'upgrade' AND status IN ('new', 'no_torrent') AND (next_try_at IS NULL OR next_try_at <= ?1)
              ORDER BY CASE WHEN status = 'new' THEN 0 ELSE 1 END, attempts, coalesce(next_try_at, 0), created_at, id LIMIT ?2",
            rusqlite::params![now, limit],
        )
    }

    /// Library tracks whose playing copy is a file below `below` (and
    /// better than audio saved from a stream, whose item looks for more
    /// already), with no wishlist item that is open or was turned down, of
    /// their own or of their album: the worst first, at most `limit`. With
    /// each, its album and its file's quality score.
    pub fn upgrade_candidates(&self, below: i32, limit: u32) -> Result<Vec<(TrackId, Option<ReleaseId>, i32)>> {
        self.read(|c| {
            let sql = format!(
                "SELECT t.id, t.release_id, s.quality_score FROM track t
                   JOIN source s ON s.track_id = t.id AND s.is_active = 1
                  WHERE t.deleted_at IS NULL AND s.kind = 'local_file' AND s.trashed_at IS NULL
                    AND s.available = 1 AND s.quality_score > {} AND s.quality_score < ?1
                    AND NOT EXISTS (SELECT 1 FROM master m WHERE m.track_id = t.id
                                     AND lower(m.codec) IN ('flac', 'alac', 'wav', 'aiff', 'wv', 'ape'))
                    AND NOT EXISTS (SELECT 1 FROM wishlist w WHERE w.scope = 'track' AND w.track_id = t.id
                                     AND w.status NOT IN ('done', 'failed'))
                    AND NOT EXISTS (SELECT 1 FROM wishlist w WHERE w.scope = 'album' AND t.release_id IS NOT NULL
                                     AND w.release_id = t.release_id AND w.status NOT IN ('done', 'failed'))
                  ORDER BY s.quality_score, t.id LIMIT ?2",
                nikgob_core::model::score::SAVED_STREAM
            );
            let mut stmt = c.prepare_cached(&sql)?;
            let rows = stmt.query_map(rusqlite::params![below, limit], |r| {
                Ok((get_id::<TrackId>(r, 0)?, get_opt_id::<ReleaseId>(r, 1)?, r.get::<_, i32>(2)?))
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// Some track of the album plays a file of its own a genuine lossless
    /// copy would really be better than: ranked below
    /// [`score::CD_LOSSLESS`](nikgob_core::model::score::CD_LOSSLESS) (an
    /// MP3, a fake FLAC, an Opus of a fake), and above audio saved from a
    /// stream. Our Opus of a genuine FLAC ranks as the FLAC: never one
    /// (see `nikgob_core::quality::can_get_better`).
    pub fn release_can_get_better(&self, release: ReleaseId) -> Result<bool> {
        self.read_one(|c| {
            let sql = format!(
                "SELECT EXISTS(SELECT 1 FROM track t
                   JOIN source s ON s.track_id = t.id AND s.is_active = 1
                  WHERE t.release_id = ?1 AND t.deleted_at IS NULL AND s.kind = 'local_file'
                    AND s.trashed_at IS NULL AND s.available = 1
                    AND s.quality_score > {} AND s.quality_score < {}
                    AND NOT EXISTS (SELECT 1 FROM master m WHERE m.track_id = t.id
                                     AND lower(m.codec) IN ('flac', 'alac', 'wav', 'aiff', 'wv', 'ape')))",
                nikgob_core::model::score::SAVED_STREAM,
                nikgob_core::model::score::CD_LOSSLESS
            );
            Ok(c.prepare_cached(&sql)?.query_row([release.to_string()], |r| r.get::<_, bool>(0))?)
        })
    }

    /// All albums matching [`Self::release_can_get_better`].
    pub fn releases_can_get_better(&self) -> Result<HashSet<ReleaseId>> {
        use nikgob_core::model::score;
        self.read_one(|c| {
            let mut stmt = c.prepare_cached(
                "SELECT DISTINCT t.release_id FROM track t
                   JOIN source s ON s.track_id = t.id AND s.is_active = 1
                  WHERE t.release_id IS NOT NULL AND t.deleted_at IS NULL AND s.kind = 'local_file'
                    AND s.trashed_at IS NULL AND s.available = 1
                    AND s.quality_score > ?1 AND s.quality_score < ?2
                    AND NOT EXISTS (SELECT 1 FROM master m WHERE m.track_id = t.id
                                     AND lower(m.codec) IN ('flac', 'alac', 'wav', 'aiff', 'wv', 'ape'))"
            )?;
            let rows = stmt.query_map(params![score::SAVED_STREAM, score::CD_LOSSLESS], |r| get_id(r, 0))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    fn wishlist_where(
        &self,
        filter: &str,
        params: &[&dyn rusqlite::ToSql],
    ) -> Result<Vec<WishlistItem>> {
        self.read(|c| {
            let mut stmt =
                c.prepare_cached(&format!("SELECT {WISHLIST_COLS} FROM wishlist WHERE {filter}"))?;
            let rows = stmt
                .query_map(params, wishlist_from_row)?
                .collect::<rusqlite::Result<_>>()?;
            Ok(rows)
        })
    }

    /// Sets the status (and note, when given) of an item, stamping
    /// `updated_at`. Returns whether the item exists.
    pub fn set_wishlist_status(
        &self,
        id: WishlistId,
        status: WishlistStatus,
        note: Option<&str>,
    ) -> Result<bool> {
        self.write(|tx| {
            Ok(tx.execute(
                "UPDATE wishlist SET status = ?2, note = coalesce(?3, note), updated_at = ?4
                  WHERE id = ?1",
                params![id.to_string(), status.as_str(), note, now_ms()],
            )? > 0)
        })
    }

    /// Every unstarted item whose track (album) has a file is «Скачано»
    /// (see [`settle_wishlist_in`]). Returns how many.
    pub fn settle_downloaded_wishlist(&self) -> Result<usize> {
        self.write(|tx| settle_downloaded_in(tx))
    }

    /// Items the pipeline leaves alone and «Хочу скачать» does not show:
    /// unstarted ones whose track (every track of whose album) has a file,
    /// and unstarted track items an open album item of their album covers.
    pub fn wishlist_covered(&self) -> Result<std::collections::HashSet<WishlistId>> {
        self.read(|c| wishlist_covered_in(c))
    }

    /// Loads non-covered wishlist items along with their track, release, artist,
    /// saved-copy, and recording-file metadata in one read lock.
    pub fn wishlist_publish_meta(&self) -> Result<WishlistPublishMeta> {
        self.read(|c| {
            let covered = wishlist_covered_in(c)?;
            let mut stmt = c.prepare_cached(&format!(
                "SELECT {WISHLIST_COLS} FROM wishlist WHERE 1 ORDER BY created_at, id"
            ))?;
            let items: Vec<WishlistItem> = stmt
                .query_map([], wishlist_from_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?
                .into_iter()
                .filter(|i| !covered.contains(&i.id))
                .collect();
            if items.is_empty() {
                return Ok(WishlistPublishMeta::default());
            }

            let track_sql = format!(
                "SELECT DISTINCT t.id, t.release_id, t.artist_credit,
                        EXISTS (SELECT 1 FROM source s
                                 WHERE s.track_id = t.id AND s.is_active = 1
                                   AND s.kind = 'local_file'
                                   AND s.quality_score <= {saved}) AS is_saved_copy,
                        {rec_has_file} AS rec_has_file
                   FROM track t
                   JOIN wishlist w ON w.track_id = t.id
                  WHERE t.deleted_at IS NULL",
                saved = nikgob_core::model::score::SAVED_STREAM,
                rec_has_file = has_recording_file("t.id"),
            );
            let mut tracks: HashMap<TrackId, WishlistTrackMeta> = HashMap::new();
            let mut artist_ids: HashSet<ArtistId> = HashSet::new();
            {
                let mut stmt = c.prepare_cached(&track_sql)?;
                let mut rows = stmt.query([])?;
                while let Some(r) = rows.next()? {
                    let id: TrackId = get_id(r, 0)?;
                    let release_id: Option<ReleaseId> = get_opt_id(r, 1)?;
                    let credit: ArtistCredit = get_json(r, 2)?;
                    let artist_id = credit.0.first().and_then(|p| p.artist_id);
                    if let Some(a) = artist_id {
                        artist_ids.insert(a);
                    }
                    let is_saved_copy: bool = r.get(3)?;
                    let rec_has_file: bool = r.get(4)?;
                    tracks.insert(
                        id,
                        WishlistTrackMeta {
                            release_id,
                            artist_id,
                            has_saved_copy: !rec_has_file && is_saved_copy,
                            recording_has_file: rec_has_file,
                        },
                    );
                }
            }

            let release_sql =
                "SELECT DISTINCT r.id, r.title, r.artist_credit
                   FROM release r
                  WHERE r.id IN (
                        SELECT release_id FROM wishlist WHERE release_id IS NOT NULL
                        UNION
                        SELECT t.release_id FROM track t
                          JOIN wishlist w ON w.track_id = t.id
                         WHERE t.release_id IS NOT NULL AND t.deleted_at IS NULL)";
            let mut releases: HashMap<ReleaseId, (String, String, Option<ArtistId>)> = HashMap::new();
            {
                let mut stmt = c.prepare_cached(release_sql)?;
                let mut rows = stmt.query([])?;
                while let Some(r) = rows.next()? {
                    let id: ReleaseId = get_id(r, 0)?;
                    let title: String = r.get(1)?;
                    let credit: ArtistCredit = get_json(r, 2)?;
                    let display = credit.display();
                    let artist_id = credit.0.first().and_then(|p| p.artist_id);
                    if let Some(a) = artist_id {
                        artist_ids.insert(a);
                    }
                    releases.insert(id, (title, display, artist_id));
                }
            }

            let mut artists: HashMap<ArtistId, String> = HashMap::with_capacity(artist_ids.len());
            if !artist_ids.is_empty() {
                let list = serde_json::to_string(&artist_ids.iter().map(ToString::to_string).collect::<Vec<_>>())?;
                let mut stmt = c.prepare_cached("SELECT id, name FROM artist WHERE id IN (SELECT value FROM json_each(?1))")?;
                let mut rows = stmt.query([list])?;
                while let Some(r) = rows.next()? {
                    artists.insert(get_id(r, 0)?, r.get(1)?);
                }
            }

            Ok(WishlistPublishMeta {
                items,
                tracks,
                releases,
                artists,
            })
        })
    }

    /// Returns whether the item existed.
    pub fn delete_wishlist_item(&self, id: WishlistId) -> Result<bool> {
        self.write(|tx| Ok(tx.execute("DELETE FROM wishlist WHERE id = ?1", [id.to_string()])? > 0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lib() -> Library {
        Library::open_in_memory().unwrap()
    }

    fn master(hash: &str, origin: Option<SourceOrigin>) -> Master {
        Master {
            track_id: TrackId::new(),
            codec: Codec::Flac,
            file_hash: hash.to_owned(),
            size_bytes: 12_345_678,
            origin,
            file_path: None,
            replicas: Vec::new(),
        }
    }

    fn torrent(hash: &str, path: &str) -> Option<SourceOrigin> {
        Some(SourceOrigin::Torrent {
            info_hash: hash.to_owned(),
            path_in_torrent: path.to_owned(),
        })
    }

    fn replica(hash: &str, node: &str, at: Option<i64>) -> Replica {
        Replica {
            file_hash: hash.to_owned(),
            node_id: node.into(),
            verified_at: at,
        }
    }

    #[test]
    fn master_roundtrip_and_upsert() {
        let lib = lib();
        let mut m = master("h1", torrent("ih", "A/01.flac"));
        m.replicas = vec![replica("h1", "pc", Some(5)), replica("h1", "pi", None)];
        lib.put_master(&m).unwrap();
        let got = lib.get_master(m.track_id).unwrap().unwrap();
        assert_eq!(got, m);
        assert!(lib.get_master(TrackId::new()).unwrap().is_none());

        // Upsert: change the file, re-verify one replica.
        m.size_bytes = 99;
        m.origin = None;
        m.replicas = vec![replica("h1", "pc", Some(9))];
        lib.put_master(&m).unwrap();
        let got = lib.get_master(m.track_id).unwrap().unwrap();
        assert_eq!(got.size_bytes, 99);
        assert_eq!(got.origin, None);
        assert_eq!(got.replicas.len(), 2);
        assert_eq!(got.replicas[0].verified_at, Some(9));

        for origin in [SourceOrigin::Inbox, SourceOrigin::Stream] {
            let m = master("hx", Some(origin));
            lib.put_master(&m).unwrap();
            assert_eq!(lib.get_master(m.track_id).unwrap().unwrap(), m);
        }
    }

    #[test]
    fn masters_of_torrent_and_origin_path() {
        let lib = lib();
        let a = master("a", torrent("ih1", "d/02.flac"));
        let b = master("b", torrent("ih1", "d/01.flac"));
        let c = master("c", torrent("ih2", "x.flac"));
        let d = master("d", Some(SourceOrigin::Inbox));
        for m in [&a, &b, &c, &d] {
            lib.put_master(m).unwrap();
        }
        let of1 = lib.masters_of_torrent("ih1").unwrap();
        assert_eq!(of1, vec![b.clone(), a.clone()]);
        assert!(lib.masters_of_torrent("nope").unwrap().is_empty());

        lib.set_master_origin_path(a.track_id, "masters/a.flac")
            .unwrap();
        let got = lib.get_master(a.track_id).unwrap().unwrap();
        assert_eq!(got.origin, torrent("ih1", "masters/a.flac"));
        assert!(matches!(
            lib.set_master_origin_path(d.track_id, "p"),
            Err(LibraryError::Invalid(_))
        ));
        assert!(matches!(
            lib.set_master_origin_path(TrackId::new(), "p"),
            Err(LibraryError::NotFound { .. })
        ));
    }

    /// A master kept by name carries its path through every write and read;
    /// a torrent's master taken out of Downloads points its origin there too.
    #[test]
    fn a_master_kept_by_name_keeps_its_path() {
        let lib = lib();
        let mut m = master("h", Some(SourceOrigin::Inbox));
        m.file_path = Some("/m/A/2001 - B/01 - C.flac".into());
        lib.put_master(&m).unwrap();
        assert_eq!(lib.get_master(m.track_id).unwrap().unwrap(), m);
        assert_eq!(lib.master_files_of_hash("h").unwrap(), vec!["/m/A/2001 - B/01 - C.flac".to_owned()]);
        assert!(lib.master_files_of_hash("other").unwrap().is_empty());

        let old = master("old", Some(SourceOrigin::Inbox));
        lib.put_master(&old).unwrap();
        assert_eq!(lib.get_master(old.track_id).unwrap().unwrap().file_path, None, "an older master has none");

        let t = master("t", torrent("ih", "Album/01.flac"));
        lib.put_master(&t).unwrap();
        lib.set_master_file(t.track_id, "/m/A/B/01 - C.flac").unwrap();
        let got = lib.get_master(t.track_id).unwrap().unwrap();
        assert_eq!(got.file_path.as_deref(), Some("/m/A/B/01 - C.flac"));
        assert_eq!(got.origin, torrent("ih", "/m/A/B/01 - C.flac"));
        assert!(matches!(lib.set_master_file(TrackId::new(), "p"), Err(LibraryError::NotFound { .. })));
    }

    /// How many rows keep a file by name at a path.
    #[test]
    fn rows_at_a_path_are_counted() {
        let lib = lib();
        let a = master("h", Some(SourceOrigin::Inbox));
        let b = master("h", torrent("ih", "x"));
        let c = master("other", Some(SourceOrigin::Inbox));
        for m in [&a, &b, &c] {
            lib.put_master(m).unwrap();
        }
        lib.set_master_file(a.track_id, "/m/A/01.flac").unwrap();
        lib.set_master_file(b.track_id, "/m/A/01.flac").unwrap();
        lib.set_master_file(c.track_id, "/m/B/01.flac").unwrap();
        assert_eq!(lib.masters_at("/m/A/01.flac").unwrap(), 2);
        assert_eq!(lib.masters_at("/m/B/01.flac").unwrap(), 1);
        assert_eq!(lib.masters_at("/m/C/01.flac").unwrap(), 0);
        let mut paths = lib.master_file_paths().unwrap();
        paths.sort();
        assert_eq!(paths, vec!["/m/A/01.flac".to_owned(), "/m/B/01.flac".to_owned()]);
    }

    /// A move of the masters folder repoints both flat masters and named
    /// album-folder masters under `old_dir` while leaving unrelated paths alone.
    #[test]
    fn a_folder_move_repoints_both_flat_and_named_masters() {
        let lib = lib();
        let old = std::path::Path::new("/old");
        let new_dir = std::path::Path::new("/new");
        let flat = master("a", torrent("ih", "x"));
        let named = master("b", torrent("ih", "y"));
        let deep = master("c", torrent("ih", "z"));
        let outside = master("d", torrent("ih", "w"));
        for m in [&flat, &named, &deep, &outside] {
            lib.put_master(m).unwrap();
        }
        lib.set_master_origin_path(flat.track_id, &old.join("a.flac").to_string_lossy()).unwrap();
        lib.set_master_file(named.track_id, &old.join("A").join("B").join("01 - C.flac").to_string_lossy()).unwrap();
        lib.set_master_origin_path(deep.track_id, &old.join("sub").join("c.flac").to_string_lossy()).unwrap();
        lib.set_master_file(outside.track_id, "/elsewhere/d.flac").unwrap();
        assert_eq!(lib.relocate_master_paths(old, new_dir).unwrap(), 3);
        let origin_path = |m: &Master| match lib.get_master(m.track_id).unwrap().unwrap().origin {
            Some(SourceOrigin::Torrent { path_in_torrent, .. }) => std::path::PathBuf::from(path_in_torrent),
            o => panic!("{o:?}"),
        };
        assert_eq!(origin_path(&flat), new_dir.join("a.flac"));
        assert_eq!(origin_path(&named), new_dir.join("A").join("B").join("01 - C.flac"));
        assert_eq!(
            lib.get_master(named.track_id).unwrap().unwrap().file_path.as_deref(),
            Some(new_dir.join("A").join("B").join("01 - C.flac").to_string_lossy().as_ref())
        );
        assert_eq!(origin_path(&deep), new_dir.join("sub").join("c.flac"));
        assert_eq!(
            lib.get_master(outside.track_id).unwrap().unwrap().file_path.as_deref(),
            Some("/elsewhere/d.flac")
        );
    }

    /// The online copy of the database is a whole, readable database.
    #[test]
    fn the_database_copies_itself_whole() {
        let dir = tempfile::tempdir().unwrap();
        let lib = Library::open(dir.path().join("library.sqlite")).unwrap();
        let m = master("h", Some(SourceOrigin::Inbox));
        lib.put_master(&m).unwrap();
        let to = dir.path().join("copy.sqlite");
        std::fs::File::create(&to).unwrap();
        lib.backup_to(&to).unwrap();
        let copy = Library::open(&to).unwrap();
        assert_eq!(copy.get_master(m.track_id).unwrap().unwrap(), m);
        assert!(Library::open_in_memory().unwrap().backup_to(&dir.path().join("x.sqlite")).is_err());
    }

    /// A copy in small steps while the player keeps writing ends whole:
    /// every row written before it began is in it.
    #[test]
    fn a_copy_in_steps_goes_on_while_the_library_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let lib = Library::open(dir.path().join("library.sqlite")).unwrap();
        let before: Vec<Master> = (0..300).map(|i| master(&format!("h{i}"), Some(SourceOrigin::Inbox))).collect();
        for m in &before {
            lib.put_master(m).unwrap();
        }
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let writer = {
            let (lib, stop) = (lib.clone(), stop.clone());
            std::thread::spawn(move || {
                let mut n = 0;
                while !stop.load(std::sync::atomic::Ordering::Relaxed) && n < 8 {
                    lib.put_master(&master(&format!("w{n}"), None)).unwrap();
                    n += 1;
                    std::thread::sleep(std::time::Duration::from_millis(15));
                }
            })
        };
        let to = dir.path().join("copy.sqlite");
        lib.backup_in_steps(&to, 2).unwrap();
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        writer.join().unwrap();
        let copy = Library::open(&to).unwrap();
        for m in &before {
            assert_eq!(copy.get_master(m.track_id).unwrap().as_ref(), Some(m));
        }
    }

    /// A master written durably is there like any other, and the writes
    /// after it are as quick as before (the full flush was for it alone).
    #[test]
    fn a_durable_master_leaves_later_writes_as_they_were() {
        let dir = tempfile::tempdir().unwrap();
        let lib = Library::open(dir.path().join("library.sqlite")).unwrap();
        let m = master("h", None);
        lib.put_master_durable(&m).unwrap();
        assert_eq!(lib.get_master(m.track_id).unwrap(), Some(m));
        let sync: i64 = lib.write(|tx| Ok(tx.query_row("PRAGMA synchronous", [], |r| r.get(0))?)).unwrap();
        assert_eq!(sync, 1, "NORMAL again");
    }

    /// While the library never stops changing the copy gives up (to be
    /// tried later) instead of ever taking one long step.
    #[test]
    fn a_copy_that_keeps_starting_over_gives_up() {
        let dir = tempfile::tempdir().unwrap();
        let lib = Library::open(dir.path().join("library.sqlite")).unwrap();
        for i in 0..300 {
            lib.put_master(&master(&format!("h{i}"), None)).unwrap();
        }
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let writer = {
            let (lib, stop) = (lib.clone(), stop.clone());
            std::thread::spawn(move || {
                let mut n = 0;
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    lib.put_master(&master(&format!("w{n}"), None)).unwrap();
                    n += 1;
                    std::thread::sleep(std::time::Duration::from_millis(3));
                }
            })
        };
        let gave_up = lib.backup_in_steps(&dir.path().join("copy.sqlite"), 1);
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        writer.join().unwrap();
        assert!(gave_up.is_err());
    }

    #[test]
    fn replicas_and_masters_without_replicas() {
        let lib = lib();
        let a = master("a", None);
        let b = master("b", None);
        lib.put_master(&a).unwrap();
        lib.put_master(&b).unwrap();
        assert_eq!(lib.masters_without_replicas(10).unwrap().len(), 2);
        assert_eq!(lib.masters_without_replicas(1).unwrap().len(), 1);

        // Self-receipt, guest peer, and unverified replicas must not satisfy backup check.
        let me = lib.device_id().to_string();
        lib.put_replica(&replica("a", &me, Some(1))).unwrap();
        lib.put_nodes(&[
            crate::NodeRow {
                id: "guest".into(),
                name: "Guest".into(),
                kind: "phone".into(),
                scope: "guest".into(),
                profile: "full".into(),
                ..Default::default()
            },
            crate::NodeRow {
                id: "server".into(),
                name: "Server".into(),
                kind: "server".into(),
                scope: "owner".into(),
                profile: "full".into(),
                ..Default::default()
            },
        ])
        .unwrap();
        lib.put_replica(&replica("a", "guest", Some(1))).unwrap();
        lib.put_replica(&replica("a", "server", None)).unwrap();
        assert_eq!(lib.masters_without_replicas(10).unwrap().len(), 2);

        lib.put_replica(&replica("a", "server", Some(1))).unwrap();
        let left = lib.masters_without_replicas(10).unwrap();
        assert_eq!(left, vec![b.clone()]);
        let got = lib.get_master(a.track_id).unwrap().unwrap();
        assert!(got.replicas.contains(&replica("a", "server", Some(1))));

        lib.put_replica(&replica("a", "server", Some(2))).unwrap();
        let got = lib.get_master(a.track_id).unwrap().unwrap();
        assert!(got.replicas.contains(&replica("a", "server", Some(2))));
    }

    #[test]
    fn delete_master_removes_replicas() {
        let lib = lib();
        let mut a = master("a", None);
        a.replicas = vec![replica("a", "pc", None)];
        lib.put_master(&a).unwrap();
        assert!(lib.delete_master(a.track_id).unwrap());
        assert!(lib.get_master(a.track_id).unwrap().is_none());
        assert!(!lib.delete_master(a.track_id).unwrap());
        let n: i64 = lib
            .read(|c| Ok(c.query_row("SELECT COUNT(*) FROM replica", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(n, 0);
    }

    fn download(hash: &str, created: i64) -> Download {
        Download {
            info_hash: hash.to_owned(),
            magnet: Some(format!("magnet:?xt=urn:btih:{hash}")),
            torrent_file: None,
            selected_files: vec!["a.flac".into(), "b/c.flac".into()],
            status: DownloadStatus::Queued,
            seed_policy: SeedPolicy::Keep,
            bytes_up: 0,
            bytes_down: 0,
            wishlist_id: Some(WishlistId::new()),
            created_at: created,
            updated_at: created,
        }
    }

    #[test]
    fn download_crud() {
        let lib = lib();
        let a = download("aa", 100);
        let b = download("bb", 200);
        lib.put_download(&a).unwrap();
        lib.put_download(&b).unwrap();
        assert_eq!(lib.get_download("aa").unwrap().unwrap(), a);
        assert!(lib.get_download("zz").unwrap().is_none());
        assert_eq!(lib.list_downloads().unwrap(), vec![b.clone(), a.clone()]);

        // Upsert keeps created_at.
        let mut a2 = a.clone();
        a2.created_at = 999;
        a2.status = DownloadStatus::Paused;
        a2.selected_files.clear();
        a2.wishlist_id = None;
        a2.updated_at = 300;
        lib.put_download(&a2).unwrap();
        let got = lib.get_download("aa").unwrap().unwrap();
        assert_eq!(got.created_at, 100);
        assert_eq!(got.status, DownloadStatus::Paused);
        assert!(got.selected_files.is_empty());
        assert_eq!(got.wishlist_id, None);

        lib.update_download_progress("bb", DownloadStatus::Seeding, 7, 1 << 40)
            .unwrap();
        let got = lib.get_download("bb").unwrap().unwrap();
        assert_eq!(got.status, DownloadStatus::Seeding);
        assert_eq!((got.bytes_up, got.bytes_down), (7, 1 << 40));
        assert!(got.updated_at > 200);
        assert!(matches!(
            lib.update_download_progress("zz", DownloadStatus::Done, 0, 0),
            Err(LibraryError::NotFound { .. })
        ));

        assert!(lib.delete_download("aa").unwrap());
        assert!(!lib.delete_download("aa").unwrap());
        assert_eq!(lib.list_downloads().unwrap().len(), 1);
    }

    #[test]
    fn download_defaults_match_schema() {
        let lib = lib();
        lib.write(|tx| {
            tx.execute(
                "INSERT INTO download(info_hash, created_at, updated_at) VALUES ('d', 1, 1)",
                [],
            )?;
            Ok(())
        })
        .unwrap();
        let d = lib.get_download("d").unwrap().unwrap();
        assert_eq!(d.status, DownloadStatus::Queued);
        assert_eq!(d.seed_policy, SeedPolicy::Standard);
        assert!(d.selected_files.is_empty());
    }

    #[test]
    fn wishlist_crud() {
        let lib = lib();
        let mk = |title: &str, status, created| WishlistItem {
            id: WishlistId::new(),
            title: Some(title.to_owned()),
            artist: Some("Artist".into()),
            recording_mbid: None,
            isrc: Some("USRC17607839".into()),
            spotify_id: None,
            youtube_id: Some("yt".into()),
            status,
            candidates_json: Some("[]".into()),
            created_at: created,
            updated_at: created,
            ..WishlistItem::new(WishlistStatus::New, created)
        };
        let a = mk("A", WishlistStatus::New, 1);
        let b = mk("B", WishlistStatus::New, 2);
        let c = mk("C", WishlistStatus::Done, 3);
        for w in [&a, &b, &c] {
            lib.put_wishlist_item(w).unwrap();
        }
        assert_eq!(lib.get_wishlist_item(a.id).unwrap().unwrap(), a);
        assert!(lib.get_wishlist_item(WishlistId::new()).unwrap().is_none());
        assert_eq!(
            lib.list_wishlist_by_status(WishlistStatus::New).unwrap(),
            vec![a.clone(), b.clone()]
        );

        let mut a2 = a.clone();
        a2.status = WishlistStatus::Done;
        a2.created_at = 50;
        a2.updated_at = 60;
        lib.put_wishlist_item(&a2).unwrap();
        let got = lib.get_wishlist_item(a.id).unwrap().unwrap();
        assert_eq!(
            (got.status, got.created_at, got.updated_at),
            (WishlistStatus::Done, 1, 60)
        );
        // A better copy asked for by hand keeps what it must beat.
        assert_eq!(got.better_than, None);
        let mut a3 = got.clone();
        a3.better_than = Some(640);
        lib.put_wishlist_item(&a3).unwrap();
        assert_eq!(lib.get_wishlist_item(a.id).unwrap().unwrap().better_than, Some(640));
        a3.better_than = None;
        lib.put_wishlist_item(&a3).unwrap();
        assert_eq!(lib.get_wishlist_item(a.id).unwrap().unwrap().better_than, None);
        assert_eq!(
            lib.list_wishlist_by_status(WishlistStatus::Done)
                .unwrap()
                .len(),
            2
        );

        assert!(lib.delete_wishlist_item(b.id).unwrap());
        assert!(!lib.delete_wishlist_item(b.id).unwrap());
        assert_eq!(lib.list_wishlist().unwrap().len(), 2);
        assert_eq!(
            lib.list_wishlist_by_status(WishlistStatus::New)
                .unwrap()
                .len(),
            0
        );
    }

    #[test]
    fn wishlist_stage3_fields_and_lookups() {
        let lib = lib();
        let track = TrackId::new();
        let release = ReleaseId::new();
        let mut w = WishlistItem::new(WishlistStatus::Waiting, 10);
        w.track_id = Some(track);
        w.release_id = Some(release);
        w.scope = WishlistScope::Album;
        w.origin = WishlistOrigin::Import;
        w.attempts = 2;
        w.next_try_at = Some(1_000);
        w.note = Some("нет раздачи".into());
        lib.put_wishlist_item(&w).unwrap();
        assert_eq!(lib.get_wishlist_item(w.id).unwrap().unwrap(), w);
        assert_eq!(lib.wishlist_for_track(track).unwrap(), vec![w.clone()]);
        assert_eq!(lib.wishlist_for_release(release).unwrap(), vec![w.clone()]);
        assert!(lib.wishlist_for_track(TrackId::new()).unwrap().is_empty());

        let mut other = WishlistItem::new(WishlistStatus::Waiting, 20);
        other.title = Some("x".into());
        lib.put_wishlist_item(&other).unwrap();
        let due = lib.wishlist_due(WishlistStatus::Waiting, 500, 10).unwrap();
        assert_eq!(due, vec![other.clone()], "the first one waits until 1000");
        assert_eq!(lib.wishlist_due(WishlistStatus::Waiting, 1_000, 1).unwrap(), vec![w.clone()]);

        assert!(lib.set_wishlist_status(w.id, WishlistStatus::Dismissed, None).unwrap());
        let got = lib.get_wishlist_item(w.id).unwrap().unwrap();
        assert_eq!(got.status, WishlistStatus::Dismissed);
        assert_eq!(got.note.as_deref(), Some("нет раздачи"));
        assert!(!lib.set_wishlist_status(WishlistId::new(), WishlistStatus::Done, None).unwrap());
    }

    // ---- «Хочу скачать» and the files

    use nikgob_core::model::{ArtistCredit, Release, Source, SourceKind, Track, score};

    /// An album of `n` tracks without files.
    fn album(lib: &Library, title: &str, n: usize) -> (ReleaseId, Vec<TrackId>) {
        let mut r = Release::new(title, ArtistCredit::single("A", None));
        r.total_tracks = Some(n as u32);
        let r = lib.upsert_release(&r).unwrap();
        let tracks = (0..n)
            .map(|i| {
                let mut t = Track::new(format!("{title} {i}"), ArtistCredit::single("A", None));
                t.release_id = Some(r.id);
                t.track_no = i as u32 + 1;
                lib.upsert_track(&t).unwrap().id
            })
            .collect();
        (r.id, tracks)
    }

    fn file(lib: &Library, track: TrackId, quality: i32) {
        let mut s = Source::new(track, SourceKind::LocalFile, format!("Music/{track}.flac"), Codec::Flac);
        s.quality_score = quality;
        lib.add_source(&s).unwrap();
    }

    fn wish(lib: &Library, track: Option<TrackId>, release: Option<ReleaseId>, scope: WishlistScope, status: WishlistStatus) -> WishlistId {
        let mut w = WishlistItem::new(status, 10);
        w.track_id = track;
        w.release_id = release;
        w.scope = scope;
        w.origin = WishlistOrigin::Import;
        w.attempts = 1;
        lib.put_wishlist_item(&w).unwrap();
        w.id
    }

    fn status(lib: &Library, id: WishlistId) -> WishlistStatus {
        lib.get_wishlist_item(id).unwrap().unwrap().status
    }

    #[test]
    fn a_file_that_lands_settles_the_items_that_wait_for_it() {
        let lib = lib();
        let (release, tracks) = album(&lib, "Ghost Avenue", 2);
        let waiting = wish(&lib, Some(tracks[0]), Some(release), WishlistScope::Track, WishlistStatus::Waiting);
        let searching = wish(&lib, Some(tracks[0]), Some(release), WishlistScope::Track, WishlistStatus::Searching);
        let whole = wish(&lib, None, Some(release), WishlistScope::Album, WishlistStatus::NoTorrent);
        // Audio saved from a stream keeps the item looking for a torrent.
        file(&lib, tracks[0], score::SAVED_STREAM);
        assert_eq!(status(&lib, waiting), WishlistStatus::Waiting);
        file(&lib, tracks[0], 900);
        let item = lib.get_wishlist_item(waiting).unwrap().unwrap();
        assert_eq!((item.status, item.note.as_deref()), (WishlistStatus::Done, Some("Скачано")));
        assert_eq!(status(&lib, searching), WishlistStatus::Searching, "the pipeline settles its own");
        assert_eq!(status(&lib, whole), WishlistStatus::NoTorrent, "half the album has files");
        file(&lib, tracks[1], 900);
        assert_eq!(status(&lib, whole), WishlistStatus::Done);
    }

    /// The files below the bar are the ones to look for again (worst
    /// first), unless an item of theirs is open or was turned down; an item
    /// that looks for a better copy is never «Скачано» for having a file,
    /// nor covered, and goes at its own pace.
    #[test]
    fn files_below_the_bar_are_looked_for_again_at_their_own_pace() {
        let lib = lib();
        let (release, tracks) = album(&lib, "Пыль", 4);
        file(&lib, tracks[0], 500); // MP3 128
        file(&lib, tracks[1], score::MP3_320);
        file(&lib, tracks[2], 900);
        file(&lib, tracks[3], score::SAVED_STREAM);
        let ids = |v: Vec<(TrackId, Option<ReleaseId>, i32)>| v.into_iter().map(|(t, ..)| t).collect::<Vec<_>>();
        assert_eq!(ids(lib.upgrade_candidates(score::CD_LOSSLESS, 10).unwrap()), [tracks[0], tracks[1]]);
        assert_eq!(ids(lib.upgrade_candidates(score::MP3_320, 10).unwrap()), [tracks[0]]);
        assert_eq!(lib.upgrade_candidates(score::CD_LOSSLESS, 1).unwrap(), [(tracks[0], Some(release), 500)]);

        // An upgrade item of the first track: it has its file, and stays.
        let mut w = WishlistItem::new(WishlistStatus::New, 10);
        w.track_id = Some(tracks[0]);
        w.release_id = Some(release);
        w.origin = WishlistOrigin::Upgrade;
        lib.put_wishlist_item(&w).unwrap();
        assert_eq!(lib.settle_downloaded_wishlist().unwrap(), 0);
        assert!(!lib.wishlist_covered().unwrap().contains(&w.id));
        assert!(lib.wishlist_due(WishlistStatus::New, 100, 10).unwrap().is_empty(), "not the wishlist's pace");
        assert_eq!(lib.upgrades_due(100, 10).unwrap(), vec![w.clone()]);
        assert_eq!(ids(lib.upgrade_candidates(score::CD_LOSSLESS, 10).unwrap()), [tracks[1]]);
        // A file landing does not settle it either.
        file(&lib, tracks[0], 600);
        assert_eq!(status(&lib, w.id), WishlistStatus::New);
        // Searched, nothing better: next in a week.
        w.status = WishlistStatus::NoTorrent;
        w.next_try_at = Some(1_000);
        lib.put_wishlist_item(&w).unwrap();
        assert!(lib.upgrades_due(999, 10).unwrap().is_empty());
        assert_eq!(lib.upgrades_due(1_000, 10).unwrap().len(), 1);

        // An album item turned down keeps its tracks out.
        let a = wish(&lib, None, Some(release), WishlistScope::Album, WishlistStatus::Dismissed);
        assert!(lib.upgrade_candidates(score::CD_LOSSLESS, 10).unwrap().is_empty());
        lib.delete_wishlist_item(a).unwrap();
        // A finished one does not.
        wish(&lib, None, Some(release), WishlistScope::Album, WishlistStatus::Done);
        assert_eq!(ids(lib.upgrade_candidates(score::CD_LOSSLESS, 10).unwrap()), [tracks[1]]);
    }

    #[test]
    fn upgrades_due_orders_new_before_retries_and_fewer_attempts_first() {
        let lib = lib();
        let mut stale = WishlistItem::new(WishlistStatus::NoTorrent, 10);
        stale.origin = WishlistOrigin::Upgrade;
        stale.attempts = 8;
        stale.next_try_at = Some(100);
        lib.put_wishlist_item(&stale).unwrap();

        let mut fresher = WishlistItem::new(WishlistStatus::NoTorrent, 20);
        fresher.origin = WishlistOrigin::Upgrade;
        fresher.attempts = 1;
        fresher.next_try_at = Some(200);
        lib.put_wishlist_item(&fresher).unwrap();

        let mut brand_new = WishlistItem::new(WishlistStatus::New, 30);
        brand_new.origin = WishlistOrigin::Upgrade;
        brand_new.attempts = 0;
        lib.put_wishlist_item(&brand_new).unwrap();

        let order: Vec<_> = lib.upgrades_due(500, 10).unwrap().into_iter().map(|i| i.id).collect();
        assert_eq!(order, vec![brand_new.id, fresher.id, stale.id]);
    }

    #[test]
    fn the_item_of_a_stream_twin_is_settled_when_it_merges_into_the_track_with_the_file() {
        let lib = lib();
        let (_, local) = album(&lib, "Old Stories", 1);
        file(&lib, local[0], 900);
        let twin = lib.upsert_track(&Track::new("Old Stories", ArtistCredit::single("A", None))).unwrap().id;
        let item = wish(&lib, Some(twin), None, WishlistScope::Track, WishlistStatus::Waiting);
        assert_eq!(status(&lib, item), WishlistStatus::Waiting);
        assert!(lib.merge_track_into(twin, local[0]).unwrap());
        let got = lib.get_wishlist_item(item).unwrap().unwrap();
        assert_eq!((got.status, got.track_id), (WishlistStatus::Done, Some(local[0])));
    }

    #[test]
    fn downloaded_items_and_the_tracks_of_an_album_item_are_covered() {
        let lib = lib();
        let (release, tracks) = album(&lib, "nyan.pop", 3);
        file(&lib, tracks[0], 900);
        // Made after the file (an import that missed it): covered before
        // anything marks it.
        let downloaded = wish(&lib, Some(tracks[0]), Some(release), WishlistScope::Track, WishlistStatus::NoTorrent);
        let t1 = wish(&lib, Some(tracks[1]), Some(release), WishlistScope::Track, WishlistStatus::NoTorrent);
        let t2 = wish(&lib, Some(tracks[2]), None, WishlistScope::Track, WishlistStatus::Waiting);
        assert_eq!(lib.wishlist_covered().unwrap(), [downloaded].into());
        // An album item folds its tracks' items into it …
        let whole = wish(&lib, None, Some(release), WishlistScope::Album, WishlistStatus::NoTorrent);
        assert_eq!(lib.wishlist_covered().unwrap(), [downloaded, t1, t2].into());
        // … and when it is done (or goes), they are rows of their own again.
        lib.set_wishlist_status(whole, WishlistStatus::Done, Some("Скачано 1 из 3")).unwrap();
        assert_eq!(lib.wishlist_covered().unwrap(), [downloaded].into());
        lib.set_wishlist_status(whole, WishlistStatus::New, None).unwrap();
        assert!(lib.delete_wishlist_item(whole).unwrap());
        assert_eq!(lib.wishlist_covered().unwrap(), [downloaded].into());
    }

    #[test]
    fn the_repair_settles_downloaded_items_and_folds_overlaps_once() {
        let lib = lib();
        let (release, tracks) = album(&lib, "Big Walk Theme (Jumping Voices)", 1);
        let (_, other) = album(&lib, "Gravity", 1);
        file(&lib, other[0], 900);
        // The rows of the copy: an item made after its file, and a one-track
        // album wished twice (its track by an import, the album by hand).
        let downloaded = wish(&lib, Some(other[0]), None, WishlistScope::Track, WishlistStatus::Waiting);
        let by_track = wish(&lib, Some(tracks[0]), Some(release), WishlistScope::Track, WishlistStatus::NoTorrent);
        let by_album = wish(&lib, None, Some(release), WishlistScope::Album, WishlistStatus::NoTorrent);
        lib.write(|tx| {
            tx.execute("UPDATE wishlist SET created_at = 5, attempts = 3 WHERE id = ?1", [by_track.to_string()])?;
            tx.execute("UPDATE wishlist SET created_at = 50 WHERE id = ?1", [by_album.to_string()])?;
            Ok(())
        })
        .unwrap();
        let without = wish(&lib, Some(TrackId::new()), None, WishlistScope::Track, WishlistStatus::Waiting);
        let before = lib.list_wishlist().unwrap().len();

        assert_eq!(lib.settle_downloaded_wishes().unwrap(), 2);
        assert_eq!(status(&lib, downloaded), WishlistStatus::Done);
        assert_eq!(status(&lib, without), WishlistStatus::Waiting, "no file, untouched");
        let folded = lib.get_wishlist_item(by_album).unwrap().unwrap();
        assert_eq!((folded.created_at, folded.attempts), (5, 3), "the album took the track's history");
        assert_eq!(status(&lib, by_track), WishlistStatus::NoTorrent, "kept, covered by the album");
        assert_eq!(lib.list_wishlist().unwrap().len(), before, "nothing goes");
        // Once.
        assert_eq!(lib.settle_downloaded_wishes().unwrap(), 0);
        lib.set_meta_value(crate::repairs::WISHES_KEY, "").unwrap();
        assert_eq!(lib.trial(|tx| Ok(settle_downloaded_in(tx)? + fold_track_items_in(tx)?)).unwrap(), 0, "and idempotent");
    }

    #[test]
    fn old_wishlist_rows_read_with_defaults() {
        let lib = lib();
        lib.write(|tx| {
            tx.execute(
                "INSERT INTO wishlist(id, title, status, created_at, updated_at)
                 VALUES (?1, 'old', 'searching', 1, 1)",
                [WishlistId::new().to_string()],
            )?;
            Ok(())
        })
        .unwrap();
        let all = lib.list_wishlist().unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].status, WishlistStatus::Searching);
        assert_eq!(all[0].scope, WishlistScope::Track);
        assert_eq!(all[0].origin, WishlistOrigin::Manual);
        assert_eq!(all[0].attempts, 0);
    }

    /// «Найти качество лучше» of an album is there while a file of it is
    /// below lossless; a lossless file (or our Opus of one, ranked as it)
    /// and audio saved from a stream are not.
    #[test]
    fn an_album_can_get_better_while_a_file_of_it_is_below_lossless() {
        let lib = lib();
        let (release, tracks) = album(&lib, "Сахарный", 3);
        assert!(!lib.release_can_get_better(release).unwrap(), "no files");
        file(&lib, tracks[0], score::CD_LOSSLESS);
        file(&lib, tracks[1], score::HI_RES_LOSSLESS);
        assert!(!lib.release_can_get_better(release).unwrap());
        file(&lib, tracks[2], score::MP3_320);
        assert!(lib.release_can_get_better(release).unwrap());
        file(&lib, tracks[2], score::SAVED_STREAM);
        assert!(!lib.release_can_get_better(release).unwrap(), "its item looks already");
        file(&lib, tracks[2], score::FAKE_LOSSLESS);
        assert!(lib.release_can_get_better(release).unwrap(), "a fake FLAC");
        file(&lib, tracks[2], score::CD_LOSSLESS);
        assert!(!lib.release_can_get_better(release).unwrap());
    }

    #[test]
    fn wishlist_publish_meta_batches_items_tracks_releases_and_artists() {
        let lib = lib();
        let (release, tracks) = album(&lib, "Batch", 2);
        // Track 0 has a saved stream copy (active_source quality_score == SAVED_STREAM).
        file(&lib, tracks[0], score::SAVED_STREAM);
        // Track 1 has no file.
        let w0 = wish(&lib, Some(tracks[0]), Some(release), WishlistScope::Track, WishlistStatus::NoTorrent);
        let w1 = wish(&lib, Some(tracks[1]), Some(release), WishlistScope::Track, WishlistStatus::New);
        // A covered item (has real file) must be omitted.
        let (done_rel, done_tracks) = album(&lib, "Done", 1);
        file(&lib, done_tracks[0], score::CD_LOSSLESS);
        let covered_id = wish(&lib, Some(done_tracks[0]), Some(done_rel), WishlistScope::Track, WishlistStatus::New);

        let meta = lib.wishlist_publish_meta().unwrap();
        let ids: HashSet<WishlistId> = meta.items.iter().map(|i| i.id).collect();
        assert!(ids.contains(&w0));
        assert!(ids.contains(&w1));
        assert!(!ids.contains(&covered_id), "covered item excluded");
        assert!(meta.tracks.get(&tracks[0]).unwrap().has_saved_copy);
        assert!(!meta.tracks.get(&tracks[1]).unwrap().has_saved_copy);
        assert!(meta.releases.contains_key(&release));
    }
}
