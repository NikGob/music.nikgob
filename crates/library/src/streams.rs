//! Stream tracks and the service links (tables `external_id`,
//! `playlist_remote`, column `track.in_library`).
//!
//! * A track heard from Spotify / YouTube gets a permanent `track` row (its
//!   history needs an id) through [`Library::upsert_stream_track`], with a
//!   stream [`Source`] and its ids in the services. It stays out of the
//!   library listings (`in_library = 0`) until it is liked or put in a live
//!   playlist.
//! * `in_library` is maintained here ([`refresh_in_library`]) and recomputed
//!   whenever likes, playlist entries or sources change: 1 for a track that
//!   has a local source row (live or in Trash) or no stream source at all,
//!   otherwise 1 only while it is liked or in a live playlist. Tracks of
//!   local files therefore always stay in the library, exactly as before.
//! * A downloaded file of a stream track is added to the *same* track as a
//!   local source (the importer's job); the local file then plays, and the
//!   track is a library track for good.
//! * A track known only from an imported listening history, without an id in
//!   any service ("seen", see [`import`]), has no source at all; a marker row
//!   in `external_id` (service `seen`) keeps it out of the library too.

use nikgob_core::model::{
    Artist, ArtistCredit, ArtistId, EntryId, PlaylistId, Release, ReleaseId, Source, SourceKind,
    Track, TrackId, UnixMs, Uuid,
};
use nikgob_core::streaming::{
    AlbumRef, ArtistRef, EntityKind, PlaylistSyncMode, RemoteId, Service, StreamAlbum, StreamTrack, TrackKind,
};
use rusqlite::{Connection, OptionalExtension, params};

use crate::catalog::{
    TRACK_COLS, add_source_in, track_from_row, upsert_artist_in, upsert_release_in,
    upsert_track_in,
};
use crate::db::Library;
use crate::error::{LibraryError, Result};
use crate::types::{PlaylistRemote, RemoteLike, RemoteUnlike};
use crate::util::{get_id, meta_get, meta_set, sort_key};

/// `meta` key of the time a service's likes were first pulled.
fn likes_key(service: Service) -> String {
    format!("likes_pulled.{}", service.as_str())
}

/// Meta key prefix of the ids of `service` unliked here (see
/// [`Library::remote_unlikes`]).
fn unlike_prefix(service: Service) -> String {
    format!("unliked_here.{}.", service.as_str())
}

/// Local cache key in `meta` remembering a track's original live
/// `likes.updated_at` right before a remote `gone` unliked it
/// (`"{tombstone_at}|{prev_liked_at}|{device}|{service}"`), keyed per track
/// (and copied onto linked recording twins) so a transient remote omission can
/// restore its original chronological slot across services without overriding
/// an explicit local or Mesh unlike.
fn remote_gone_key_str(track: &str) -> String {
    format!("{}remote_gone.{track}", import::CACHE_PREFIX)
}

fn remote_gone_key(track: TrackId) -> String {
    remote_gone_key_str(&track.to_string())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RemoteGoneState {
    /// No `remote_gone` marker recorded for this track.
    None,
    /// Marker matches the current tombstone (`stored_tomb == tomb_at` and same
    /// writer across the recording group): transient remote omission.
    Matches,
    /// Marker exists, but the current tombstone disagrees (different timestamp
    /// or writer, locally or on a linked twin): overwritten by an explicit
    /// local or Mesh unlike.
    Overridden,
}

fn track_like_row_full_in(tx: &Connection, track: TrackId) -> Result<Option<(i64, bool, String)>> {
    Ok(tx
        .prepare_cached(
            "SELECT updated_at, deleted != 0, updated_by FROM likes WHERE target_kind = 'track' AND target_id = ?1",
        )?
        .query_row([track.to_string()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?)
}

fn read_remote_gone_state_in(
    tx: &Connection,
    track: TrackId,
    tombstone_at: i64,
    updated_by: &str,
) -> Result<RemoteGoneState> {
    let Some(v) = meta_get(tx, &remote_gone_key(track))? else {
        return Ok(RemoteGoneState::None);
    };
    let mut parts = v.splitn(4, '|');
    let (Some(at_str), Some(prev_str)) = (parts.next(), parts.next()) else {
        return Ok(RemoteGoneState::None);
    };
    let (Ok(at), Ok(_)) = (at_str.parse::<i64>(), prev_str.parse::<i64>()) else {
        return Ok(RemoteGoneState::None);
    };
    let stored_by = parts.next();
    if at != tombstone_at || stored_by.is_some_and(|b| b != updated_by) {
        return Ok(RemoteGoneState::Overridden);
    }
    let mut stmt = tx.prepare_cached(
        "SELECT updated_at, deleted != 0, updated_by FROM likes WHERE target_kind = 'track' AND target_id = ?1",
    )?;
    for twin in crate::recordings::twins_in(tx, &track.to_string())? {
        if let Some((twin_at, twin_del, twin_by)) = stmt
            .query_row([&twin], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, bool>(1)?, r.get::<_, String>(2)?))
            })
            .optional()?
            && twin_del
            && (twin_at != at || stored_by.is_some_and(|b| b != twin_by.as_str()))
        {
            return Ok(RemoteGoneState::Overridden);
        }
    }
    Ok(RemoteGoneState::Matches)
}

fn record_remote_gone_group_in(
    tx: &Connection,
    track: TrackId,
    tombstone_at: i64,
    prev_at: i64,
    device: &str,
    service: Service,
) -> Result<()> {
    let val = format!("{tombstone_at}|{prev_at}|{device}|{}", service.as_str());
    let tid = track.to_string();
    meta_set(tx, &remote_gone_key_str(&tid), &val)?;
    for twin in crate::recordings::twins_in(tx, &tid)? {
        meta_set(tx, &remote_gone_key_str(&twin), &val)?;
    }
    Ok(())
}

pub(crate) fn drop_remote_gone_group_in(tx: &Connection, track: TrackId) -> Result<()> {
    let tid = track.to_string();
    tx.execute("DELETE FROM meta WHERE key = ?1", [remote_gone_key_str(&tid)])?;
    for twin in crate::recordings::twins_in(tx, &tid)? {
        tx.execute("DELETE FROM meta WHERE key = ?1", [remote_gone_key_str(&twin)])?;
    }
    Ok(())
}

/// Whether `track` or any of its linked recording twins still has a
/// `remote_like` row or a pending `unliked_here` entry in `meta` (across
/// all services when `only_service` is `None`, or on that service alone).
fn group_still_tracked_remotely_in(
    tx: &Connection,
    tid: &str,
    only_service: Option<Service>,
) -> Result<bool> {
    let mut group_ids = vec![tid.to_owned()];
    group_ids.extend(crate::recordings::twins_in(tx, tid)?);
    for member in &group_ids {
        let has_remote: bool = match only_service {
            Some(svc) => tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM remote_like WHERE service = ?1 AND track_id = ?2)",
                params![svc.as_str(), member],
                |r| r.get(0),
            )?,
            None => tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM remote_like WHERE track_id = ?1)",
                [member],
                |r| r.get(0),
            )?,
        };
        if has_remote {
            return Ok(true);
        }
        for ext in externals_of(tx, EntityKind::Track, member)? {
            if only_service.is_some_and(|svc| ext.service != svc) {
                continue;
            }
            let ukey = format!("{}{}", unlike_prefix(ext.service), ext.id);
            if meta_get(tx, &ukey)?.is_some() {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn strip_remote_gone_origin(value: &str) -> Option<String> {
    let mut parts = value.splitn(4, '|');
    let at = parts.next()?;
    let prev = parts.next()?;
    let device = parts.next()?;
    parts.next()?;
    Some(format!("{at}|{prev}|{device}"))
}

/// Settles an `Overridden` `remote_gone` marker for `track`'s recording group
/// once `service` confirms absence (either in `gone` or at the end of a
/// non-partial pull):
/// * Drops stale markers for tracks with no tombstone (`None` or live like).
/// * Never touches active `Matches` markers or markers whose `origin_service`
///   belongs to a different service.
/// * Drops the group marker when no service tracks the group anymore; if
///   `service` is the origin and has confirmed absence on itself while another
///   service still tracks the group, strips the `|{service}` origin lock so
///   the remaining service can drop the marker once it settles too.
fn settle_overridden_remote_gone_in(
    tx: &Connection,
    track: TrackId,
    service: Service,
) -> Result<()> {
    let tid = track.to_string();
    let Some(value) = meta_get(tx, &remote_gone_key_str(&tid))? else {
        return Ok(());
    };
    match track_like_row_full_in(tx, track)? {
        None | Some((_, false, _)) => {
            drop_remote_gone_group_in(tx, track)?;
        }
        Some((tomb_at, true, updated_by)) => {
            if read_remote_gone_state_in(tx, track, tomb_at, &updated_by)?
                != RemoteGoneState::Overridden
            {
                return Ok(());
            }
            let origin_service = value.splitn(4, '|').nth(3).and_then(Service::parse);
            if origin_service.is_some_and(|s| s != service) {
                return Ok(());
            }
            if !group_still_tracked_remotely_in(tx, &tid, None)? {
                drop_remote_gone_group_in(tx, track)?;
            } else if origin_service == Some(service)
                && !group_still_tracked_remotely_in(tx, &tid, Some(service))?
                && let Some(stripped) = strip_remote_gone_origin(&value)
            {
                meta_set(tx, &remote_gone_key_str(&tid), &stripped)?;
                for twin in crate::recordings::twins_in(tx, &tid)? {
                    meta_set(tx, &remote_gone_key_str(&twin), &stripped)?;
                }
            }
        }
    }
    Ok(())
}

fn track_like_row_in(tx: &Connection, track: TrackId) -> Result<Option<(i64, bool)>> {
    Ok(tx
        .prepare_cached(
            "SELECT updated_at, deleted != 0 FROM likes WHERE target_kind = 'track' AND target_id = ?1",
        )?
        .query_row([track.to_string()], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?)
}

fn live_anchor_ts_in(tx: &Connection, track: TrackId) -> Result<Option<i64>> {
    let own = track_like_row_in(tx, track)?.and_then(|(ts, del)| (!del).then_some(ts));
    let twin = crate::recordings::earliest_twin_like_in(tx, &track.to_string())?;
    Ok(match (own, twin) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    })
}

/// Maximum `likes.updated_at` across `track` and all its live twin recordings,
/// so a remote `gone` tombstone strictly supersedes every row in the group for
/// LWW userdata merges without jumping to wall-clock `now`.
fn max_group_like_ts_in(tx: &Connection, track: TrackId) -> Result<Option<i64>> {
    let mut max_at = track_like_row_in(tx, track)?.map(|(ts, _)| ts);
    let mut stmt = tx.prepare_cached(
        "SELECT updated_at FROM likes WHERE target_kind = 'track' AND target_id = ?1",
    )?;
    for twin in crate::recordings::twins_in(tx, &track.to_string())? {
        if let Some(ts) = stmt.query_row([&twin], |r| r.get::<_, i64>(0)).optional()? {
            max_at = Some(max_at.map_or(ts, |m| m.max(ts)));
        }
    }
    Ok(max_at)
}

/// Computes `count` timestamps (newest-first: `out[0]` newest, `out[count-1]`
/// oldest) strictly below `upper` (when `upper > 0`), staying strictly inside
/// `(lower, upper)` whenever `upper - lower >= 2` and never falling below
/// `lower` on an adjacent 1 ms gap (`upper - lower == 1`).
fn anchored_timestamps(
    count: usize,
    upper: Option<i64>,
    lower: Option<i64>,
    fallback_tick: impl FnOnce() -> i64,
) -> Vec<i64> {
    if count == 0 {
        return Vec::new();
    }
    let k = count as i64;
    match upper {
        Some(u) => {
            if let Some(l) = lower.filter(|&l| l < u) {
                let span = i128::from(u) - i128::from(l);
                let denom = i128::from(k) + 1;
                if span >= denom {
                    return (0..count)
                        .map(|j| {
                            let offset = (i128::from(j as i64 + 1) * span) / denom;
                            ((i128::from(u) - offset) as i64).max(0)
                        })
                        .collect();
                }
                if span >= 2 {
                    // Tight gap with at least one interior integer `[l + 1, u - 1]`:
                    // spread monotonically inside `(l, u)` without touching either bound.
                    let hi = u - 1;
                    let lo = l + 1;
                    let range = i128::from(hi) - i128::from(lo);
                    let steps = i128::from((k - 1).max(1));
                    return (0..count)
                        .map(|j| {
                            let offset = (i128::from(j as i64) * range) / steps;
                            ((i128::from(hi) - offset) as i64).max(0)
                        })
                        .collect();
                }
                // Adjacent 1 ms gap (`u - l == 1`, no integer strictly between):
                // stay strictly `< u` and never drop below `l` (new rows carry a
                // higher `track.seq` so `ORDER BY updated_at DESC, seq DESC`
                // still places them ahead of `lower`).
                return vec![l.max(0); count];
            }
            // Tail below known anchors (or initial historical import below
            // `existing_min`): space by 1 s when headroom permits so future
            // anchored re-insertions fit cleanly between neighbors.
            let step: i64 = if u > k.saturating_add(1).saturating_mul(1_000) {
                1_000
            } else {
                1
            };
            (0..count)
                .map(|j| u.saturating_sub((j as i64 + 1).saturating_mul(step)).max(0))
                .collect()
        }
        None => {
            let base = fallback_tick();
            let step: i64 = if base > k.saturating_add(1).saturating_mul(1_000) {
                1_000
            } else {
                1
            };
            (0..count)
                .map(|j| base.saturating_sub((j as i64).saturating_mul(step)).max(0))
                .collect()
        }
    }
}

/// One position in a service's newest-first liked list passed to
/// [`Library::take_remote_likes_sync`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteLikeItem {
    /// Already known from a prior pull (`remote_like` or `remote_unlikes`):
    /// never re-stamped; acts as a chronological anchor so any unknown track
    /// appearing below it in the service's newest-first list is placed below
    /// it rather than jumping to the top of «Любимые».
    Known(Option<TrackId>),
    /// Not yet recorded in `remote_like` (and not suppressed by
    /// `remote_unlikes` or a recent local echo).
    Add(StreamTrack),
}

struct PendingAnchored<'a> {
    idx: usize,
    stream: &'a StreamTrack,
    track: TrackId,
    /// `tombstone_at` when restoring a track previously unliked by a transient
    /// remote `gone`.
    gone_tombstone_at: Option<i64>,
    twin_ts: Option<i64>,
}

#[allow(clippy::too_many_arguments)]
fn apply_anchored_entries_in(
    lib: &Library,
    tx: &Connection,
    entries: &[(usize, &StreamTrack)],
    songs: &std::collections::HashMap<String, StreamTrack>,
    upper: Option<i64>,
    lower: Option<i64>,
    seen_at: UnixMs,
    device: &nikgob_core::model::DeviceId,
    anchor_ts: &mut [Option<i64>],
    new: &mut Vec<TrackId>,
) -> Result<()> {
    let mut pending: Vec<PendingAnchored<'_>> = Vec::new();
    let mut pending_tracks = std::collections::HashSet::new();
    let mut dup_remotes: Vec<(&StreamTrack, TrackId)> = Vec::new();

    // Upsert oldest-first so newly created tracks receive monotonically higher
    // `track.seq` for newer items, preserving newest-first order in
    // `liked_tracks` (`ORDER BY updated_at DESC, t.seq DESC`) even when a
    // tight anchor gap forces tied timestamps.
    let mut resolved: Vec<(usize, &StreamTrack, TrackId)> = Vec::with_capacity(entries.len());
    for &(idx, t) in entries.iter().rev() {
        let song = songs.get(&t.id.id).filter(|s| s.id.service == t.id.service);
        let Ok(track) = upsert_stream_track_in(lib, tx, song.unwrap_or(t), None) else {
            continue;
        };
        if song.is_some() {
            set_external(tx, t.id.service, EntityKind::Track, &t.id.id, &track.to_string())?;
        }
        resolved.push((idx, t, track));
    }
    resolved.reverse();

    for (idx, t, track) in resolved {
        if pending_tracks.contains(&track) {
            dup_remotes.push((t, track));
            continue;
        }
        match track_like_row_full_in(tx, track)? {
            Some((live_ts, false, _)) => {
                anchor_ts[idx] = Some(live_ts);
                put_remote_like_in(
                    tx,
                    &RemoteLike {
                        remote: t.id.clone(),
                        track_id: track,
                        pulled: false,
                        seen_at,
                    },
                )?;
            }
            Some((tomb_at, true, updated_by)) => {
                match read_remote_gone_state_in(tx, track, tomb_at, &updated_by)? {
                    RemoteGoneState::Matches => {
                        let twin_ts =
                            crate::recordings::earliest_twin_like_in(tx, &track.to_string())?;
                        pending_tracks.insert(track);
                        pending.push(PendingAnchored {
                            idx,
                            stream: t,
                            track,
                            gone_tombstone_at: Some(tomb_at),
                            twin_ts,
                        });
                    }
                    RemoteGoneState::Overridden => {
                        // Keep the overridden `remote_gone` marker in place until
                        // a genuine live like clears it in `set_like_in`, so a
                        // second remote ID or twin returning in a later pull also
                        // sees `Overridden` and never resurrects.
                        put_remote_like_in(
                            tx,
                            &RemoteLike {
                                remote: t.id.clone(),
                                track_id: track,
                                pulled: false,
                                seen_at,
                            },
                        )?;
                    }
                    RemoteGoneState::None => {
                        // Explicitly unliked locally (or via Mesh): do not resurrect
                        // from a historical or below-anchor remote entry.
                        put_remote_like_in(
                            tx,
                            &RemoteLike {
                                remote: t.id.clone(),
                                track_id: track,
                                pulled: false,
                                seen_at,
                            },
                        )?;
                    }
                }
            }
            None => {
                let _ = crate::recordings::link_recording_for_liked_track_in(tx, &track.to_string())?;
                if let Some((live_ts, false)) = track_like_row_in(tx, track)? {
                    anchor_ts[idx] = Some(live_ts);
                    put_remote_like_in(
                        tx,
                        &RemoteLike {
                            remote: t.id.clone(),
                            track_id: track,
                            pulled: false,
                            seen_at,
                        },
                    )?;
                    continue;
                }
                if crate::recordings::has_tombstoned_twin_in(tx, &track.to_string())? {
                    put_remote_like_in(
                        tx,
                        &RemoteLike {
                            remote: t.id.clone(),
                            track_id: track,
                            pulled: false,
                            seen_at,
                        },
                    )?;
                    continue;
                }
                let twin_ts = crate::recordings::earliest_twin_like_in(tx, &track.to_string())?;
                pending_tracks.insert(track);
                pending.push(PendingAnchored {
                    idx,
                    stream: t,
                    track,
                    gone_tombstone_at: None,
                    twin_ts,
                });
            }
        }
    }

    let need_slots = pending.iter().filter(|p| p.twin_ts.is_none()).count();
    let mut slot_times = anchored_timestamps(need_slots, upper, lower, || lib.tick()).into_iter();
    let mut prev_emitted: Option<i64> = None;
    let base_floor = lower.map_or(0, |l| {
        if upper.is_some_and(|u| u.saturating_sub(l) >= 2) {
            l.saturating_add(1).max(0)
        } else {
            l.max(0)
        }
    });

    for p in pending {
        let ts = if let Some(t0) = p.twin_ts {
            p.gone_tombstone_at
                .map_or(t0, |tomb_at| t0.max(tomb_at.saturating_add(1)))
        } else {
            let computed = slot_times.next().unwrap_or_else(|| lib.tick());
            let (raw, floor) = match p.gone_tombstone_at {
                Some(tomb_at) => {
                    // Always strictly exceed `tomb_at` so JSON userdata LWW
                    // (`userdata::merge_like`) never lets the older transient
                    // tombstone overwrite this restored live like.
                    let min_lww = tomb_at.saturating_add(1);
                    let chosen = if upper.is_none_or(|u| min_lww < u) && lower.is_none_or(|l| min_lww > l) {
                        min_lww
                    } else if computed > tomb_at {
                        computed
                    } else {
                        min_lww
                    };
                    (chosen, base_floor.max(min_lww))
                }
                None => (computed, base_floor),
            };
            let clamped = match prev_emitted {
                Some(prev) if raw > prev => prev.saturating_sub(1).max(floor),
                _ => raw,
            };
            prev_emitted = Some(clamped);
            clamped
        };
        crate::playlists::set_like_in(
            tx,
            nikgob_core::model::LikeTarget::Track(p.track),
            false,
            ts,
            device,
        )?;
        anchor_ts[p.idx] = Some(ts);
        new.push(p.track);
        put_remote_like_in(
            tx,
            &RemoteLike {
                remote: p.stream.id.clone(),
                track_id: p.track,
                pulled: true,
                seen_at,
            },
        )?;
    }

    for (t, track) in dup_remotes {
        put_remote_like_in(
            tx,
            &RemoteLike {
                remote: t.id.clone(),
                track_id: track,
                pulled: false,
                seen_at,
            },
        )?;
    }
    Ok(())
}

/// The reasons of a track (aliased `track`) of its own to be a library
/// track: a file (a local source, or no stream source and not a song only
/// seen in a history), or what [`picked_reason!`] says.
macro_rules! own_reason {
    () => {
        "EXISTS (SELECT 1 FROM source s WHERE s.track_id = track.id AND s.kind = 'local_file')
    OR (NOT EXISTS (SELECT 1 FROM source s WHERE s.track_id = track.id AND s.kind != 'local_file')
        AND NOT EXISTS (SELECT 1 FROM external_id x WHERE x.kind = 'track' AND x.local_id = track.id
                                                      AND x.service = 'seen'))
    OR "
    };
}

/// A track (aliased `track`) the user chose by hand: liked, in a live
/// playlist, added to their songs of its album, or put into the library
/// («В библиотеку», table `track_put`).
macro_rules! picked_reason {
    () => {
        "EXISTS (SELECT 1 FROM likes l WHERE l.target_kind = 'track' AND l.target_id = track.id
                                       AND l.deleted = 0)
    OR EXISTS (SELECT 1 FROM playlist_entry e JOIN playlist p ON p.id = e.playlist_id
                WHERE e.track_id = track.id AND e.deleted = 0 AND p.deleted = 0)
    OR EXISTS (SELECT 1 FROM release_track_selection x WHERE x.track_id = track.id
                  AND x.release_id = track.release_id AND x.choice = 'include' AND x.deleted = 0)
    OR EXISTS (SELECT 1 FROM track_put a WHERE a.track_id = track.id AND a.deleted = 0)"
    };
}

/// `in_library` of the track row aliased `track` (see the module docs): a
/// song added to the user's songs of its album, and every song of an album
/// added whole (but the ones left out of it and a stream twin at the place
/// of a file, see `page_row!`), are library tracks too
/// ([`crate::selection`]). A saved album's like keeps its songs in, unless
/// it stands for the user's songs only (mode `mine`: it came with the like
/// of one of them).
const _: () = assert!(SAME_RELEASE_DURATION_SLACK_MS == 5_000);

const IN_LIBRARY_EXPR: &str = concat!(
    "(",
    own_reason!(),
    picked_reason!(),
    "
    OR (EXISTS (SELECT 1 FROM likes l WHERE l.target_kind = 'release' AND l.target_id = track.release_id
                                        AND l.deleted = 0)
        AND NOT EXISTS (SELECT 1 FROM release_selection rs WHERE rs.release_id = track.release_id
                           AND rs.mode = 'mine' AND rs.deleted = 0))
    OR (EXISTS (SELECT 1 FROM release_selection rs WHERE rs.release_id = track.release_id
                   AND rs.mode = 'whole' AND rs.deleted = 0)
        AND NOT EXISTS (SELECT 1 FROM release_track_selection x WHERE x.track_id = track.id
                           AND x.release_id = track.release_id AND x.choice = 'exclude' AND x.deleted = 0)
        AND NOT (track.has_local = 0 AND track.track_no > 0 AND EXISTS (
                SELECT 1 FROM track o WHERE o.release_id = track.release_id AND o.id != track.id
                   AND o.deleted_at IS NULL AND o.has_local = 1
                   AND o.disc_no = track.disc_no AND o.track_no = track.track_no
                   AND abs(o.duration_ms - track.duration_ms) <= 5000))))"
);

/// A library track (aliased `track`) for a reason of its own, not for its
/// album's: a file, a like, a playlist, added to the user's songs of the
/// album ([`crate::Library::release_listing`]: «Только мои песни»).
pub(crate) const OWN_EXPR: &str = concat!("(", own_reason!(), picked_reason!(), ")");

/// A track (aliased `track`) the user chose by hand ([`picked_reason!`]).
pub(crate) const PICKED_EXPR: &str = concat!("(", picked_reason!(), ")");

/// Recomputes `in_library` of one track (by id text).
pub(crate) fn refresh_in_library(conn: &Connection, track: &str) -> Result<()> {
    conn.execute(
        &format!(
            "UPDATE track SET in_library = {IN_LIBRARY_EXPR}
              WHERE id = ?1 AND in_library IS NOT {IN_LIBRARY_EXPR}"
        ),
        [track],
    )?;
    Ok(())
}

/// Recomputes `in_library` of every track of a release (a saved album
/// keeps its tracks in the library). When tracks enter the library, links any
/// cross-release metadata twins with local files.
pub(crate) fn refresh_in_library_of_release(conn: &Connection, release: &str) -> Result<()> {
    let added = conn.execute(
        &format!(
            "UPDATE track SET in_library = 1
              WHERE release_id = ?1 AND in_library = 0 AND ({IN_LIBRARY_EXPR}) = 1"
        ),
        [release],
    )?;
    conn.execute(
        &format!(
            "UPDATE track SET in_library = 0
              WHERE release_id = ?1 AND in_library = 1 AND ({IN_LIBRARY_EXPR}) = 0"
        ),
        [release],
    )?;
    if added > 0 {
        crate::recordings::link_recordings_for_release_in(conn, release)?;
    }
    Ok(())
}

/// Recomputes `in_library` of every track of a playlist (deleted entries too).
pub(crate) fn refresh_in_library_of_playlist(conn: &Connection, playlist: &str) -> Result<()> {
    conn.execute(
        &format!(
            "UPDATE track SET in_library = {IN_LIBRARY_EXPR}
              WHERE id IN (SELECT track_id FROM playlist_entry WHERE playlist_id = ?1)
                AND in_library IS NOT {IN_LIBRARY_EXPR}"
        ),
        [playlist],
    )?;
    Ok(())
}

/// Recomputes `in_library` of every track; returns how many changed.
pub(crate) fn refresh_in_library_all(conn: &Connection) -> Result<usize> {
    Ok(conn.execute(
        &format!(
            "UPDATE track SET in_library = {IN_LIBRARY_EXPR}
              WHERE in_library IS NOT {IN_LIBRARY_EXPR}"
        ),
        [],
    )?)
}

// ------------------------------------------------------------- external ids

pub(crate) fn external_local(
    conn: &Connection,
    service: Service,
    kind: EntityKind,
    remote: &str,
) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT local_id FROM external_id WHERE service = ?1 AND kind = ?2 AND remote_id = ?3",
            params![service.as_str(), kind.as_str(), remote],
            |r| r.get(0),
        )
        .optional()?)
}

pub(crate) fn set_external(
    conn: &Connection,
    service: Service,
    kind: EntityKind,
    remote: &str,
    local: &str,
) -> Result<()> {
    conn.execute(
        "INSERT INTO external_id(service, kind, remote_id, local_id) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(service, kind, remote_id) DO UPDATE SET local_id = excluded.local_id",
        params![service.as_str(), kind.as_str(), remote, local],
    )?;
    Ok(())
}

pub(crate) fn externals_of(
    conn: &Connection,
    kind: EntityKind,
    local: &str,
) -> Result<Vec<RemoteId>> {
    let mut stmt = conn.prepare_cached(
        "SELECT service, remote_id FROM external_id WHERE kind = ?1 AND local_id = ?2
          ORDER BY service, remote_id",
    )?;
    let rows = stmt.query_map(params![kind.as_str(), local], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (service, remote) = row?;
        // A service unknown to this build comes from a newer one: skip it.
        if let Some(service) = Service::parse(&service) {
            out.push(RemoteId::new(service, remote));
        }
    }
    Ok(out)
}

fn exists(conn: &Connection, table: &str, id: &str) -> Result<bool> {
    Ok(conn.query_row(
        &format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE id = ?1)"),
        [id],
        |r| r.get(0),
    )?)
}

/// The local row a remote id is linked to, if that row still exists.
pub(crate) fn linked(
    conn: &Connection,
    table: &str,
    service: Service,
    kind: EntityKind,
    remote: &str,
) -> Result<Option<String>> {
    match external_local(conn, service, kind, remote)? {
        Some(id) if exists(conn, table, &id)? => Ok(Some(id)),
        _ => Ok(None),
    }
}

pub(crate) fn parse<T: std::str::FromStr>(s: &str) -> Result<T> {
    s.parse().map_err(|_| LibraryError::Invalid(s.to_owned()))
}

/// Upper case, without dashes and spaces; `None` when empty.
pub fn normal_isrc(isrc: Option<&str>) -> Option<String> {
    isrc.and_then(nikgob_core::normal_isrc)
}

// ------------------------------------------------------------ stream tracks

/// The library artist for a credited stream artist: the one linked to its
/// remote id, else the first one with the same name (so a stream track of
/// "Кино" lands on the library's Кино), else the one it is an alias of
/// («Ohara Yuiko» is 大原ゆい子), else a new one. With the name to credit
/// it under: the artist's own when the service spells an alias of it.
fn artist_for(conn: &Connection, a: &ArtistRef, create: bool) -> Result<(Option<ArtistId>, String)> {
    let own = |id: &str| -> Result<String> {
        let name: Option<String> = conn.query_row("SELECT name FROM artist WHERE id = ?1", [id], |r| r.get(0)).optional()?;
        let aliased: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM artist_alias WHERE artist_id = ?1 AND key = ?2 AND source <> 'reading')",
            params![id, nikgob_core::names::name_key(&a.name)],
            |r| r.get(0),
        )?;
        Ok(name.filter(|_| aliased).unwrap_or_else(|| a.name.clone()))
    };
    if let Some(remote) = &a.id
        && let Some(id) = linked(
            conn,
            "artist",
            remote.service,
            EntityKind::Artist,
            &remote.id,
        )?
    {
        return Ok((Some(parse(&id)?), own(&id)?));
    }
    let by_name: Option<String> = conn
        .query_row(
            "SELECT id FROM artist WHERE sort_key = ?1 ORDER BY seq LIMIT 1",
            [sort_key(&a.name)],
            |r| r.get(0),
        )
        .optional()?;
    let by_name = match by_name {
        Some(id) => Some(id),
        None => crate::aliases::alias_of(conn, &a.name)?,
    };
    let (id, name) = match by_name {
        Some(id) => (parse(&id)?, own(&id)?),
        None if !create => return Ok((None, a.name.clone())),
        None => (upsert_artist_in(conn, &Artist::new(a.name.clone()))?.id, a.name.clone()),
    };
    if create && let Some(remote) = &a.id {
        set_external(
            conn,
            remote.service,
            EntityKind::Artist,
            &remote.id,
            &id.to_string(),
        )?;
    }
    Ok((Some(id), name))
}

/// The credit of a service's artists; a name that is several artists
/// («Kevin Penkin、immi» from YouTube, «リコ(CV:富田美憂)») is each of them,
/// without the service's id (it stands for the pair).
fn credit_for(conn: &Connection, artists: &[ArtistRef]) -> Result<ArtistCredit> {
    stream_credit(conn, artists, true)
}

fn stream_credit(conn: &Connection, artists: &[ArtistRef], create: bool) -> Result<ArtistCredit> {
    let mut credit = ArtistCredit::default();
    // The bracket closing the previous name's voice credit.
    let mut tail = String::new();
    for a in artists {
        let parts = nikgob_core::credit::split_credit(&a.name);
        let before = format!("{}, ", std::mem::take(&mut tail));
        if parts.len() < 2 {
            let (id, name) = artist_for(conn, a, create)?;
            credit.push(&before, name, id);
            continue;
        }
        let last = parts.last().map(|p| p.1.clone()).unwrap_or_default();
        for (i, (join, name)) in parts.into_iter().enumerate() {
            let one = ArtistRef::new(None, name.clone());
            let (id, name) = artist_for(conn, &one, create)?;
            credit.push(if i == 0 { before.as_str() } else { join.as_str() }, name, id);
        }
        tail = nikgob_core::credit::closing_tail(&a.name, &last);
    }
    if let Some(last) = credit.0.last_mut() {
        last.join_phrase = tail;
    }
    Ok(credit)
}

fn release_by_credit(conn: &Connection, album: &AlbumRef, credit: &ArtistCredit) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT id FROM release WHERE title_key = ?1 AND artist_key = ?2 ORDER BY seq LIMIT 1",
            params![sort_key(&album.title), sort_key(&credit.display())],
            |r| r.get(0),
        )
        .optional()?)
}

/// Read-only counterpart of `release_for`, including names resolved by alias.
fn stream_home(conn: &Connection, t: &StreamTrack) -> Result<Option<String>> {
    let Some(album) = &t.album else { return Ok(None) };
    if let Some(remote) = &album.id
        && let Some(id) = linked(conn, "release", remote.service, EntityKind::Album, &remote.id)?
    {
        return Ok(Some(id));
    }
    let artists = if album.artists.is_empty() { &t.artists } else { &album.artists };
    let credit = stream_credit(conn, artists, false)?;
    release_by_credit(conn, album, &credit)
}

/// The library release of a stream album: linked by remote id, else the one
/// with the same title and album artist, else a new one.
fn release_for(conn: &Connection, album: &AlbumRef, track_artists: &[ArtistRef]) -> Result<ReleaseId> {
    if let Some(remote) = &album.id
        && let Some(id) = linked(conn, "release", remote.service, EntityKind::Album, &remote.id)?
    {
        return parse(&id);
    }
    let artists = if album.artists.is_empty() { track_artists } else { &album.artists };
    let credit = credit_for(conn, artists)?;
    let id = match release_by_credit(conn, album, &credit)? {
        Some(id) => parse(&id)?,
        None => {
            let mut r = Release::new(album.title.clone(), credit);
            r.year = album.year;
            // The service's own word for it (a search hit says a single
            // from an album); a listing that does not tell keeps Album.
            r.release_type = album.release_type.unwrap_or_default();
            upsert_release_in(conn, &r)?.id
        }
    };
    if let Some(remote) = &album.id {
        set_external(
            conn,
            remote.service,
            EntityKind::Album,
            &remote.id,
            &id.to_string(),
        )?;
    }
    Ok(id)
}

/// Links the remote ids of a stream track's album and artists to the
/// release and credited artists the library track already has (matched by
/// name), unless those remote ids are linked already.
fn link_known(conn: &Connection, track: TrackId, t: &StreamTrack) -> Result<()> {
    let row: Option<(String, Option<String>)> = conn
        .query_row(
            "SELECT artist_credit, release_id FROM track WHERE id = ?1",
            [track.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((credit, release)) = row else {
        return Ok(());
    };
    let credit: ArtistCredit = serde_json::from_str(&credit)?;
    let link = |kind: EntityKind, remote: &RemoteId, local: &str| -> Result<()> {
        if external_local(conn, remote.service, kind, &remote.id)?.is_none() {
            set_external(conn, remote.service, kind, &remote.id, local)?;
        }
        Ok(())
    };
    if let (Some(rid), Some(remote)) = (&release, t.album.as_ref().and_then(|a| a.id.as_ref())) {
        link(EntityKind::Album, remote, rid)?;
    }
    for a in &t.artists {
        let Some(remote) = &a.id else { continue };
        let key = sort_key(&a.name);
        if let Some(local) = credit
            .0
            .iter()
            .find(|p| sort_key(&p.name) == key)
            .and_then(|p| p.artist_id)
        {
            link(EntityKind::Artist, remote, &local.to_string())?;
        }
    }
    Ok(())
}

/// A cover reference that is a web address (a stream cover), not a file.
pub fn is_web_ref(cover_ref: &str) -> bool {
    cover_ref.starts_with("https://") || cover_ref.starts_with("http://")
}

/// Service artwork kept separately from a desktop file reference.
pub const RELEASE_WEB_COVER_PREFIX: &str = "release_web_cover.";

pub(crate) fn web_cover_key(release: &str) -> String {
    format!("{}{RELEASE_WEB_COVER_PREFIX}{release}", import::CACHE_PREFIX)
}

fn web_cover_cached(conn: &Connection, release: &str, url: &str) -> Result<bool> {
    Ok(meta_get(conn, &web_cover_key(release))?
        .is_some_and(|v| v.split_once('|').is_some_and(|(_, stored)| stored == url)))
}

fn remember_release_web_cover_in(conn: &Connection, release: &str, url: &str) -> Result<bool> {
    if !is_web_ref(url) || !exists(conn, "release", release)? {
        return Ok(false);
    }
    let filled = conn.execute(
        "UPDATE release SET cover_ref = ?2 WHERE id = ?1 AND (cover_ref IS NULL OR cover_ref = '')",
        params![release, url],
    )? > 0;
    if web_cover_cached(conn, release, url)? {
        return Ok(filled);
    }
    meta_set(conn, &web_cover_key(release), &format!("{}|{url}", crate::util::now_ms()))?;
    Ok(true)
}

/// Gives the release of a stream track the stream's cover url: when it has
/// no cover, or (`own`, the stream owns the track's metadata) when its
/// cover is another url. A cover file always stays.
fn set_stream_cover(conn: &Connection, track: TrackId, t: &StreamTrack, own: bool) -> Result<()> {
    let Some(url) = t.cover_url.as_deref().filter(|u| is_web_ref(u)) else {
        return Ok(());
    };
    if t.kind == TrackKind::Video {
        return Ok(()); // a frame of the clip, not the album's cover
    }
    if let Some(release) = release_of(conn, &track.to_string())? {
        remember_release_web_cover_in(conn, &release, url)?;
        if own {
            conn.execute(
                "UPDATE release SET cover_ref = ?2 WHERE id = ?1 AND cover_ref IS NOT ?2
                    AND (cover_ref LIKE 'https://%' OR cover_ref LIKE 'http://%')",
                params![release, url],
            )?;
        }
    }
    Ok(())
}

/// The track has a live source of a service ranked above `service`.
fn better_stream_source(conn: &Connection, track: &str, service: Service) -> Result<bool> {
    let mine = service.source_kind().priority();
    let mut stmt = conn.prepare_cached(
        "SELECT DISTINCT kind FROM source
          WHERE track_id = ?1 AND kind != 'local_file' AND trashed_at IS NULL",
    )?;
    let kinds = stmt.query_map([track], |r| r.get::<_, String>(0))?;
    for kind in kinds {
        if SourceKind::parse(&kind?).is_some_and(|k| k.priority() < mine) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn release_of(conn: &Connection, track: &str) -> Result<Option<String>> {
    Ok(conn
        .query_row("SELECT release_id FROM track WHERE id = ?1", [track], |r| r.get::<_, Option<String>>(0))
        .optional()?
        .flatten())
}

/// The track has a live source other than the stream `locator`.
fn other_source_of_any(conn: &Connection, track: &str, locator: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM source WHERE track_id = ?1 AND locator != ?2 AND trashed_at IS NULL)",
        params![track, locator],
        |r| r.get(0),
    )?)
}

/// The release `id` is nobody's: streams a radio, a mix or a search
/// brought that the user never touched. None of its tracks (deleted ones
/// too) has a file, is in the library, was ever played, liked, disliked,
/// put in a playlist, wished, given a speed or lyrics settings of the
/// user's, or chosen on the album; the album was never liked, wished, set
/// up or had a song deleted from it.
fn nobodys_release(conn: &Connection, id: &str) -> Result<bool> {
    Ok(conn.query_row(
        "WITH t(id) AS (SELECT id FROM track WHERE release_id = ?1)
         SELECT NOT EXISTS(SELECT 1 FROM track WHERE release_id = ?1 AND (has_local = 1 OR in_library = 1))
            AND NOT EXISTS(SELECT 1 FROM event WHERE track_id IN t)
            AND NOT EXISTS(SELECT 1 FROM likes WHERE target_kind = 'track' AND target_id IN t)
            AND NOT EXISTS(SELECT 1 FROM remote_like WHERE track_id IN t)
            AND NOT EXISTS(SELECT 1 FROM rec_feedback WHERE target_kind = 'track' AND target_id IN t)
            AND NOT EXISTS(SELECT 1 FROM playlist_entry WHERE track_id IN t)
            AND NOT EXISTS(SELECT 1 FROM wishlist WHERE track_id IN t OR release_id = ?1)
            AND NOT EXISTS(SELECT 1 FROM track_fx WHERE track_id IN t)
            AND NOT EXISTS(SELECT 1 FROM track_put WHERE track_id IN t)
            AND NOT EXISTS(SELECT 1 FROM lyrics_pick WHERE track_id IN t)
            AND NOT EXISTS(SELECT 1 FROM lyrics_show WHERE track_id IN t)
            AND NOT EXISTS(SELECT 1 FROM release_track_selection WHERE track_id IN t OR release_id = ?1)
            AND NOT EXISTS(SELECT 1 FROM likes WHERE target_kind = 'release' AND target_id = ?1)
            AND NOT EXISTS(SELECT 1 FROM release_selection WHERE release_id = ?1)
            AND NOT EXISTS(SELECT 1 FROM unwanted WHERE release_id = ?1)",
        [id],
        |r| r.get(0),
    )?)
}

fn has_local_source(conn: &Connection, track: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM source WHERE track_id = ?1 AND kind = 'local_file')",
        [track],
        |r| r.get(0),
    )?)
}

/// See [`Library::upsert_stream_track`]. With `want`, the stream is attached
/// to that track (created with that id when missing) instead of being looked
/// up: the userdata import restores stream tracks under their old ids.
fn put_remote_like_in(tx: &Connection, like: &RemoteLike) -> Result<()> {
    tx.execute(
        "INSERT INTO remote_like(service, remote_id, track_id, pulled, seen_at)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(service, remote_id) DO UPDATE SET track_id = excluded.track_id,
            pulled = excluded.pulled, seen_at = excluded.seen_at",
        params![
            like.remote.service.as_str(),
            like.remote.id,
            like.track_id.to_string(),
            like.pulled,
            like.seen_at
        ],
    )?;
    Ok(())
}

/// The track has a live source of `service` other than `locator`.
fn other_source_of(conn: &Connection, track: &str, service: Service, locator: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM source WHERE track_id = ?1 AND kind = ?2 AND locator != ?3
                          AND trashed_at IS NULL)",
        params![track, service.source_kind().as_str(), locator],
        |r| r.get(0),
    )?)
}

/// `quality_score` of the source of a stream track: a music video ranks
/// one below the song of the same service ([`score::STREAM_YOUTUBE_CLIP`]).
///
/// [`score::STREAM_YOUTUBE_CLIP`]: nikgob_core::model::score::STREAM_YOUTUBE_CLIP
fn stream_score(t: &StreamTrack) -> i32 {
    match (t.id.service, t.kind) {
        (Service::Youtube, TrackKind::Video) => nikgob_core::model::score::STREAM_YOUTUBE_CLIP,
        (service, _) => service.quality_score(),
    }
}

fn attach_stream_meta(conn: &Connection, id: TrackId, t: &StreamTrack) -> Result<TrackId> {
    link_known(conn, id, t)?;
    set_stream_cover(conn, id, t, false)?;
    same::prefer_cyrillic_in(conn, &id.to_string(), &t.title, t.album.as_ref().map(|a| a.title.as_str()))?;
    Ok(id)
}

pub(crate) fn upsert_stream_track_in(
    lib: &Library,
    conn: &Connection,
    t: &StreamTrack,
    want: Option<TrackId>,
) -> Result<TrackId> {
    upsert_stream_track_collecting(lib, conn, t, want, None)
}

pub(crate) fn upsert_stream_track_collecting(
    lib: &Library,
    conn: &Connection,
    t: &StreamTrack,
    want: Option<TrackId>,
    mut merged: Option<&mut Vec<(TrackId, TrackId)>>,
) -> Result<TrackId> {
    let service = t.id.service;
    let isrc = normal_isrc(t.isrc.as_deref());
    // A clip whose track plays its song (a liked clip turned into the song,
    // the clip id kept for the like): the track stays the song, the clip
    // gets no source of its own.
    if want.is_none()
        && t.kind == TrackKind::Video
        && let Some(id) = linked(conn, "track", service, EntityKind::Track, &t.id.id)?
        && other_source_of(conn, &id, service, &t.id.id)?
    {
        return parse(&id);
    }
    // Which track, and may its metadata follow the stream?
    let (existing, own) = match want {
        Some(id) => {
            let found = exists(conn, "track", &id.to_string())?;
            (found.then_some(id), !found)
        }
        None => match linked(conn, "track", service, EntityKind::Track, &t.id.id)? {
            // The metadata follows the best service the track has (a
            // YouTube copy attached to a Spotify track does not rename it).
            Some(id) => {
                let better = better_stream_source(conn, &id, service)?;
                let mut existing = parse(&id)?;
                if t.kind != TrackKind::Video && !has_local_source(conn, &id)? {
                    let home = match stream_home(conn, t)? {
                        Some(rid) => Some(rid),
                        None => release_of(conn, &id)?,
                    };
                    if let Some(rid) = home {
                        let place = same::stream_place(conn, Some(&rid), t)?;
                        if let Some(local) = same::same_release_match(conn, &rid, t, place.as_ref(), Some(&id))?
                            && local != id && has_local_source(conn, &local)?
                            && !crate::recordings::apart_in(conn, &id, &local)?
                        {
                            let into = parse(&local)?;
                            if crate::catalog::merge_track_in(conn, existing, into, lib.device_id().as_str(), lib.tick())? {
                                if let Some(out) = merged.as_deref_mut() {
                                    out.push((existing, into));
                                }
                                existing = into;
                            }
                        }
                    }
                }
                (Some(existing), !better)
            }
            None => {
                let by_isrc: Option<String> = match &isrc {
                    Some(isrc) => conn
                        .query_row(
                            "SELECT id FROM track WHERE isrc = ?1
                              ORDER BY deleted_at IS NOT NULL, has_local DESC, seq LIMIT 1",
                            [isrc],
                            |r| r.get(0),
                        )
                        .optional()?,
                    None => None,
                };
                // Else the same song by name, artist, album and length
                // (the YouTube copy of a Spotify track has no ISRC).
                let found = match by_isrc {
                    Some(id) => Some(id),
                    None => same::same_song_track(conn, t)?,
                };
                (found.map(|id| parse(&id)).transpose()?, false)
            }
        },
    };
    let id = match existing {
        // Another service's or a local file's track: only gains a source
        // (and its album and artists learn their ids in this service).
        Some(id) if !own || has_local_source(conn, &id.to_string())? => attach_stream_meta(conn, id, t)?,
        _ => write_stream_meta(conn, t, existing.or(want), existing.is_none())?,
    };
    let mut source = Source::new(id, service.source_kind(), t.id.id.clone(), service.codec());
    source.bitrate = Some(service.bitrate_kbps());
    source.quality_score = stream_score(t);
    source.available = t.playable;
    add_source_in(conn, &source)?;
    set_external(conn, service, EntityKind::Track, &t.id.id, &id.to_string())?;
    let tid = id.to_string();
    refresh_in_library(conn, &tid)?;
    crate::recordings::link_recording_for_track_in(conn, &tid)?;
    Ok(id)
}

/// Writes the metadata of the stream `t` (title, credit, album, numbers,
/// length, ISRC, cover) onto the track `id` (a new track when `None`);
/// a `fresh` track starts outside the library. A stream that names no album
/// (YouTube Music's top search result) leaves the track's album and numbers
/// as they are; a stream on the same album without disc/track numbers (e.g.
/// from likes, playlists, or search) preserves its existing disc and track
/// numbers instead of resetting them to zero.
fn write_stream_meta(conn: &Connection, t: &StreamTrack, id: Option<TrackId>, fresh: bool) -> Result<TrackId> {
    let credit = credit_for(conn, &t.artists)?;
    let release_id = t
        .album
        .as_ref()
        .map(|a| release_for(conn, a, &t.artists))
        .transpose()?;
    if id.is_none() && let Some(rid) = release_id {
        let rid = rid.to_string();
        let place = same::stream_place(conn, Some(&rid), t)?;
        if let Some(existing) = same::same_release_match(conn, &rid, t, place.as_ref(), None)? {
            return attach_stream_meta(conn, parse(&existing)?, t);
        }
    }
    let prev: Option<(String, u32, u32)> = match id {
        Some(id) => conn
            .query_row(
                "SELECT release_id, disc_no, track_no FROM track WHERE id = ?1 AND release_id IS NOT NULL",
                [id.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?,
        None => None,
    };
    let mut track = Track::new(t.title.clone(), credit);
    track.id = id.unwrap_or_default();
    track.isrc = normal_isrc(t.isrc.as_deref());
    track.release_id = release_id;
    track.disc_no = t.disc_no.filter(|&d| d > 0).unwrap_or(1);
    track.track_no = t.track_no.unwrap_or(0);
    if let Some((prev_release, prev_disc, prev_no)) = prev {
        match track.release_id {
            None => {
                track.release_id = Some(parse(&prev_release)?);
                track.disc_no = prev_disc.max(1);
                track.track_no = prev_no;
            }
            Some(rid) if rid.to_string() == prev_release => {
                if t.disc_no.is_none_or(|d| d == 0) {
                    track.disc_no = prev_disc.max(1);
                }
                if t.track_no.is_none_or(|n| n == 0) {
                    track.track_no = prev_no;
                }
            }
            Some(_) => {}
        }
    }
    track.duration_ms = t.duration_ms.and_then(|ms| u32::try_from(ms).ok());
    let id = upsert_track_in(conn, &track)?.id;
    set_stream_cover(conn, id, t, true)?;
    if fresh {
        // Out of the library from the start (no flash of a new row).
        conn.execute(
            "UPDATE track SET in_library = 0 WHERE id = ?1",
            [id.to_string()],
        )?;
    }
    Ok(id)
}

fn artist_refs(
    conn: &Connection,
    credit: &ArtistCredit,
    service: Service,
) -> Result<Vec<ArtistRef>> {
    credit
        .0
        .iter()
        .map(|part| {
            let id = match part.artist_id {
                Some(a) => externals_of(conn, EntityKind::Artist, &a.to_string())?
                    .into_iter()
                    .find(|r| r.service == service),
                None => None,
            };
            Ok(ArtistRef::new(id, part.name.clone()))
        })
        .collect()
}

/// title, artist_credit, release_id, disc_no, track_no, duration_ms, isrc
type TrackCols = (
    String,
    String,
    Option<String>,
    i64,
    i64,
    Option<i64>,
    Option<String>,
);

/// The stream tracks a library track is known as, one per live stream
/// source, rebuilt from the database (for the userdata export).
pub(crate) fn stream_refs_in(conn: &Connection, track: TrackId) -> Result<Vec<StreamTrack>> {
    let tid = track.to_string();
    let row: Option<TrackCols> = conn
        .query_row(
            "SELECT title, artist_credit, release_id, disc_no, track_no, duration_ms, isrc
               FROM track WHERE id = ?1",
            [&tid],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            },
        )
        .optional()?;
    let Some((title, credit, release, disc, no, duration, isrc)) = row else {
        return Ok(Vec::new());
    };
    let credit: ArtistCredit = serde_json::from_str(&credit)?;
    let album: Option<(String, String, Option<i64>)> = match &release {
        Some(rid) => conn
            .query_row(
                "SELECT title, artist_credit, year FROM release WHERE id = ?1",
                [rid],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?,
        None => None,
    };
    let sources: Vec<(String, String, bool, i32)> = {
        let mut stmt = conn.prepare_cached(
            "SELECT kind, locator, available, quality_score FROM source
              WHERE track_id = ?1 AND kind != 'local_file' AND trashed_at IS NULL
              ORDER BY kind, added_at, id",
        )?;
        let rows = stmt.query_map([&tid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let mut out = Vec::new();
    for (kind, locator, available, score) in sources {
        let Some(service) = SourceKind::parse(&kind).and_then(SourceKind::service) else {
            continue;
        };
        let mut t = StreamTrack::new(RemoteId::new(service, locator), title.clone());
        if service == Service::Youtube && score == nikgob_core::model::score::STREAM_YOUTUBE_CLIP {
            t.kind = TrackKind::Video;
        }
        t.artists = artist_refs(conn, &credit, service)?;
        if let (Some(rid), Some((atitle, acredit, year))) = (&release, &album) {
            let acredit: ArtistCredit = serde_json::from_str(acredit)?;
            let mut a = AlbumRef::new(
                externals_of(conn, EntityKind::Album, rid)?
                    .into_iter()
                    .find(|r| r.service == service),
                atitle.clone(),
            );
            a.artists = artist_refs(conn, &acredit, service)?;
            a.year = year.map(|y| y as i32);
            t.album = Some(a);
        }
        t.duration_ms = duration.map(|d| d.max(0) as u64);
        t.isrc = isrc.clone();
        t.disc_no = Some(disc.max(1) as u32);
        t.track_no = (no > 0).then_some(no as u32);
        t.playable = available;
        out.push(t);
    }
    Ok(out)
}

// --------------------------------------------------------- playlist remotes

const REMOTE_COLS: &str =
    "playlist_id, service, remote_id, sync_mode, remote_version, synced_at, base_json";

fn remote_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Option<PlaylistRemote>> {
    let service: String = row.get(1)?;
    let mode: String = row.get(3)?;
    let (Some(service), Some(sync_mode)) =
        (Service::parse(&service), PlaylistSyncMode::parse(&mode))
    else {
        return Ok(None);
    };
    Ok(Some(PlaylistRemote {
        playlist_id: get_id(row, 0)?,
        remote: RemoteId::new(service, row.get::<_, String>(2)?),
        sync_mode,
        remote_version: row.get(4)?,
        synced_at: row.get(5)?,
        base_json: row.get(6)?,
    }))
}

/// Semantic outcome of adopting a streaming service's album tracklist into a
/// local release, distinguishing true no-ops from real catalog/release changes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AdoptOutcome {
    /// Newly inserted tracks on this release.
    pub added: usize,
    /// Catalog-level change (tracks added, library membership changed, or a
    /// duplicate stream-only release merged/dropped) that requires reloading
    /// library listings and recommendations.
    pub catalog_changed: bool,
    /// Release-page change (track/disc numbers, total count, year, or title)
    /// that only needs the open release page refreshed when `catalog_changed`
    /// is false.
    pub release_changed: bool,
    /// `(from, into)` track merges performed while adopting the tracklist.
    pub merged: Vec<(TrackId, TrackId)>,
}

impl Library {
    // ---- stream tracks

    /// The library track of a stream track, creating it when needed, and
    /// returns its id. Found by the stream's remote id, else by ISRC, else
    /// as the same song by artist, title, album and length (see [`same`]; so
    /// the same song from the other service, or a downloaded file, gets this
    /// stream as one more source), else created: with its release and
    /// artists (matched by remote id, then by name), outside the library
    /// (`in_library = 0`) until liked or put in a playlist.
    ///
    /// Always records a stream [`Source`] (locator = remote id, codec
    /// vorbis/opus, a `quality_score` below any local file) and the remote ids
    /// of the track, its album and artists. Calling it again for the same
    /// remote track returns the same id and refreshes the metadata of a
    /// stream-only track (a track with a local file keeps its tags).
    pub fn upsert_stream_track(&self, track: &StreamTrack) -> Result<TrackId> {
        self.write(|tx| upsert_stream_track_in(self, tx, track, None))
    }

    /// [`Self::upsert_stream_track`] for many tracks in one transaction.
    pub fn upsert_stream_tracks(&self, tracks: &[StreamTrack]) -> Result<Vec<TrackId>> {
        Ok(self.upsert_stream_tracks_detailed(tracks)?.0)
    }

    /// Like [`Self::upsert_stream_tracks`], also returning any `(from, into)`
    /// duplicate track merges performed during the transaction so live queues
    /// can retarget merged ids.
    pub fn upsert_stream_tracks_detailed(
        &self,
        tracks: &[StreamTrack],
    ) -> Result<(Vec<TrackId>, Vec<(TrackId, TrackId)>)> {
        self.write(|tx| {
            let mut merged = Vec::new();
            let ids = tracks
                .iter()
                .map(|t| upsert_stream_track_collecting(self, tx, t, None, Some(&mut merged)))
                .collect::<Result<Vec<_>>>()?;
            Ok((ids, merged))
        })
    }

    /// The library track a stream track already is, without writing: by
    /// remote id, else ISRC (a live track), else the same song (see
    /// [`same`]). What [`Self::upsert_stream_track`] would attach it to.
    pub fn track_for_stream(&self, t: &StreamTrack) -> Result<Option<TrackId>> {
        self.read(|c| {
            if let Some(id) = linked(c, "track", t.id.service, EntityKind::Track, &t.id.id)? {
                return parse(&id).map(Some);
            }
            if let Some(isrc) = normal_isrc(t.isrc.as_deref()) {
                let found: Option<String> = c
                    .query_row(
                        "SELECT id FROM track WHERE isrc = ?1 AND deleted_at IS NULL
                          ORDER BY has_local DESC, seq LIMIT 1",
                        [isrc],
                        |r| r.get(0),
                    )
                    .optional()?;
                if let Some(id) = found {
                    return parse(&id).map(Some);
                }
            }
            same::same_song_track(c, t)?.map(|id| parse(&id)).transpose()
        })
    }

    /// The whole tracklist of the library album `release`, as a service has
    /// it: the
    /// album's id is linked to the release, its tracks the release has no
    /// row for become stream tracks of it (outside the library until liked
    /// or downloaded, like «Хочу скачать» makes them), a track of the
    /// release that is one of them (its file, a liked stream; also by its
    /// place on the album whatever the titles, see [`same`]) gains that
    /// stream and the album's number when it had none, the release learns
    /// its track count, and a title in Latin letters takes the album's
    /// Cyrillic. Every place gets a row of this release: a song whose
    /// track is on another album the library has files of (the deluxe
    /// edition) gets one here, which the stream moves to. An album id
    /// linked to another release with tracks is left alone; one linked to
    /// an empty release, or to a release of streams nobody kept (a radio
    /// brought a song of the album before its file came), is taken over,
    /// its tracks move here and it goes. A song the
    /// user deleted from the album (`unwanted`) gets no line again.
    /// Returns how many tracks were added.
    pub fn adopt_stream_album(&self, release: ReleaseId, album: &StreamAlbum) -> Result<usize> {
        Ok(self.adopt_stream_album_detailed(release, album)?.added)
    }

    /// Adopts a service's `album` tracklist into `release`, returning whether
    /// catalog membership or release metadata actually changed.
    pub fn adopt_stream_album_detailed(&self, release: ReleaseId, album: &StreamAlbum) -> Result<AdoptOutcome> {
        self.write(|tx| {
            let rid = release.to_string();
            let Some((title, before_total, before_year)) = tx
                .query_row(
                    "SELECT title, total_tracks, year FROM release WHERE id = ?1",
                    [&rid],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<i64>>(1)?, r.get::<_, Option<i64>>(2)?)),
                )
                .optional()?
            else {
                return Ok(AdoptOutcome::default());
            };
            let service = album.id.service;
            // A release of streams nobody kept that held the album id: its
            // tracks move here with the tracklist, then it goes.
            let mut taken_from = None;
            let mut dropped_empty = false;
            match linked(tx, "release", service, EntityKind::Album, &album.id.id)? {
                Some(other) if other != rid => {
                    let empty: bool = tx.query_row(
                        "SELECT NOT EXISTS(SELECT 1 FROM track WHERE release_id = ?1 AND deleted_at IS NULL)",
                        [&other],
                        |r| r.get(0),
                    )?;
                    if empty {
                        log::info!("library: album {} {} was the empty release {other}, now {rid}", service.as_str(), album.id.id);
                        set_external(tx, service, EntityKind::Album, &album.id.id, &rid)?;
                        crate::repairs::drop_empty_release_in(tx, &other, Some(&rid), self.device_id().as_str(), self.tick())?;
                        dropped_empty = true;
                    } else if nobodys_release(tx, &other)? {
                        log::info!("library: album {} {} was the release {other} of streams only, now {rid}", service.as_str(), album.id.id);
                        set_external(tx, service, EntityKind::Album, &album.id.id, &rid)?;
                        taken_from = Some(other);
                    } else {
                        return Ok(AdoptOutcome::default());
                    }
                }
                Some(_) => {}
                None => set_external(tx, service, EntityKind::Album, &album.id.id, &rid)?,
            }
            let counts = |tx: &Connection| -> Result<(i64, i64, i64)> {
                Ok(tx.query_row(
                    "SELECT count(*),
                            coalesce(sum(CASE WHEN in_library = 1 THEN 1 ELSE 0 END), 0),
                            coalesce(sum(CASE WHEN track_no = 0 THEN 1 ELSE 0 END), 0)
                       FROM track WHERE release_id = ?1 AND deleted_at IS NULL",
                    [&rid],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )?)
            };
            let (before_known, before_in_lib, before_unnumbered) = counts(tx)?;
            let mut numbers_fixed = false;
            let mut merged: Vec<(TrackId, TrackId)> = Vec::new();
            let device = self.device_id();
            let reference = AlbumRef {
                id: Some(album.id.clone()),
                title: album.title.clone(),
                artists: album.artists.clone(),
                year: album.year,
                release_type: Some(album.release_type),
            };
            for (i, t) in album.tracks.iter().enumerate() {
                let mut t = t.clone();
                t.album = Some(reference.clone());
                let no = t.track_no.filter(|&n| n > 0).unwrap_or(i as u32 + 1);
                t.track_no = Some(no);
                // A song the user deleted from the album stays out of it.
                if crate::unwanted::unwanted_stream_in(tx, &rid, &t, (t.disc_no.unwrap_or(1).max(1), no))? {
                    continue;
                }
                // The track at its place, whatever its title («滑落亭» of
                // the service is the file «KATSURAKUTEI»).
                let place = same::real_place(tx, (rid.clone(), i64::from(t.disc_no.unwrap_or(1).max(1)), i64::from(no)))?;
                let here = |tx: &Connection, exclude: Option<&str>| -> Result<Option<TrackId>> {
                    let found = match same::same_release_match(tx, &rid, &t, Some(&place), exclude)? {
                        Some(id) => Some(id),
                        None => same::same_song_on_release(tx, &t, &rid)?,
                    };
                    found.map(|id| parse(&id)).transpose()
                };
                let target = match linked(tx, "track", service, EntityKind::Track, &t.id.id)? {
                    Some(l) if !has_local_source(tx, &l)? => {
                        // A single already in the catalog may be the file
                        // at this album position. Fold it before moving it.
                        if let Some(h) = here(tx, Some(&l))?
                            && h.to_string() != l
                            && !crate::recordings::apart_in(tx, &l, &h.to_string())?
                        {
                            let from = parse(&l)?;
                            if crate::catalog::merge_track_in(tx, from, h, device.as_str(), self.tick())? {
                                merged.push((from, h));
                            }
                            Some(h)
                        } else if release_of(tx, &l)?.as_deref() != Some(rid.as_str())
                            && other_source_of_any(tx, &l, &t.id.id)?
                        {
                            Some(TrackId::new())
                        } else {
                            None
                        }
                    }
                    Some(l) if release_of(tx, &l)?.as_deref() == Some(rid.as_str()) => None,
                    // A file of another edition stays there.
                    Some(_) | None => Some(here(tx, None)?.unwrap_or_default()),
                };
                let id = upsert_stream_track_collecting(self, tx, &t, target, Some(&mut merged))?;
                let updated = tx.execute(
                    "UPDATE track SET track_no = ?2, disc_no = ?3
                      WHERE id = ?1 AND release_id = ?4 AND track_no = 0",
                    params![id.to_string(), no, t.disc_no.unwrap_or(1).max(1), rid],
                )?;
                if updated > 0 {
                    numbers_fixed = true;
                }
            }
            merged.extend(same::reconcile_same_release_duplicates_in(tx, Some(&rid), device.as_str(), self.tick())?);
            let total = album.total_tracks.unwrap_or(0).max(album.tracks.len() as u32);
            if total > 0 {
                tx.execute(
                    "UPDATE release SET total_tracks = max(coalesce(total_tracks, 0), ?2) WHERE id = ?1",
                    params![rid, total],
                )?;
            }
            // The service's year for an album that has none (its page
            // shows the date).
            tx.execute(
                "UPDATE release SET year = coalesce(year, ?2) WHERE id = ?1",
                params![rid, album.year.filter(|y| *y > 0)],
            )?;
            let better = nikgob_core::translit::prefer_cyrillic(&title, &album.title);
            let title_changed = better != title;
            if title_changed {
                let key = sort_key(better);
                tx.execute("UPDATE release SET title = ?2, title_key = ?3 WHERE id = ?1", params![rid, better, key])?;
                tx.execute("UPDATE track SET album_key = ?2 WHERE release_id = ?1", params![rid, key])?;
            }
            // An album added whole takes its new songs into the library
            // (placed now: a stream twin of a file stays out).
            refresh_in_library_of_release(tx, &rid)?;
            crate::recordings::link_recordings_for_release_in(tx, &rid)?;
            // The release the album id was taken from: gone once its
            // tracks all moved here.
            let took = taken_from.is_some();
            if let Some(other) = taken_from {
                crate::repairs::drop_empty_release_in(tx, &other, Some(&rid), self.device_id().as_str(), self.tick())?;
            }
            let (after_known, after_in_lib, after_unnumbered) = counts(tx)?;
            let (after_total, after_year): (Option<i64>, Option<i64>) = tx.query_row(
                "SELECT total_tracks, year FROM release WHERE id = ?1",
                [&rid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let added = (after_known - before_known).max(0) as usize;
            let meta_changed = before_total != after_total || before_year != after_year || title_changed;
            let catalog_changed = added > 0 || !merged.is_empty() || after_in_lib != before_in_lib || took || dropped_empty || meta_changed;
            let release_changed = catalog_changed || numbers_fixed || after_unnumbered != before_unnumbered;
            Ok(AdoptOutcome { added, catalog_changed, release_changed, merged })
        })
    }

    /// The year of a library album that has none, from a service. Returns
    /// whether it changed.
    pub fn fill_release_year(&self, release: ReleaseId, year: Option<i32>) -> Result<bool> {
        let Some(year) = year.filter(|y| *y > 0) else { return Ok(false) };
        self.write(|tx| {
            Ok(tx.execute(
                "UPDATE release SET year = ?2 WHERE id = ?1 AND year IS NULL",
                params![release.to_string(), year],
            )? > 0)
        })
    }

    /// Keep a web fallback even when the release's cover path only exists
    /// on the device that imported it.
    pub fn remember_release_web_cover(&self, release: ReleaseId, url: &str) -> Result<bool> {
        let rid = release.to_string();
        if !is_web_ref(url) || self.read(|c| {
            Ok(web_cover_cached(c, &rid, url)? && c.query_row(
                "SELECT EXISTS(SELECT 1 FROM release WHERE id = ?1 AND coalesce(cover_ref, '') != '')",
                [&rid],
                |r| r.get::<_, bool>(0),
            )?)
        })? {
            return Ok(false);
        }
        self.write(|tx| remember_release_web_cover_in(tx, &rid, url))
    }

    /// What a service says about an album the library links to (search
    /// hits, pages, discographies): fills the release's track count and
    /// cover url when it has none (a cover file and a known count stay).
    /// Returns whether it changed.
    pub fn learn_stream_album(
        &self,
        album: &RemoteId,
        total_tracks: Option<u32>,
        cover_url: Option<&str>,
    ) -> Result<bool> {
        let cover = cover_url.filter(|u| is_web_ref(u));
        if total_tracks.is_none() && cover.is_none() {
            return Ok(false);
        }
        // Read first: most albums in search results are not in the library,
        // and a write transaction per card stalled the search.
        let needed: bool = self.read(|c| {
            let Some(id) = linked(c, "release", album.service, EntityKind::Album, &album.id)? else {
                return Ok(false);
            };
            if let Some(url) = cover && !web_cover_cached(c, &id, url)? {
                return Ok(true);
            }
            Ok(c.query_row(
                "SELECT (total_tracks IS NULL AND ?2 IS NOT NULL)
                     OR ((cover_ref IS NULL OR cover_ref = '') AND ?3 IS NOT NULL)
                   FROM release WHERE id = ?1",
                params![id, total_tracks, cover],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(false))
        })?;
        if !needed {
            return Ok(false);
        }
        self.write(|tx| {
            let Some(id) = linked(tx, "release", album.service, EntityKind::Album, &album.id)? else {
                return Ok(false);
            };
            let remembered = match cover {
                Some(url) => remember_release_web_cover_in(tx, &id, url)?,
                None => false,
            };
            Ok(tx.execute(
                "UPDATE release SET total_tracks = ?2
                  WHERE id = ?1 AND total_tracks IS NULL AND ?2 IS NOT NULL",
                params![id, total_tracks],
            )? > 0 || remembered)
        })
    }

    /// Gives a library artist the image url a service shows for it, unless
    /// it has an image of another kind (a file); returns whether it changed.
    pub fn set_stream_artist_image(&self, artist: ArtistId, url: &str) -> Result<bool> {
        if !is_web_ref(url) {
            return Ok(false);
        }
        let current: Option<String> = self.read(|c| {
            Ok(c.query_row("SELECT images FROM artist WHERE id = ?1", [artist.to_string()], |r| r.get(0))
                .optional()?)
        })?;
        let images: Vec<String> = current
            .as_deref()
            .and_then(|i| serde_json::from_str(i).ok())
            .unwrap_or_default();
        if current.is_none() || images.first().is_some_and(|i| i == url) {
            return Ok(false); // nothing to write (shown again: no transaction)
        }
        self.write(|tx| {
            let images: Option<String> = tx
                .query_row("SELECT images FROM artist WHERE id = ?1", [artist.to_string()], |r| r.get(0))
                .optional()?;
            let Some(images) = images else { return Ok(false) };
            let images: Vec<String> = serde_json::from_str(&images).unwrap_or_default();
            if images.first().is_some_and(|i| i == url) || !images.iter().all(|i| is_web_ref(i)) {
                return Ok(false);
            }
            let json = serde_json::to_string(&[url])?;
            tx.execute("UPDATE artist SET images = ?2 WHERE id = ?1", params![artist.to_string(), json])?;
            Ok(true)
        })
    }

    /// The stream tracks a library track is known as (one per stream source).
    pub fn stream_refs(&self, track: TrackId) -> Result<Vec<StreamTrack>> {
        self.read(|c| stream_refs_in(c, track))
    }

    /// Adds the stream `t` as one more source of the existing `track` and
    /// links its remote ids (track, and album / artists where the names
    /// agree), keeping the track's own metadata. For a match found some
    /// other way than by ISRC (the YouTube copy of a Spotify-only track,
    /// found by name and duration): [`Self::upsert_stream_track`] would make
    /// a second track of it. The stream's ISRC fills an empty one.
    ///
    /// When the stream already has a track of its own (liked on that
    /// service before the match was found), that track is merged into
    /// `track` (its likes, playlist entries, history and wishlist item move
    /// over; see [`Self::merge_track_into`]).
    pub fn attach_stream_source(&self, track: TrackId, t: &StreamTrack) -> Result<()> {
        let device = self.device_id();
        let now = self.tick();
        self.write(|tx| {
            let tid = track.to_string();
            if !exists(tx, "track", &tid)? {
                return Err(LibraryError::not_found("track", tid));
            }
            // The stream is a track of its own already: one song, one track.
            if let Some(other) = linked(tx, "track", t.id.service, EntityKind::Track, &t.id.id)?
                && other != tid
            {
                crate::catalog::merge_track_in(tx, parse(&other)?, track, device.as_str(), now)?;
            }
            upsert_stream_track_in(self, tx, t, Some(track))?;
            if let Some(isrc) = normal_isrc(t.isrc.as_deref()) {
                tx.execute(
                    "UPDATE track SET isrc = ?2 WHERE id = ?1 AND (isrc IS NULL OR isrc = '')",
                    params![tid, isrc],
                )?;
            }
            Ok(())
        })
    }

    /// Live tracks without a local file that have a stream source: what a
    /// downloaded file may turn out to be (the importer's Decide stage).
    pub fn stream_only_tracks(&self) -> Result<Vec<Track>> {
        self.read(|c| {
            let mut stmt = c.prepare_cached(&format!(
                "SELECT {TRACK_COLS} FROM track
                  WHERE deleted_at IS NULL
                    AND NOT EXISTS (SELECT 1 FROM source s WHERE s.track_id = track.id
                                       AND s.kind = 'local_file' AND s.trashed_at IS NULL)
                    AND EXISTS (SELECT 1 FROM source s WHERE s.track_id = track.id
                                   AND s.kind != 'local_file' AND s.trashed_at IS NULL)
                  ORDER BY seq"
            ))?;
            let rows = stmt.query_map([], track_from_row)?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    // ---- likes of the services

    /// The service's liked tracks as the last pull saw them.
    pub fn remote_likes(&self, service: Service) -> Result<Vec<RemoteLike>> {
        self.read(|c| {
            let mut stmt = c.prepare_cached(
                "SELECT remote_id, track_id, pulled, seen_at FROM remote_like
                  WHERE service = ?1 ORDER BY seen_at, remote_id",
            )?;
            let rows = stmt.query_map([service.as_str()], |r| {
                Ok(RemoteLike {
                    remote: RemoteId::new(service, r.get::<_, String>(0)?),
                    track_id: get_id(r, 1)?,
                    pulled: r.get(2)?,
                    seen_at: r.get(3)?,
                })
            })?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    /// The remote likes of a track, in every service.
    pub fn remote_likes_of(&self, track: TrackId) -> Result<Vec<RemoteLike>> {
        self.read(|c| {
            let mut stmt = c.prepare_cached(
                "SELECT service, remote_id, pulled, seen_at FROM remote_like
                  WHERE track_id = ?1 ORDER BY service, remote_id",
            )?;
            let rows = stmt.query_map([track.to_string()], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, bool>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (service, remote, pulled, seen_at) = row?;
                if let Some(service) = Service::parse(&service) {
                    out.push(RemoteLike {
                        remote: RemoteId::new(service, remote),
                        track_id: track,
                        pulled,
                        seen_at,
                    });
                }
            }
            Ok(out)
        })
    }

    /// Records that the service likes `like.remote` (insert or replace).
    pub fn put_remote_like(&self, like: &RemoteLike) -> Result<()> {
        self.write(|tx| put_remote_like_in(tx, like))
    }

    /// The service no longer likes `remote`; returns whether it was recorded.
    pub fn delete_remote_like(&self, remote: &RemoteId) -> Result<bool> {
        self.write(|tx| {
            Ok(tx.execute(
                "DELETE FROM remote_like WHERE service = ?1 AND remote_id = ?2",
                params![remote.service.as_str(), remote.id],
            )? > 0)
        })
    }

    /// The ids of `service` unliked here while its list may still show them,
    /// each with when the unlike was sent and how many times.
    pub fn remote_unlikes(&self, service: Service) -> Result<std::collections::HashMap<String, RemoteUnlike>> {
        let prefix = unlike_prefix(service);
        self.read(|c| {
            let mut stmt = c.prepare_cached("SELECT key, value FROM meta WHERE substr(key, 1, length(?1)) = ?1")?;
            let rows = stmt.query_map([&prefix], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            let mut out = std::collections::HashMap::new();
            for row in rows {
                let (key, value) = row?;
                let id = key[prefix.len()..].to_owned();
                let (at, tries) = value.split_once('|').unwrap_or((value.as_str(), "1"));
                out.insert(
                    id,
                    RemoteUnlike {
                        sent_at: at.parse().unwrap_or(0),
                        tries: tries.parse().unwrap_or(1),
                    },
                );
            }
            Ok(out)
        })
    }

    /// Records that `remote` was unliked here at `at` (the `tries`-th time
    /// it is sent): the like checks do not bring it back while the service
    /// still lists it.
    pub fn put_remote_unlike(&self, remote: &RemoteId, at: UnixMs, tries: u32) -> Result<()> {
        let key = format!("{}{}", unlike_prefix(remote.service), remote.id);
        self.write(|tx| meta_set(tx, &key, &format!("{at}|{tries}")))
    }

    /// Forgets the unlikes of `ids` in `service` (gone from its list, or
    /// liked again).
    pub fn drop_remote_unlikes<'a>(&self, service: Service, ids: impl IntoIterator<Item = &'a str>) -> Result<()> {
        let prefix = unlike_prefix(service);
        let keys: Vec<String> = ids.into_iter().map(|id| format!("{prefix}{id}")).collect();
        if keys.is_empty() {
            return Ok(());
        }
        self.write(|tx| {
            for k in &keys {
                tx.execute("DELETE FROM meta WHERE key = ?1", [k])?;
            }
            Ok(())
        })
    }

    /// Brings a service's likes in, in one transaction (a like pull of
    /// hundreds of tracks used to take a few transactions per like):
    /// every track of `liked` (in the order given) gets its library track,
    /// a like here unless it has one, and its `remote_like` row (`pulled`
    /// when the like came from there); every like in `gone` loses its row
    /// and, when it was pulled from the service, its like here. Returns the
    /// tracks newly liked here and the ones unliked here.
    pub fn take_remote_likes(
        &self,
        liked: &[StreamTrack],
        gone: &[RemoteLike],
        seen_at: UnixMs,
    ) -> Result<(Vec<TrackId>, Vec<TrackId>)> {
        self.take_remote_likes_with(liked, &std::collections::HashMap::new(), gone, seen_at)
    }

    /// [`Self::take_remote_likes`] where a liked music video whose id is in
    /// `songs` is stored as that song: the library track is the song's
    /// (its source, metadata, the same-song match), and the video's id is
    /// linked to it and kept as the like's identity (module `clips`).
    pub fn take_remote_likes_with(
        &self,
        liked: &[StreamTrack],
        songs: &std::collections::HashMap<String, StreamTrack>,
        gone: &[RemoteLike],
        seen_at: UnixMs,
    ) -> Result<(Vec<TrackId>, Vec<TrackId>)> {
        self.take_remote_likes_ordered(liked, songs, gone, seen_at, false)
    }

    /// Like [`Self::take_remote_likes_with`], with `historical` set on the
    /// initial pull after logging into a streaming account so newly imported
    /// older remote likes are placed chronologically below any tracks the user
    /// already liked locally rather than jumping above them.
    ///
    /// When `historical` is `true`, `liked` is expected newest-first (matching
    /// the service's own listing); when `false`, `liked` is processed in the
    /// order given (oldest-first so later entries receive higher timestamps).
    /// Prefer [`Self::take_remote_likes_sync`] for full position-aware sync.
    pub fn take_remote_likes_ordered(
        &self,
        liked: &[StreamTrack],
        songs: &std::collections::HashMap<String, StreamTrack>,
        gone: &[RemoteLike],
        seen_at: UnixMs,
        historical: bool,
    ) -> Result<(Vec<TrackId>, Vec<TrackId>)> {
        let items: Vec<RemoteLikeItem> = if historical {
            liked.iter().cloned().map(RemoteLikeItem::Add).collect()
        } else {
            liked.iter().rev().cloned().map(RemoteLikeItem::Add).collect()
        };
        self.take_remote_likes_sync(&items, songs, gone, seen_at, historical)
    }

    /// Position-aware remote likes sync in one transaction.
    ///
    /// `items` is ALWAYS **newest-first** (matching `StreamService::liked` and
    /// `LikedHead::tracks`), carrying both unknown additions
    /// ([`RemoteLikeItem::Add`]) and previously seen anchors
    /// ([`RemoteLikeItem::Known`]):
    /// * On an initial pull (`historical = true`), all new likes are placed
    ///   chronologically below existing local likes in newest-first order, and
    ///   explicit local tombstones are never resurrected.
    /// * On subsequent pulls (`historical = false`), tracks strictly above the
    ///   first known anchor are genuinely newly liked and land at the top of
    ///   «Любимые» (unless already liked locally or matching an already-liked
    ///   local recording twin). Tracks appearing *below* any known anchor
    ///   (backfilled pages, re-appeared unavailable tracks, relinked video IDs)
    ///   are placed strictly below their known anchor(s) and never jump to the
    ///   top.
    /// * Tracks in `gone` lose their `remote_like` row and are unliked only
    ///   when `pulled` is true and no other `remote_like` (e.g. a relinked
    ///   video ID on the same service or a like on another service) still
    ///   references the track.
    pub fn take_remote_likes_sync(
        &self,
        items: &[RemoteLikeItem],
        songs: &std::collections::HashMap<String, StreamTrack>,
        gone: &[RemoteLike],
        seen_at: UnixMs,
        historical: bool,
    ) -> Result<(Vec<TrackId>, Vec<TrackId>)> {
        let device = self.device_id();
        self.write(|tx| {
            let existing_min: Option<i64> = tx.query_row(
                "SELECT MIN(updated_at) FROM likes WHERE target_kind = 'track' AND deleted = 0",
                [],
                |r| r.get(0),
            )?;
            let first_seen_idx = items
                .iter()
                .position(|it| matches!(it, RemoteLikeItem::Known(_)));
            let mut anchor_ts: Vec<Option<i64>> = Vec::with_capacity(items.len());
            for it in items {
                let ts = match it {
                    RemoteLikeItem::Known(Some(tid)) => live_anchor_ts_in(tx, *tid)?,
                    _ => None,
                };
                anchor_ts.push(ts);
            }

            let mut new = Vec::new();
            if historical {
                let all_adds: Vec<(usize, &StreamTrack)> = items
                    .iter()
                    .enumerate()
                    .filter_map(|(i, it)| match it {
                        RemoteLikeItem::Add(t) => Some((i, t)),
                        RemoteLikeItem::Known(_) => None,
                    })
                    .collect();
                if !all_adds.is_empty() {
                    apply_anchored_entries_in(
                        self,
                        tx,
                        &all_adds,
                        songs,
                        existing_min,
                        None,
                        seen_at,
                        &device,
                        &mut anchor_ts,
                        &mut new,
                    )?;
                }
            } else {
                let mut idx = 0;
                while idx < items.len() {
                    if !matches!(items[idx], RemoteLikeItem::Add(_)) {
                        idx += 1;
                        continue;
                    }
                    let run_start = idx;
                    while idx < items.len() && matches!(items[idx], RemoteLikeItem::Add(_)) {
                        idx += 1;
                    }
                    let run_end = idx;
                    let is_top_run = first_seen_idx.is_none_or(|first_known| run_end <= first_known);
                    if is_top_run {
                        let mut resolved: Vec<(&StreamTrack, TrackId, bool)> = Vec::new();
                        // Upsert oldest-first so `t.seq DESC` preserves newest-first
                        // order if two top-run additions ever tie on timestamp.
                        for it in items[run_start..run_end].iter().rev() {
                            let RemoteLikeItem::Add(t) = it else { continue };
                            let song = songs.get(&t.id.id).filter(|s| s.id.service == t.id.service);
                            let Ok(track) = upsert_stream_track_in(self, tx, song.unwrap_or(t), None) else {
                                continue;
                            };
                            if song.is_some() {
                                set_external(
                                    tx,
                                    t.id.service,
                                    EntityKind::Track,
                                    &t.id.id,
                                    &track.to_string(),
                                )?;
                            }
                            let mut here = crate::playlists::is_liked_in(
                                tx,
                                nikgob_core::model::LikeTarget::Track(track),
                            )?;
                            if !here {
                                let _ = crate::recordings::link_recording_for_liked_track_in(
                                    tx,
                                    &track.to_string(),
                                )?;
                                here = crate::playlists::is_liked_in(
                                    tx,
                                    nikgob_core::model::LikeTarget::Track(track),
                                )?;
                            }
                            resolved.push((t, track, here));
                        }
                        // Already oldest-first so `self.tick()` gives the newest
                        // like at index 0 the highest timestamp.
                        for (t, track, already_here) in resolved {
                            let here = already_here
                                || crate::playlists::is_liked_in(
                                    tx,
                                    nikgob_core::model::LikeTarget::Track(track),
                                )?;
                            let mut pulled = !here;
                            if !here {
                                let twin_ts =
                                    crate::recordings::earliest_twin_like_in(tx, &track.to_string())?;
                                let gone_state = match track_like_row_full_in(tx, track)? {
                                    Some((tomb_at, true, updated_by)) => Some((
                                        tomb_at,
                                        read_remote_gone_state_in(tx, track, tomb_at, &updated_by)?,
                                    )),
                                    _ => None,
                                };
                                if matches!(gone_state, Some((_, RemoteGoneState::Overridden))) {
                                    // An explicit local or Mesh unlike overwrote our
                                    // transient `remote_gone`: do not resurrect, and
                                    // keep the marker until a genuine live like clears
                                    // it in `set_like_in` so any other remote ID or
                                    // linked twin returning in this or a later pull
                                    // also sees `Overridden`.
                                    pulled = false;
                                } else {
                                    let gone_restore = match gone_state {
                                        Some((tomb_at, RemoteGoneState::Matches)) => {
                                            Some(tomb_at.saturating_add(1))
                                        }
                                        _ => None,
                                    };
                                    let min_lww =
                                        gone_state.map(|(tomb_at, _)| tomb_at.saturating_add(1));
                                    let mut ts = match (twin_ts, gone_restore) {
                                        (Some(t0), Some(g)) => t0.max(g),
                                        (Some(t0), None) => t0,
                                        (None, Some(g)) => g,
                                        (None, None) => self.tick(),
                                    };
                                    if let Some(m) = min_lww {
                                        ts = ts.max(m);
                                    }
                                    crate::playlists::set_like_in(
                                        tx,
                                        nikgob_core::model::LikeTarget::Track(track),
                                        false,
                                        ts,
                                        &device,
                                    )?;
                                    new.push(track);
                                }
                            }
                            put_remote_like_in(
                                tx,
                                &RemoteLike {
                                    remote: t.id.clone(),
                                    track_id: track,
                                    pulled,
                                    seen_at,
                                },
                            )?;
                        }
                    } else {
                        let upper = anchor_ts[..run_start]
                            .iter()
                            .flatten()
                            .copied()
                            .min()
                            .or(existing_min);
                        let lower = upper.and_then(|u| {
                            anchor_ts[run_end..]
                                .iter()
                                .flatten()
                                .copied()
                                .find(|&l| l < u)
                        });
                        let run_entries: Vec<(usize, &StreamTrack)> = (run_start..run_end)
                            .filter_map(|i| match &items[i] {
                                RemoteLikeItem::Add(t) => Some((i, t)),
                                RemoteLikeItem::Known(_) => None,
                            })
                            .collect();
                        apply_anchored_entries_in(
                            self,
                            tx,
                            &run_entries,
                            songs,
                            upper,
                            lower,
                            seen_at,
                            &device,
                            &mut anchor_ts,
                            &mut new,
                        )?;
                    }
                }
            }

            let mut unliked = Vec::new();
            for k in gone {
                // Read the live `pulled` bit from SQLite BEFORE deleting so a
                // `pulled = 1` transferred by an earlier entry in the same
                // `gone` batch is never lost to a stale input snapshot.
                let live_pulled: bool = tx
                    .query_row(
                        "SELECT pulled FROM remote_like WHERE service = ?1 AND remote_id = ?2",
                        params![k.remote.service.as_str(), k.remote.id],
                        |r| r.get(0),
                    )
                    .optional()?
                    .unwrap_or(false);
                let pulled = k.pulled || live_pulled;
                tx.execute(
                    "DELETE FROM remote_like WHERE service = ?1 AND remote_id = ?2",
                    params![k.remote.service.as_str(), k.remote.id],
                )?;
                let tid = k.track_id.to_string();
                let mut group_ids = vec![tid.clone()];
                group_ids.extend(crate::recordings::twins_in(tx, &tid)?);
                let mut remaining_ids = Vec::new();
                for member in &group_ids {
                    let has_remote: bool = tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM remote_like WHERE track_id = ?1)",
                        [member],
                        |r| r.get(0),
                    )?;
                    if has_remote {
                        remaining_ids.push(member.as_str());
                    }
                }
                if !remaining_ids.is_empty() {
                    if pulled {
                        let same_service_remaining: bool = tx.query_row(
                            "SELECT EXISTS(SELECT 1 FROM remote_like WHERE service = ?1 AND track_id = ?2)",
                            params![k.remote.service.as_str(), &tid],
                            |r| r.get(0),
                        )?;
                        if same_service_remaining {
                            tx.execute(
                                "UPDATE remote_like SET pulled = 1 WHERE service = ?1 AND track_id = ?2",
                                params![k.remote.service.as_str(), &tid],
                            )?;
                        } else {
                            for member in remaining_ids {
                                tx.execute(
                                    "UPDATE remote_like SET pulled = 1 WHERE track_id = ?1",
                                    [member],
                                )?;
                            }
                        }
                    } else {
                        settle_overridden_remote_gone_in(tx, k.track_id, k.remote.service)?;
                    }
                    continue;
                }
                if pulled
                    && let Some((prev_at, false)) = track_like_row_in(tx, k.track_id)?
                {
                    // Tombstone strictly above every row in the recording group
                    // (for LWW userdata merges) without jumping to wall-clock
                    // `now`, so a transient omission that returns can restore at
                    // `tombstone_at + 1` in its original chronological spot.
                    let base_at = max_group_like_ts_in(tx, k.track_id)?.unwrap_or(prev_at);
                    let tombstone_at = base_at.saturating_add(1);
                    crate::playlists::set_like_in(
                        tx,
                        nikgob_core::model::LikeTarget::Track(k.track_id),
                        true,
                        tombstone_at,
                        &device,
                    )?;
                    record_remote_gone_group_in(
                        tx,
                        k.track_id,
                        tombstone_at,
                        prev_at,
                        device.as_str(),
                        k.remote.service,
                    )?;
                    unliked.push(k.track_id);
                } else {
                    settle_overridden_remote_gone_in(tx, k.track_id, k.remote.service)?;
                }
            }
            Ok((new, unliked))
        })
    }

    /// Clears stale `Overridden` `remote_gone` markers originating from
    /// `service` once a non-partial full pull confirms no `remote_like` or
    /// pending `unliked_here` remains anywhere in the track's recording group.
    /// When `service` is the origin and has confirmed full absence on itself
    /// while another service still holds a pending unlike/like, strips the
    /// origin lock so the remaining service can clear the marker once it
    /// settles too. Never touches active `Matches` markers.
    pub fn sweep_overridden_remote_gone(&self, service: Service) -> Result<()> {
        let prefix = format!("{}remote_gone.", import::CACHE_PREFIX);
        let has_any: bool = self.read(|c| {
            Ok(c.query_row(
                "SELECT EXISTS(SELECT 1 FROM meta WHERE substr(key, 1, length(?1)) = ?1)",
                [&prefix],
                |r| r.get(0),
            )?)
        })?;
        if !has_any {
            return Ok(());
        }
        self.write(|tx| {
            let keys: Vec<String> = {
                let mut stmt = tx.prepare_cached(
                    "SELECT key FROM meta WHERE substr(key, 1, length(?1)) = ?1",
                )?;
                let rows = stmt.query_map([&prefix], |r| r.get::<_, String>(0))?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            for key in keys {
                let raw_tid = &key[prefix.len()..];
                let Ok(track) = parse::<TrackId>(raw_tid) else {
                    tx.execute("DELETE FROM meta WHERE key = ?1", [&key])?;
                    continue;
                };
                settle_overridden_remote_gone_in(tx, track, service)?;
            }
            Ok(())
        })
    }

    /// Whether the service's likes were pulled at least once (the first pull
    /// is an import: its likes wait in the wishlist instead of downloading).
    pub fn likes_pulled(&self, service: Service) -> Result<bool> {
        self.read(|c| Ok(meta_get(c, &likes_key(service))?.is_some()))
    }

    pub fn set_likes_pulled(&self, service: Service, at: UnixMs) -> Result<()> {
        self.write(|tx| meta_set(tx, &likes_key(service), &at.to_string()))
    }

    /// Whether the track is shown in the library; `None` for an unknown track.
    pub fn track_in_library(&self, track: TrackId) -> Result<Option<bool>> {
        self.read(|c| {
            Ok(c.query_row(
                "SELECT in_library FROM track WHERE id = ?1",
                [track.to_string()],
                |r| r.get(0),
            )
            .optional()?)
        })
    }

    /// Recomputes `in_library` of these tracks (the library does it itself
    /// on likes, playlist and source changes; this is for repairs).
    pub fn recompute_in_library(&self, tracks: &[TrackId]) -> Result<()> {
        self.write(|tx| {
            for t in tracks {
                refresh_in_library(tx, &t.to_string())?;
            }
            Ok(())
        })
    }

    /// Recomputes `in_library` of every track; returns how many changed.
    pub fn recompute_in_library_all(&self) -> Result<usize> {
        self.write(|tx| refresh_in_library_all(tx))
    }

    // ---- external ids

    /// Links `remote` (of kind `kind`) to the local row `local` (a track,
    /// release, artist or playlist id), replacing an older link of `remote`.
    pub fn set_external_id(&self, kind: EntityKind, remote: &RemoteId, local: Uuid) -> Result<()> {
        self.write(|tx| set_external(tx, remote.service, kind, &remote.id, &local.to_string()))
    }

    /// The local id `remote` is linked to (the row may be gone).
    pub fn external_id_local(&self, kind: EntityKind, remote: &RemoteId) -> Result<Option<Uuid>> {
        self.read(|c| {
            external_local(c, remote.service, kind, &remote.id)?
                .map(|s| parse(&s))
                .transpose()
        })
    }

    /// Every remote id linked to the local row `local`.
    pub fn external_ids(&self, kind: EntityKind, local: Uuid) -> Result<Vec<RemoteId>> {
        self.read(|c| externals_of(c, kind, &local.to_string()))
    }

    /// Removes the link of `remote`; returns whether it existed.
    pub fn remove_external_id(&self, kind: EntityKind, remote: &RemoteId) -> Result<bool> {
        self.write(|tx| {
            Ok(tx.execute(
                "DELETE FROM external_id WHERE service = ?1 AND kind = ?2 AND remote_id = ?3",
                params![remote.service.as_str(), kind.as_str(), remote.id],
            )? > 0)
        })
    }

    /// The existing library track linked to a remote track.
    pub fn track_by_remote(&self, remote: &RemoteId) -> Result<Option<TrackId>> {
        self.read(|c| {
            linked(c, "track", remote.service, EntityKind::Track, &remote.id)?
                .map(|s| parse(&s))
                .transpose()
        })
    }

    /// The existing library release linked to a remote album.
    pub fn release_by_remote(&self, remote: &RemoteId) -> Result<Option<ReleaseId>> {
        self.read(|c| {
            linked(c, "release", remote.service, EntityKind::Album, &remote.id)?
                .map(|s| parse(&s))
                .transpose()
        })
    }

    /// The existing library artist linked to a remote artist.
    pub fn artist_by_remote(&self, remote: &RemoteId) -> Result<Option<ArtistId>> {
        self.read(|c| {
            linked(c, "artist", remote.service, EntityKind::Artist, &remote.id)?
                .map(|s| parse(&s))
                .transpose()
        })
    }

    // ---- playlist remotes

    /// Inserts or replaces the service link of a playlist.
    pub fn put_playlist_remote(&self, r: &PlaylistRemote) -> Result<()> {
        self.write(|tx| {
            // One remote playlist is linked to one library playlist.
            tx.execute(
                "DELETE FROM playlist_remote WHERE service = ?1 AND remote_id = ?2
                    AND playlist_id != ?3",
                params![
                    r.remote.service.as_str(),
                    r.remote.id,
                    r.playlist_id.to_string()
                ],
            )?;
            tx.execute(
                "INSERT INTO playlist_remote(playlist_id, service, remote_id, sync_mode,
                                             remote_version, synced_at, base_json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(playlist_id) DO UPDATE SET service = excluded.service,
                    remote_id = excluded.remote_id, sync_mode = excluded.sync_mode,
                    remote_version = excluded.remote_version, synced_at = excluded.synced_at,
                    base_json = excluded.base_json",
                params![
                    r.playlist_id.to_string(),
                    r.remote.service.as_str(),
                    r.remote.id,
                    r.sync_mode.as_str(),
                    r.remote_version,
                    r.synced_at,
                    r.base_json
                ],
            )?;
            Ok(())
        })
    }

    pub fn playlist_remote(&self, playlist: PlaylistId) -> Result<Option<PlaylistRemote>> {
        self.read(|c| {
            Ok(c.query_row(
                &format!("SELECT {REMOTE_COLS} FROM playlist_remote WHERE playlist_id = ?1"),
                [playlist.to_string()],
                remote_from_row,
            )
            .optional()?
            .flatten())
        })
    }

    /// The library playlist linked to a remote playlist.
    pub fn playlist_by_remote(&self, remote: &RemoteId) -> Result<Option<PlaylistRemote>> {
        self.read(|c| {
            Ok(c.query_row(
                &format!(
                    "SELECT {REMOTE_COLS} FROM playlist_remote WHERE service = ?1 AND remote_id = ?2"
                ),
                params![remote.service.as_str(), remote.id],
                remote_from_row,
            )
            .optional()?
            .flatten())
        })
    }

    /// Every playlist link, by playlist id.
    pub fn playlist_remotes(&self) -> Result<Vec<PlaylistRemote>> {
        self.read(|c| {
            let mut stmt = c.prepare_cached(&format!(
                "SELECT {REMOTE_COLS} FROM playlist_remote ORDER BY playlist_id"
            ))?;
            let rows = stmt.query_map([], remote_from_row)?;
            let mut out = Vec::new();
            for r in rows {
                out.extend(r?);
            }
            Ok(out)
        })
    }

    /// Records a sync: the new remote version, when, and the merge base.
    pub fn mark_playlist_synced(
        &self,
        playlist: PlaylistId,
        remote_version: Option<&str>,
        at: UnixMs,
        base_json: Option<&str>,
    ) -> Result<bool> {
        self.write(|tx| {
            Ok(tx.execute(
                "UPDATE playlist_remote SET remote_version = ?2, synced_at = ?3, base_json = ?4
                  WHERE playlist_id = ?1",
                params![playlist.to_string(), remote_version, at, base_json],
            )? > 0)
        })
    }

    /// Every live entry of `playlist` in playlist order together with its
    /// `added_at` timestamp and any remote track ids linked to it in `service`.
    /// Single batched JOIN replacing per-entry `external_ids` lookups.
    pub fn playlist_external_ids(
        &self,
        playlist: PlaylistId,
        service: Service,
    ) -> Result<Vec<(EntryId, UnixMs, Vec<String>)>> {
        self.read(|c| {
            let mut stmt = c.prepare_cached(
                "SELECT e.id, e.added_at, x.remote_id
                   FROM playlist_entry e
                   JOIN track t ON t.id = e.track_id
                   LEFT JOIN external_id x
                     ON x.kind = 'track' AND x.local_id = e.track_id AND x.service = ?2
                  WHERE e.playlist_id = ?1 AND e.deleted = 0 AND t.deleted_at IS NULL
                  ORDER BY e.position, e.id, x.remote_id",
            )?;
            let rows = stmt.query_map(params![playlist.to_string(), service.as_str()], |r| {
                Ok((
                    get_id::<EntryId>(r, 0)?,
                    r.get::<_, UnixMs>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            })?;
            let mut out: Vec<(EntryId, UnixMs, Vec<String>)> = Vec::new();
            for row in rows {
                let (entry_id, added_at, remote_id) = row?;
                if let Some(last) = out.last_mut().filter(|(id, _, _)| *id == entry_id) {
                    if let Some(rid) = remote_id {
                        last.2.push(rid);
                    }
                } else {
                    let remotes = remote_id.into_iter().collect();
                    out.push((entry_id, added_at, remotes));
                }
            }
            Ok(out)
        })
    }

    /// Counts how many live entries of `playlist` have at least one external
    /// track id in each service.
    pub fn playlist_service_counts(&self, playlist: PlaylistId) -> Result<Vec<(Service, usize)>> {
        self.read(|c| {
            let mut stmt = c.prepare_cached(
                "SELECT x.service, COUNT(DISTINCT e.id)
                   FROM playlist_entry e
                   JOIN track t ON t.id = e.track_id
                   JOIN external_id x ON x.kind = 'track' AND x.local_id = e.track_id
                  WHERE e.playlist_id = ?1 AND e.deleted = 0 AND t.deleted_at IS NULL
                  GROUP BY x.service",
            )?;
            let rows = stmt.query_map([playlist.to_string()], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (svc, count) = row?;
                if let Some(service) = Service::parse(&svc) {
                    out.push((service, count.max(0) as usize));
                }
            }
            Ok(out)
        })
    }

    /// Largest `added_at` among live entries of `playlist`, if any.
    pub fn playlist_max_added_at(&self, playlist: PlaylistId) -> Result<Option<UnixMs>> {
        self.read(|c| {
            Ok(c.query_row(
                "SELECT MAX(e.added_at)
                   FROM playlist_entry e
                   JOIN track t ON t.id = e.track_id
                  WHERE e.playlist_id = ?1 AND e.deleted = 0 AND t.deleted_at IS NULL",
                [playlist.to_string()],
                |r| r.get(0),
            )?)
        })
    }

    /// Unlinks a playlist; returns whether it was linked.
    pub fn delete_playlist_remote(&self, playlist: PlaylistId) -> Result<bool> {
        self.write(|tx| {
            Ok(tx.execute(
                "DELETE FROM playlist_remote WHERE playlist_id = ?1",
                [playlist.to_string()],
            )? > 0)
        })
    }
}

mod clips;
mod import;
mod replace;
mod same;

pub use clips::LikedClip;
pub use replace::TrackSnapshot;
pub use import::{MatchRow, event_id};
pub(crate) use import::{put_saved_mark_in, saved_marks_in};
pub(crate) use same::{SLACK_MS, albums_agree, credit_keys, reconcile_same_release_duplicates_in, song_key};
pub use same::{DURATION_SLACK_MS, SAME_RELEASE_DURATION_SLACK_MS, other_scripts};

#[cfg(test)]
mod tests;

#[cfg(test)]
mod batch_tests {
    use super::*;

    #[test]
    fn playlist_external_ids_and_service_counts_match_per_entry_lookups() {
        let lib = Library::open_in_memory().unwrap();
        let credit = ArtistCredit::single("Band", None);
        let t1 = lib.upsert_track(&Track::new("One", credit.clone())).unwrap();
        let t2 = lib.upsert_track(&Track::new("Two", credit.clone())).unwrap();
        let t3 = lib.upsert_track(&Track::new("Three", credit)).unwrap();
        lib.set_external_id(EntityKind::Track, &RemoteId::new(Service::Spotify, "sp-1a"), *t1.id.as_uuid())
            .unwrap();
        lib.set_external_id(EntityKind::Track, &RemoteId::new(Service::Spotify, "sp-1b"), *t1.id.as_uuid())
            .unwrap();
        lib.set_external_id(EntityKind::Track, &RemoteId::new(Service::Youtube, "yt-1"), *t1.id.as_uuid())
            .unwrap();
        lib.set_external_id(EntityKind::Track, &RemoteId::new(Service::Youtube, "yt-3"), *t3.id.as_uuid())
            .unwrap();

        let pl = lib.create_playlist("Mix").unwrap();
        let e1 = lib.playlist_add(pl.id, t1.id).unwrap();
        let e2 = lib.playlist_add(pl.id, t2.id).unwrap();
        let e3 = lib.playlist_add(pl.id, t3.id).unwrap();

        let sp = lib.playlist_external_ids(pl.id, Service::Spotify).unwrap();
        assert_eq!(sp.len(), 3);
        assert_eq!(sp[0].0, e1.id);
        assert_eq!(sp[0].2, vec!["sp-1a".to_owned(), "sp-1b".to_owned()]);
        assert_eq!(sp[1].0, e2.id);
        assert!(sp[1].2.is_empty());
        assert_eq!(sp[2].0, e3.id);
        assert!(sp[2].2.is_empty());

        let yt = lib.playlist_external_ids(pl.id, Service::Youtube).unwrap();
        assert_eq!(yt[0].2, vec!["yt-1".to_owned()]);
        assert!(yt[1].2.is_empty());
        assert_eq!(yt[2].2, vec!["yt-3".to_owned()]);

        let mut counts = lib.playlist_service_counts(pl.id).unwrap();
        counts.sort_by_key(|(s, _)| s.as_str());
        assert_eq!(counts, vec![(Service::Spotify, 1), (Service::Youtube, 2)]);

        let max_at = lib.playlist_max_added_at(pl.id).unwrap();
        assert_eq!(max_at, Some(e1.added_at.max(e2.added_at).max(e3.added_at)));
    }

    #[test]
    fn resyncing_stream_track_without_number_preserves_album_track_and_disc_no() {
        let lib = Library::open_in_memory().unwrap();
        let album = AlbumRef::new(Some(RemoteId::new(Service::Youtube, "alb-1")), "digital.castle");
        let mut t = StreamTrack::new(RemoteId::new(Service::Youtube, "yt-6"), "дом");
        t.artists = vec![ArtistRef::new(Some(RemoteId::new(Service::Youtube, "art-1")), "nyan.mp3")];
        t.album = Some(album.clone());
        t.disc_no = Some(2);
        t.track_no = Some(6);
        let id = lib.upsert_stream_track(&t).unwrap();
        let saved = lib.get_track(id).unwrap().unwrap();
        assert_eq!((saved.disc_no, saved.track_no), (2, 6));

        // Later sync from likes/search names the same album without disc/track numbers.
        let mut liked = StreamTrack::new(RemoteId::new(Service::Youtube, "yt-6"), "дом");
        liked.artists = t.artists.clone();
        liked.album = Some(album);
        liked.disc_no = None;
        liked.track_no = None;
        let id2 = lib.upsert_stream_track(&liked).unwrap();
        assert_eq!(id2, id);
        let after = lib.get_track(id).unwrap().unwrap();
        assert_eq!((after.disc_no, after.track_no), (2, 6));
    }

    #[test]
    fn unnumbered_tracks_sort_after_numbered_tracks_on_release() {
        let lib = Library::open_in_memory().unwrap();
        let credit = ArtistCredit::single("nyan.mp3", None);
        let rel = lib.upsert_release(&Release::new("digital.castle", credit.clone())).unwrap();
        let mut t1 = Track::new("бездомный король", credit.clone());
        t1.release_id = Some(rel.id);
        t1.disc_no = 1;
        t1.track_no = 1;
        let mut t2 = Track::new("друзья и подруги", credit.clone());
        t2.release_id = Some(rel.id);
        t2.disc_no = 1;
        t2.track_no = 2;
        let mut t0 = Track::new("дом", credit);
        t0.release_id = Some(rel.id);
        t0.disc_no = 1;
        t0.track_no = 0;
        lib.upsert_track(&t1).unwrap();
        lib.upsert_track(&t2).unwrap();
        lib.upsert_track(&t0).unwrap();

        let rows = lib.tracks_of_release(rel.id).unwrap();
        let titles: Vec<&str> = rows.iter().map(|r| r.title.as_str()).collect();
        assert_eq!(titles, vec!["бездомный король", "друзья и подруги", "дом"]);
        assert_eq!(lib.releases_with_unnumbered_tracks().unwrap(), vec![rel.id]);
    }
}
