//! Playlists and likes: the CRDT-friendly user data.
//!
//! * Every row carries `updated_at` / `updated_by` / `deleted`; nothing is ever
//!   hard-deleted, removal is a tombstone.
//! * Playlist entries have their own uuid and a fractional-index `position`;
//!   insert and move rewrite only that one entry, remove tombstones it.
//! * Editing entries does not touch the playlist row, so a concurrent rename
//!   on another device is never overwritten by an unrelated entry edit.
//! * Likes are an LWW-element-set keyed by `(kind, id)`.

use std::collections::{HashMap, HashSet};

use nikgob_core::model::{
    DeviceId, EntryId, LikeTarget, Playlist, PlaylistEntry, PlaylistId, ReleaseId, TrackId, UnixMs,
};
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::catalog::{
    ARTIST_ROW_SELECT, RELEASE_ROW_SELECT, artist_row, release_row, track_row_at,
};
use crate::db::Library;
use crate::error::{LibraryError, Result};
use crate::fractional::{key_between, n_keys_between};
use crate::streams::{refresh_in_library, refresh_in_library_of_playlist, refresh_in_library_of_release};
use crate::types::{
    ArtistRow, PlaylistEntryRow, PlaylistKind, PlaylistSummary, ReleaseRow, TrackRow,
};
use crate::util::get_id;

/// Likes (or, `deleted`, unlikes) inside a transaction.
pub(crate) fn set_like_in(
    tx: &Connection,
    target: LikeTarget,
    deleted: bool,
    now: UnixMs,
    device: &DeviceId,
) -> Result<()> {
    tx.execute(
        "INSERT INTO likes(target_kind, target_id, updated_at, updated_by, deleted)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(target_kind, target_id) DO UPDATE SET
            updated_at = excluded.updated_at, updated_by = excluded.updated_by,
            deleted = excluded.deleted",
        params![target.kind_str(), target.id_string(), now, device.as_str(), deleted],
    )?;
    match target {
        LikeTarget::Track(t) => {
            if !deleted {
                crate::streams::drop_remote_gone_group_in(tx, t)?;
            }
            refresh_in_library(tx, &t.to_string())?;
            // One ♡ for a song on two albums.
            crate::recordings::spread_like_in(tx, &t.to_string(), deleted, now, device.as_str())?;
        }
        LikeTarget::Release(r) => refresh_in_library_of_release(tx, &r.to_string())?,
        _ => {}
    }
    Ok(())
}

pub(crate) fn is_liked_in(c: &Connection, target: LikeTarget) -> Result<bool> {
    Ok(c
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM likes
                            WHERE target_kind = ?1 AND target_id = ?2 AND deleted = 0)",
        )?
        .query_row(params![target.kind_str(), target.id_string()], |r| r.get(0))?)
}

/// Name of the pinned virtual playlist of liked tracks.
pub const LIKED_PLAYLIST_NAME: &str = "Любимые";

pub(crate) const PLAYLIST_COLS: &str =
    "id, name, cover, created_at, updated_at, updated_by, deleted";

pub(crate) fn playlist_from_row(row: &Row<'_>) -> rusqlite::Result<Playlist> {
    Ok(Playlist {
        id: get_id(row, 0)?,
        name: row.get(1)?,
        cover: row.get(2)?,
        created_at: row.get(3)?,
        updated_at: row.get(4)?,
        updated_by: DeviceId(row.get(5)?),
        deleted: row.get(6)?,
    })
}

pub(crate) const ENTRY_COLS: &str =
    "id, playlist_id, track_id, position, added_at, updated_at, updated_by, deleted";

pub(crate) fn entry_from_row(row: &Row<'_>) -> rusqlite::Result<PlaylistEntry> {
    Ok(PlaylistEntry {
        id: get_id(row, 0)?,
        playlist_id: get_id(row, 1)?,
        track_id: get_id(row, 2)?,
        position: row.get(3)?,
        added_at: row.get(4)?,
        updated_at: row.get(5)?,
        updated_by: DeviceId(row.get(6)?),
        deleted: row.get(7)?,
    })
}

/// Live playlists with track counts; add a `WHERE`/`ORDER BY` as needed.
pub(crate) const PLAYLIST_SUMMARY_SELECT: &str = "\
SELECT p.id, p.name, p.cover,
       max(p.updated_at, coalesce((SELECT MAX(e.updated_at) FROM playlist_entry e
                                    WHERE e.playlist_id = p.id), 0)),
       (SELECT COUNT(*) FROM playlist_entry e JOIN track t ON t.id = e.track_id
         WHERE e.playlist_id = p.id AND e.deleted = 0 AND t.deleted_at IS NULL)
  FROM playlist p";

pub(crate) fn playlist_summary(row: &Row<'_>) -> rusqlite::Result<PlaylistSummary> {
    Ok(PlaylistSummary {
        id: Some(get_id(row, 0)?),
        kind: PlaylistKind::User,
        name: row.get(1)?,
        cover: row.get(2)?,
        updated_at: row.get(3)?,
        track_count: row.get::<_, i64>(4)? as u32,
    })
}

fn live_playlist(conn: &Connection, id: PlaylistId) -> Result<Playlist> {
    conn.query_row(
        &format!("SELECT {PLAYLIST_COLS} FROM playlist WHERE id = ?1 AND deleted = 0"),
        [id.to_string()],
        playlist_from_row,
    )
    .optional()?
    .ok_or_else(|| LibraryError::not_found("playlist", id))
}

fn live_entry(conn: &Connection, id: EntryId) -> Result<PlaylistEntry> {
    conn.query_row(
        &format!("SELECT {ENTRY_COLS} FROM playlist_entry WHERE id = ?1 AND deleted = 0"),
        [id.to_string()],
        entry_from_row,
    )
    .optional()?
    .ok_or_else(|| LibraryError::not_found("playlist entry", id))
}

/// `(id, position)` of live entries in playlist order.
fn ordered_entries(conn: &Connection, playlist: &str) -> Result<Vec<(String, String)>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, position FROM playlist_entry
          WHERE playlist_id = ?1 AND deleted = 0 ORDER BY position, id",
    )?;
    let rows = stmt.query_map([playlist], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Rewrites every live entry's position with evenly spread fresh keys, keeping
/// the order. Used when neighbouring keys have become equal (concurrent
/// inserts into the same gap on two devices) or malformed.
fn rebalance(conn: &Connection, playlist: &str, now: UnixMs, device: &DeviceId) -> Result<()> {
    let entries = ordered_entries(conn, playlist)?;
    let keys = n_keys_between(None, None, entries.len())?;
    let mut upd = conn.prepare_cached(
        "UPDATE playlist_entry SET position = ?2, updated_at = ?3, updated_by = ?4 WHERE id = ?1",
    )?;
    for ((id, _), key) in entries.iter().zip(&keys) {
        upd.execute(params![id, key, now, device.as_str()])?;
    }
    Ok(())
}

/// A position key for slot `index` among the live entries, ignoring `exclude`
/// (the entry being moved). Rebalances once if the neighbours are unusable.
fn position_for(
    conn: &Connection,
    playlist: &str,
    exclude: Option<&str>,
    index: usize,
    now: UnixMs,
    device: &DeviceId,
) -> Result<String> {
    for attempt in 0..2 {
        let entries: Vec<_> = ordered_entries(conn, playlist)?
            .into_iter()
            .filter(|(id, _)| Some(id.as_str()) != exclude)
            .collect();
        let idx = index.min(entries.len());
        let prev = idx.checked_sub(1).map(|i| entries[i].1.as_str());
        let next = entries.get(idx).map(|e| e.1.as_str());
        match key_between(prev, next) {
            Ok(key) => return Ok(key),
            Err(e) if attempt == 1 => return Err(e.into()),
            Err(e) => {
                log::warn!("rebalancing playlist {playlist}: {e}");
                rebalance(conn, playlist, now, device)?;
            }
        }
    }
    unreachable!("loop returns on both attempts")
}

fn insert_entry(
    conn: &Connection,
    playlist: PlaylistId,
    track: TrackId,
    index: usize,
    now: UnixMs,
    device: &DeviceId,
) -> Result<PlaylistEntry> {
    live_playlist(conn, playlist)?;
    let pid = playlist.to_string();
    // A track lives in a playlist at most once: re-adding returns the existing entry.
    let existing = conn
        .query_row(
            &format!(
                "SELECT {ENTRY_COLS} FROM playlist_entry
                  WHERE playlist_id = ?1 AND track_id = ?2 AND deleted = 0 LIMIT 1"
            ),
            params![pid, track.to_string()],
            entry_from_row,
        )
        .optional()?;
    if let Some(entry) = existing {
        return Ok(entry);
    }
    let position = position_for(conn, &pid, None, index, now, device)?;
    let entry = store_entry(conn, playlist, track, position, now, device)?;
    refresh_in_library(conn, &track.to_string())?;
    Ok(entry)
}

fn store_entry(
    conn: &Connection,
    playlist: PlaylistId,
    track: TrackId,
    position: String,
    now: UnixMs,
    device: &DeviceId,
) -> Result<PlaylistEntry> {
    let entry = PlaylistEntry {
        id: EntryId::new(),
        playlist_id: playlist,
        track_id: track,
        position,
        added_at: now,
        updated_at: now,
        updated_by: device.clone(),
        deleted: false,
    };
    conn.prepare_cached(
        "INSERT INTO playlist_entry(id, playlist_id, track_id, position, added_at, updated_at,
                                    updated_by, deleted)
         VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?6, 0)",
    )?.execute(
        params![
            entry.id.to_string(),
            playlist.to_string(),
            track.to_string(),
            entry.position,
            now,
            device.as_str()
        ],
    )?;
    Ok(entry)
}

/// One entry per distinct input track, plus the number newly appended.
fn append_batch(
    conn: &Connection,
    playlist: PlaylistId,
    tracks: &[TrackId],
    now: UnixMs,
    device: &DeviceId,
) -> Result<(HashMap<TrackId, PlaylistEntry>, usize)> {
    let mut entries = HashMap::new();
    if tracks.is_empty() {
        return Ok((entries, 0));
    }
    live_playlist(conn, playlist)?;
    let pid = playlist.to_string();
    let mut seen = HashSet::new();
    let distinct: Vec<_> = tracks.iter().copied().filter(|&t| seen.insert(t)).collect();
    let list = serde_json::to_string(&distinct.iter().map(ToString::to_string).collect::<Vec<_>>())?;
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {ENTRY_COLS} FROM playlist_entry
          WHERE playlist_id = ?1 AND deleted = 0 AND track_id IN (SELECT value FROM json_each(?2))"
    ))?;
    for entry in stmt.query_map(params![pid, list], entry_from_row)? {
        let entry = entry?;
        entries.entry(entry.track_id).or_insert(entry);
    }
    let missing: Vec<_> = distinct.into_iter().filter(|t| !entries.contains_key(t)).collect();
    let added = missing.len();
    if added > 0 {
        let tail = || conn.query_row(
            "SELECT position FROM playlist_entry WHERE playlist_id = ?1 AND deleted = 0
              ORDER BY position DESC, id DESC LIMIT 1",
            [&pid], |r| r.get::<_, String>(0),
        ).optional();
        let keys = match n_keys_between(tail()?.as_deref(), None, added) {
            Ok(keys) => keys,
            Err(_) => {
                rebalance(conn, &pid, now, device)?;
                n_keys_between(tail()?.as_deref(), None, added)?
            }
        };
        for (&track, key) in missing.iter().zip(keys) {
            entries.insert(track, store_entry(conn, playlist, track, key, now, device)?);
        }
        // A live playlist entry alone makes its track a library track.
        // Refresh only the new entries, regardless of the playlist's size.
        let ids = serde_json::to_string(&missing.iter().map(ToString::to_string).collect::<Vec<_>>())?;
        conn.prepare_cached(
            "UPDATE track SET in_library = 1 WHERE in_library = 0 AND id IN (SELECT value FROM json_each(?1))"
        )?.execute([ids])?;
    }
    Ok((entries, added))
}

impl Library {
    // ---- playlists

    pub fn create_playlist(&self, name: &str) -> Result<Playlist> {
        self.create_playlist_with_id(PlaylistId::new(), name)
    }

    /// [`Self::create_playlist`] under an id the caller chose (the local
    /// API answers it without looking the new playlist up).
    pub fn create_playlist_with_id(&self, id: PlaylistId, name: &str) -> Result<Playlist> {
        let device = self.device_id();
        let now = self.tick();
        self.write(|tx| {
            let playlist = Playlist {
                id,
                name: name.to_owned(),
                cover: None,
                created_at: now,
                updated_at: now,
                updated_by: device,
                deleted: false,
            };
            tx.execute(
                "INSERT INTO playlist(id, name, cover, created_at, updated_at, updated_by, deleted)
                 VALUES (?1, ?2, NULL, ?3, ?3, ?4, 0)",
                params![
                    playlist.id.to_string(),
                    playlist.name,
                    now,
                    playlist.updated_by.as_str()
                ],
            )?;
            Ok(playlist)
        })
    }

    pub fn rename_playlist(&self, id: PlaylistId, name: &str) -> Result<()> {
        self.update_playlist_row(id, "name = ?4", Some(name.to_owned()))
    }

    pub fn set_playlist_cover(&self, id: PlaylistId, cover: Option<&str>) -> Result<()> {
        self.update_playlist_row(id, "cover = ?4", cover.map(str::to_owned))
    }

    fn update_playlist_row(
        &self,
        id: PlaylistId,
        assignment: &str,
        value: Option<String>,
    ) -> Result<()> {
        let device = self.device_id();
        let now = self.tick();
        self.write(|tx| {
            live_playlist(tx, id)?;
            tx.execute(
                &format!(
                    "UPDATE playlist SET updated_at = ?2, updated_by = ?3, {assignment}
                      WHERE id = ?1 AND deleted = 0"
                ),
                params![id.to_string(), now, device.as_str(), value],
            )?;
            Ok(())
        })
    }

    /// Tombstones the playlist (its entries stay, hidden).
    pub fn delete_playlist(&self, id: PlaylistId) -> Result<()> {
        let device = self.device_id();
        let now = self.tick();
        self.write(|tx| {
            live_playlist(tx, id)?;
            tx.execute(
                "UPDATE playlist SET deleted = 1, updated_at = ?2, updated_by = ?3 WHERE id = ?1",
                params![id.to_string(), now, device.as_str()],
            )?;
            refresh_in_library_of_playlist(tx, &id.to_string())?;
            Ok(())
        })
    }

    /// A live playlist; `None` when unknown or deleted.
    pub fn get_playlist(&self, id: PlaylistId) -> Result<Option<Playlist>> {
        self.read(|c| match live_playlist(c, id) {
            Ok(p) => Ok(Some(p)),
            Err(LibraryError::NotFound { .. }) => Ok(None),
            Err(e) => Err(e),
        })
    }

    /// The virtual "Любимые" playlist first (pinned), then user playlists by
    /// most recent change.
    pub fn list_playlists(&self) -> Result<Vec<PlaylistSummary>> {
        let liked = self.liked_count()?;
        let mut out = vec![PlaylistSummary {
            id: None,
            kind: PlaylistKind::Liked,
            name: LIKED_PLAYLIST_NAME.to_owned(),
            cover: None,
            track_count: liked,
            updated_at: self.read(|c| {
                Ok(c.query_row(
                    "SELECT coalesce(MAX(updated_at), 0) FROM likes WHERE target_kind = 'track'",
                    [],
                    |r| r.get(0),
                )?)
            })?,
        }];
        out.extend(self.read(|c| {
            let mut stmt = c.prepare_cached(&format!(
                "{PLAYLIST_SUMMARY_SELECT} WHERE p.deleted = 0 ORDER BY 4 DESC, p.seq DESC"
            ))?;
            let rows = stmt.query_map([], playlist_summary)?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })?);
        Ok(out)
    }

    // ---- entries

    /// One page of a playlist, in order. Entries whose track is not in the
    /// catalog (yet) are skipped.
    pub fn playlist_entries(
        &self,
        playlist: PlaylistId,
        offset: u32,
        limit: u32,
    ) -> Result<Vec<PlaylistEntryRow>> {
        self.read(|c| {
            let mut stmt = c.prepare_cached(concat!(
                "SELECT e.id, e.playlist_id, e.track_id, e.position, e.added_at, e.updated_at, \
                        e.updated_by, e.deleted, ",
                track_row_cols!(),
                " FROM playlist_entry e JOIN track t ON t.id = e.track_id \
                  LEFT JOIN release r ON r.id = t.release_id \
                  WHERE e.playlist_id = ?1 AND e.deleted = 0 AND t.deleted_at IS NULL \
                  ORDER BY e.position, e.id LIMIT ?2 OFFSET ?3"
            ))?;
            let rows = stmt.query_map(params![playlist.to_string(), limit, offset], |r| {
                Ok(PlaylistEntryRow {
                    entry: entry_from_row(r)?,
                    track: track_row_at(r, 8)?,
                })
            })?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    /// Number of visible entries.
    pub fn playlist_len(&self, playlist: PlaylistId) -> Result<u32> {
        self.read(|c| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM playlist_entry e JOIN track t ON t.id = e.track_id
                  WHERE e.playlist_id = ?1 AND e.deleted = 0 AND t.deleted_at IS NULL",
                [playlist.to_string()],
                |r| r.get(0),
            )?)
        })
    }

    /// Appends a track.
    pub fn playlist_add(&self, playlist: PlaylistId, track: TrackId) -> Result<PlaylistEntry> {
        self.playlist_insert(playlist, track, usize::MAX)
    }

    /// Inserts a track so it ends up at `index` (clamped to the end).
    pub fn playlist_insert(
        &self,
        playlist: PlaylistId,
        track: TrackId,
        index: usize,
    ) -> Result<PlaylistEntry> {
        let device = self.device_id();
        let now = self.tick();
        self.write(|tx| insert_entry(tx, playlist, track, index, now, &device))
    }

    /// Appends several tracks in one transaction.
    pub fn playlist_add_many(
        &self,
        playlist: PlaylistId,
        tracks: &[TrackId],
    ) -> Result<Vec<PlaylistEntry>> {
        let device = self.device_id();
        let now = self.tick();
        self.write(|tx| {
            let (entries, _) = append_batch(tx, playlist, tracks, now, &device)?;
            Ok(tracks.iter().map(|t| entries[t].clone()).collect())
        })
    }

    /// Appends the tracks the playlist does not have yet, each once, in one
    /// transaction: how many were added and how many it had already.
    pub fn playlist_add_missing(&self, playlist: PlaylistId, tracks: &[TrackId]) -> Result<(usize, usize)> {
        let device = self.device_id();
        let now = self.tick();
        self.write(|tx| {
            let (entries, added) = append_batch(tx, playlist, tracks, now, &device)?;
            Ok((added, entries.len() - added))
        })
    }

    /// Live user playlists containing at least one available local file.
    pub fn playlist_ids_with_local(&self) -> Result<HashSet<PlaylistId>> {
        self.read_one(|c| {
            let mut stmt = c.prepare_cached(
                "SELECT DISTINCT p.id FROM playlist p
                   JOIN playlist_entry e ON e.playlist_id = p.id AND e.deleted = 0
                   JOIN track t ON t.id = e.track_id AND t.deleted_at IS NULL
                   JOIN source s ON s.track_id = t.id
                  WHERE p.deleted = 0 AND s.kind = 'local_file' AND s.trashed_at IS NULL AND s.available = 1"
            )?;
            let rows = stmt.query_map([], |r| get_id(r, 0))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// Moves an entry so it ends up at `new_index` in the list (clamped to the
    /// end). Only that entry's `position` changes.
    pub fn playlist_move(&self, entry: EntryId, new_index: usize) -> Result<PlaylistEntry> {
        let device = self.device_id();
        let now = self.tick();
        self.write(|tx| {
            let current = live_entry(tx, entry)?;
            let pid = current.playlist_id.to_string();
            let eid = entry.to_string();
            let position = position_for(tx, &pid, Some(&eid), new_index, now, &device)?;
            tx.execute(
                "UPDATE playlist_entry SET position = ?2, updated_at = ?3, updated_by = ?4
                  WHERE id = ?1",
                params![eid, position, now, device.as_str()],
            )?;
            live_entry(tx, entry)
        })
    }

    /// Tombstones an entry.
    pub fn playlist_remove(&self, entry: EntryId) -> Result<()> {
        let device = self.device_id();
        let now = self.tick();
        self.write(|tx| {
            let removed = live_entry(tx, entry)?;
            tx.execute(
                "UPDATE playlist_entry SET deleted = 1, updated_at = ?2, updated_by = ?3
                  WHERE id = ?1",
                params![entry.to_string(), now, device.as_str()],
            )?;
            refresh_in_library(tx, &removed.track_id.to_string())?;
            Ok(())
        })
    }

    // ---- likes

    pub fn like(&self, target: impl Into<LikeTarget>) -> Result<()> {
        self.set_like(target.into(), false)
    }

    /// A like set at `at` rather than now (the demo's history of likes).
    pub fn like_at(&self, target: impl Into<LikeTarget>, at: UnixMs) -> Result<()> {
        let device = self.device_id();
        self.write(|tx| set_like_in(tx, target.into(), false, at, &device))
    }

    pub fn unlike(&self, target: impl Into<LikeTarget>) -> Result<()> {
        self.set_like(target.into(), true)
    }

    fn set_like(&self, target: LikeTarget, deleted: bool) -> Result<()> {
        let device = self.device_id();
        let now = self.tick();
        self.write(|tx| {
            let existing: Option<i64> = tx
                .query_row(
                    "SELECT updated_at FROM likes WHERE target_kind = ?1 AND target_id = ?2",
                    params![target.kind_str(), target.id_string()],
                    |r| r.get(0),
                )
                .optional()?;
            let at = existing.map_or(now, |prev| now.max(prev.saturating_add(1)));
            set_like_in(tx, target, deleted, at, &device)
        })
    }

    pub fn is_liked(&self, target: impl Into<LikeTarget>) -> Result<bool> {
        let target = target.into();
        self.read(|c| is_liked_in(c, target))
    }

    /// Liked tracks, most recently liked first (the content of "Любимые").
    pub fn liked_tracks(&self, offset: u32, limit: u32) -> Result<Vec<TrackRow>> {
        self.read(|c| {
            let mut stmt = c.prepare_cached(concat!(
                "SELECT ",
                track_row_cols!(),
                " FROM likes l JOIN track t ON t.id = l.target_id \
                  LEFT JOIN release r ON r.id = t.release_id \
                  WHERE l.target_kind = 'track' AND l.deleted = 0 AND t.deleted_at IS NULL \
                    AND t.id NOT IN (SELECT track_id FROM recording_spare) \
                  ORDER BY l.updated_at DESC, t.seq DESC LIMIT ?1 OFFSET ?2"
            ))?;
            let rows = stmt.query_map(params![limit, offset], |r| track_row_at(r, 0))?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    pub fn liked_count(&self) -> Result<u32> {
        self.read(|c| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM likes l JOIN track t ON t.id = l.target_id
                  WHERE l.target_kind = 'track' AND l.deleted = 0 AND t.deleted_at IS NULL
                    AND t.id NOT IN (SELECT track_id FROM recording_spare)",
                [],
                |r| r.get(0),
            )?)
        })
    }

    /// Visible albums that count as liked (matching [`Self::release_liked`]),
    /// each with when it was liked, newest first.
    pub fn liked_releases(&self, offset: u32, limit: u32) -> Result<Vec<(ReleaseRow, UnixMs)>> {
        let by_tracks = self.album_likes_tracks();
        self.read(|c| {
            // The like's time after the row's own columns.
            let mut stmt = if !by_tracks {
                let select = RELEASE_ROW_SELECT.replacen(
                    " FROM (SELECT * FROM release rv",
                    ", l.updated_at FROM (SELECT * FROM release rv",
                    1,
                );
                c.prepare_cached(&format!(
                    "{select}
                      JOIN likes l ON l.target_kind = 'release' AND l.target_id = r.id
                     WHERE l.deleted = 0 ORDER BY l.updated_at DESC, r.seq DESC LIMIT ?1 OFFSET ?2"
                ))?
            } else {
                const LIKED_AT: &str = "COALESCE(l.updated_at, \
                    (SELECT MAX(tl.updated_at) FROM track t \
                       JOIN likes tl ON tl.target_kind = 'track' AND tl.target_id = t.id AND tl.deleted = 0 \
                      WHERE t.release_id = r.id AND t.deleted_at IS NULL AND t.in_library = 1), \
                    r.added_at)";
                let select = RELEASE_ROW_SELECT.replacen(
                    " FROM (SELECT * FROM release rv",
                    &format!(", {LIKED_AT} AS liked_at FROM (SELECT * FROM release rv"),
                    1,
                );
                c.prepare_cached(&format!(
                    "{select}
                      LEFT JOIN likes l ON l.target_kind = 'release' AND l.target_id = r.id AND l.deleted = 0
                     WHERE {liked}
                     ORDER BY liked_at DESC, r.seq DESC LIMIT ?1 OFFSET ?2",
                    liked = release_liked_expr!(),
                ))?
            };
            let rows = stmt.query_map(params![limit, offset], |r| Ok((release_row(r)?, r.get(crate::catalog::RELEASE_ROW_COLS)?)))?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    pub fn liked_artists(&self, offset: u32, limit: u32) -> Result<Vec<ArtistRow>> {
        self.read(|c| {
            let mut stmt = c.prepare_cached(&format!(
                "{ARTIST_ROW_SELECT}
                  JOIN likes l ON l.target_kind = 'artist' AND l.target_id = a.id
                 WHERE l.deleted = 0 ORDER BY l.updated_at DESC, a.seq DESC LIMIT ?1 OFFSET ?2"
            ))?;
            let rows = stmt.query_map(params![limit, offset], artist_row)?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    /// Likes (or unlikes) an album. By default it is saved (or unsaved)
    /// alone: its tracks stay as they are, and none is returned. When album
    /// likes like the tracks too ([`Self::set_album_likes_tracks`]), every
    /// live track of it goes into (or out of) "Любимые" — the local ones when
    /// it has any, all of them otherwise — and the release's own like row
    /// follows, so the album reads as liked exactly when
    /// [`crate::ReleaseRow::liked`] says so. Returns the tracks it liked or
    /// unliked.
    pub fn like_release(&self, release: ReleaseId, on: bool) -> Result<Vec<TrackId>> {
        let device = self.device_id();
        let now = self.tick();
        if !self.album_likes_tracks() {
            self.write(|tx| {
                // Saved by hand: the like stands for the whole album.
                let rid = release.to_string();
                crate::selection::liked_by_hand_in(tx, &rid, now, device.as_str())?;
                set_like_in(tx, LikeTarget::Release(release), !on, now, &device)?;
                if on {
                    crate::recordings::link_recordings_for_release_in(tx, &rid)?;
                }
                Ok(())
            })?;
            return Ok(Vec::new());
        }
        self.write(|tx| {
            let rid = release.to_string();
            crate::selection::liked_by_hand_in(tx, &rid, now, device.as_str())?;
            let ids: Vec<String> = {
                let mut stmt = tx.prepare_cached(
                    "SELECT t.id FROM track t
                      WHERE t.release_id = ?1 AND t.deleted_at IS NULL
                        AND (t.has_local = 1 OR NOT EXISTS (
                              SELECT 1 FROM track t2 WHERE t2.release_id = ?1
                                 AND t2.deleted_at IS NULL AND t2.has_local = 1))
                      ORDER BY max(t.disc_no, 1), t.track_no = 0, t.track_no, t.seq",
                )?;
                let rows = stmt.query_map([&rid], |r| r.get(0))?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            let mut upsert = tx.prepare_cached(
                "INSERT INTO likes(target_kind, target_id, updated_at, updated_by, deleted)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(target_kind, target_id) DO UPDATE SET
                    updated_at = max(excluded.updated_at, likes.updated_at + 1), updated_by = excluded.updated_by,
                    deleted = excluded.deleted
                  WHERE likes.deleted != excluded.deleted",
            )?;
            // Album order in "Любимые" (most recent first): the first track
            // gets the newest stamp.
            for (i, id) in ids.iter().enumerate() {
                let at = now - i as i64;
                upsert.execute(params!["track", id, at, device.as_str(), !on])?;
                // The same song on another album follows.
                crate::recordings::spread_like_in(tx, id, !on, at, device.as_str())?;
            }
            upsert.execute(params!["release", rid, now, device.as_str(), !on])?;
            for id in &ids {
                refresh_in_library(tx, id)?;
            }
            refresh_in_library_of_release(tx, &rid)?;
            if on {
                crate::recordings::link_recordings_for_release_in(tx, &rid)?;
            }
            ids.iter().map(|s| s.parse().map_err(|_| LibraryError::Invalid(s.clone()))).collect()
        })
    }

    /// Whether the album counts as liked (see [`Self::like_release`]).
    pub fn release_liked(&self, release: ReleaseId) -> Result<bool> {
        self.read(|c| {
            Ok(c.query_row(
                concat!("SELECT ", release_liked_expr!(), " FROM release r WHERE r.id = ?1"),
                [release.to_string()],
                |r| r.get::<_, Option<bool>>(0),
            )
            .optional()?
            .flatten()
            .unwrap_or(false))
        })
    }

    /// `(release, cover_ref)` of every live track of a playlist that has an
    /// album cover, in playlist order (one item per track, for counting).
    pub fn playlist_cover_refs(&self, playlist: PlaylistId) -> Result<Vec<(ReleaseId, String)>> {
        self.read(|c| {
            let mut stmt = c.prepare_cached(
                "SELECT r.id, r.cover_ref FROM playlist_entry e
                   JOIN track t ON t.id = e.track_id
                   JOIN release r ON r.id = t.release_id
                  WHERE e.playlist_id = ?1 AND e.deleted = 0 AND t.deleted_at IS NULL
                    AND r.cover_ref IS NOT NULL
                  ORDER BY e.position, e.id",
            )?;
            let rows = stmt.query_map([playlist.to_string()], |r| Ok((get_id(r, 0)?, r.get(1)?)))?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    /// Ids of all liked tracks, whether or not the catalog knows them yet.
    pub fn liked_track_ids(&self) -> Result<Vec<TrackId>> {
        self.read(|c| {
            let mut stmt = c.prepare_cached(
                "SELECT target_id FROM likes WHERE target_kind = 'track' AND deleted = 0
                  ORDER BY updated_at DESC",
            )?;
            let ids = stmt.query_map([], |r| get_id(r, 0))?;
            Ok(ids.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }
}

#[cfg(test)]
mod tests {
    use nikgob_core::model::{
        Artist, ArtistCredit, Codec, LikeTarget, Release, Source, SourceKind, Track,
    };

    use crate::db::Library;

    fn add_local(lib: &Library, track_id: nikgob_core::model::TrackId, path: &str) {
        lib.add_source(
            &Source::new(track_id, SourceKind::LocalFile, path, Codec::Opus).with_quality(false),
        )
        .unwrap();
    }

    fn pull_table(to: &Library, from: &Library, table: &str) -> u32 {
        let to_id = to.device_id().as_str().to_owned();
        let from_id = from.device_id().as_str().to_owned();
        let mut since = to
            .sync_cursors(&from_id)
            .unwrap()
            .tables
            .get(table)
            .copied()
            .unwrap_or(0);
        let mut taken = 0;
        let mut more = true;
        for _ in 0..100 {
            let page = from.sync_changes(table, since, 50, Some(&to_id)).unwrap();
            taken += to.sync_apply(&page, &from_id, true).unwrap().taken;
            since = page.next;
            more = page.more;
            if !more {
                break;
            }
        }
        assert!(!more, "sync pull for {table} did not finish within 100 pages");
        taken
    }

    #[test]
    fn liked_releases_includes_all_tracks_liked_without_release_like() {
        let lib = Library::open_in_memory().unwrap();
        let artist = lib.upsert_artist(&Artist::new("Artist")).unwrap();
        let credit = ArtistCredit::single(artist.name.clone(), Some(artist.id));

        let r1 = lib.upsert_release(&Release::new("First", credit.clone())).unwrap();
        let r2 = lib.upsert_release(&Release::new("Second", credit.clone())).unwrap();

        let make_track = |release_id, title, no, path| {
            let mut t = Track::new(title, credit.clone());
            t.release_id = Some(release_id);
            t.track_no = no;
            let saved = lib.upsert_track(&t).unwrap();
            add_local(&lib, saved.id, path);
            saved
        };
        let t1 = make_track(r1.id, "A1", 1, "a1.opus");
        let t2 = make_track(r1.id, "A2", 2, "a2.opus");
        let s1 = make_track(r2.id, "B1", 1, "b1.opus");
        let s2 = make_track(r2.id, "B2", 2, "b2.opus");

        lib.set_album_likes_tracks(true);
        lib.like(t1.id).unwrap();
        assert!(lib.liked_releases(0, 10).unwrap().is_empty());

        // All tracks of r1 liked without any target_kind = 'release' row.
        lib.like(t2.id).unwrap();
        assert!(lib.release_liked(r1.id).unwrap());
        let albums = lib.liked_releases(0, 10).unwrap();
        assert_eq!(albums.len(), 1);
        assert_eq!(albums[0].0.release.id, r1.id);
        assert!(albums[0].0.liked);
        let r1_at = albums[0].1;
        assert!(r1_at > 0);

        // Liking all tracks of r2 later puts r2 ahead of r1.
        lib.like(s1.id).unwrap();
        assert_eq!(lib.liked_releases(0, 10).unwrap().len(), 1);
        lib.like(s2.id).unwrap();
        let albums = lib.liked_releases(0, 10).unwrap();
        assert_eq!(
            albums.iter().map(|(r, _)| r.release.id).collect::<Vec<_>>(),
            vec![r2.id, r1.id]
        );
        assert!(albums[0].1 > r1_at);

        // Unliking one track drops r1 from liked_releases even if a release like exists.
        lib.like(LikeTarget::Release(r1.id)).unwrap();
        lib.unlike(t1.id).unwrap();
        assert!(!lib.release_liked(r1.id).unwrap());
        assert_eq!(
            lib.liked_releases(0, 10)
                .unwrap()
                .iter()
                .map(|(r, _)| r.release.id)
                .collect::<Vec<_>>(),
            vec![r2.id]
        );

        // With album_likes_tracks = false, only explicit release likes are returned.
        lib.set_album_likes_tracks(false);
        assert_eq!(
            lib.liked_releases(0, 10)
                .unwrap()
                .iter()
                .map(|(r, _)| r.release.id)
                .collect::<Vec<_>>(),
            vec![r1.id]
        );
    }

    #[test]
    fn mesh_sync_like_updates_in_library_for_stream_release() {
        let pc = Library::open_in_memory().unwrap();
        let pi = Library::open_in_memory().unwrap();

        let artist = pc.upsert_artist(&Artist::new("Band")).unwrap();
        let credit = ArtistCredit::single(artist.name.clone(), Some(artist.id));
        let release = pc.upsert_release(&Release::new("Stream LP", credit.clone())).unwrap();

        let mut t1 = Track::new("S1", credit.clone());
        t1.release_id = Some(release.id);
        t1.track_no = 1;
        let t1 = pc.upsert_track(&t1).unwrap();
        pc.add_source(&Source::new(t1.id, SourceKind::Youtube, "yt-s1", Codec::Opus).with_quality(false))
            .unwrap();

        let mut t2 = Track::new("S2", credit);
        t2.release_id = Some(release.id);
        t2.track_no = 2;
        let t2 = pc.upsert_track(&t2).unwrap();
        pc.add_source(&Source::new(t2.id, SourceKind::Youtube, "yt-s2", Codec::Opus).with_quality(false))
            .unwrap();

        for tbl in ["artist", "release", "track", "source"] {
            pull_table(&pi, &pc, tbl);
        }
        assert_eq!(pi.track_in_library(t1.id).unwrap(), Some(false));
        assert_eq!(pi.track_in_library(t2.id).unwrap(), Some(false));
        assert!(pi.liked_releases(0, 10).unwrap().is_empty());

        // Like the release on PC, then sync ONLY the `likes` table to Pi.
        pc.like_release(release.id, true).unwrap();
        assert!(pull_table(&pi, &pc, "likes") >= 1);

        assert_eq!(pi.track_in_library(t1.id).unwrap(), Some(true));
        assert_eq!(pi.track_in_library(t2.id).unwrap(), Some(true));
        let albums = pi.liked_releases(0, 10).unwrap();
        assert_eq!(albums.len(), 1);
        assert_eq!(albums[0].0.release.id, release.id);
        assert!(albums[0].0.liked);

        // Recomputing in_library during sync_apply must stay quiet (no echo back to PC).
        let pc_id = pc.device_id().as_str().to_owned();
        assert!(pi.sync_changes("track", 0, 100, Some(&pc_id)).unwrap().rows.is_empty());

        // Unliking on PC and pulling ONLY `likes` clears in_library and liked_releases.
        pc.like_release(release.id, false).unwrap();
        assert!(pull_table(&pi, &pc, "likes") >= 1);
        assert_eq!(pi.track_in_library(t1.id).unwrap(), Some(false));
        assert_eq!(pi.track_in_library(t2.id).unwrap(), Some(false));
        assert!(pi.liked_releases(0, 10).unwrap().is_empty());
    }

    #[test]
    fn merging_liked_release_over_tombstoned_target_preserves_like() {
        let lib = Library::open_in_memory().unwrap();
        let artist = lib.upsert_artist(&Artist::new("Composer")).unwrap();
        let credit = ArtistCredit::single(artist.name.clone(), Some(artist.id));

        // 1. merge_releases: liked `from` merged onto tombstoned `to`.
        let from = lib.upsert_release(&Release::new("Suite", credit.clone())).unwrap();
        let to = lib.upsert_release(&Release::new("Suite", credit.clone())).unwrap();
        let mut tf = Track::new("Part 1", credit.clone());
        tf.release_id = Some(from.id);
        tf.track_no = 1;
        let tf = lib.upsert_track(&tf).unwrap();
        add_local(&lib, tf.id, "p1.opus");
        let mut tt = Track::new("Part 2", credit.clone());
        tt.release_id = Some(to.id);
        tt.track_no = 2;
        let tt = lib.upsert_track(&tt).unwrap();
        add_local(&lib, tt.id, "p2.opus");

        lib.like(LikeTarget::Release(to.id)).unwrap();
        lib.unlike(LikeTarget::Release(to.id)).unwrap();
        lib.like(LikeTarget::Release(from.id)).unwrap();
        assert!(!lib.is_liked(LikeTarget::Release(to.id)).unwrap());

        lib.merge_releases(from.id, to.id).unwrap();
        assert!(lib.is_liked(LikeTarget::Release(to.id)).unwrap());
        assert!(lib.release_liked(to.id).unwrap());
        assert!(!lib.is_liked(LikeTarget::Release(from.id)).unwrap());
        assert_eq!(
            lib.liked_releases(0, 10)
                .unwrap()
                .iter()
                .map(|(r, _)| r.release.id)
                .collect::<Vec<_>>(),
            vec![to.id]
        );

        // 2. absorb_edition: liked `from2` absorbed into tombstoned `to2`.
        let mut from2 = Release::new("Edition A", credit.clone());
        from2.mbid = Some("mbid-a".into());
        let from2 = lib.upsert_release(&from2).unwrap();
        let mut to2 = Release::new("Edition B", credit.clone());
        to2.mbid = Some("mbid-b".into());
        let to2 = lib.upsert_release(&to2).unwrap();
        let mut t2f = Track::new("Track A", credit.clone());
        t2f.release_id = Some(from2.id);
        let t2f = lib.upsert_track(&t2f).unwrap();
        add_local(&lib, t2f.id, "ta.opus");
        let mut t2t = Track::new("Track B", credit.clone());
        t2t.release_id = Some(to2.id);
        let t2t = lib.upsert_track(&t2t).unwrap();
        add_local(&lib, t2t.id, "tb.opus");

        lib.like(LikeTarget::Release(to2.id)).unwrap();
        lib.unlike(LikeTarget::Release(to2.id)).unwrap();
        lib.like(LikeTarget::Release(from2.id)).unwrap();

        lib.absorb_edition(from2.id, to2.id).unwrap();
        assert!(lib.is_liked(LikeTarget::Release(to2.id)).unwrap());
        assert!(!lib.is_liked(LikeTarget::Release(from2.id)).unwrap());

        // 3. drop_empty_release: liked empty release dropped onto tombstoned sibling.
        let target = lib.upsert_release(&Release::new("Echoes", credit.clone())).unwrap();
        let empty = lib.upsert_release(&Release::new("Echoes", credit.clone())).unwrap();
        let mut te = Track::new("Opening", credit);
        te.release_id = Some(target.id);
        let te = lib.upsert_track(&te).unwrap();
        add_local(&lib, te.id, "open.opus");

        lib.like(LikeTarget::Release(target.id)).unwrap();
        lib.unlike(LikeTarget::Release(target.id)).unwrap();
        lib.like(LikeTarget::Release(empty.id)).unwrap();

        assert!(lib.drop_empty_release(empty.id).unwrap());
        assert!(lib.is_liked(LikeTarget::Release(target.id)).unwrap());
        assert!(!lib.is_liked(LikeTarget::Release(empty.id)).unwrap());
    }
}
