//! One song on two albums (migration 0022): an OST and its special edition
//! both keep their track, with its own number, tags, cover and file; the
//! two tracks become one *recording*. Nothing is deleted or moved: a link
//! is a row.
//!
//! * [`Library::link_recording`]: two tracks become one recording (their
//!   groups merge), unless the user said they are different songs
//!   ([`Library::set_recording_apart`]); a like of either is a like of all.
//! * What finds them: [`Library::recording_id_pairs`] (the same ISRC,
//!   recording MBID or AcoustID on two albums) and
//!   [`Library::prints_to_link`] (the stored prints not yet compared); the
//!   rule that decides is `nikgob_import::same_audio::same_recording`.
//! * What a link does here: a like or unlike of one track is one of every
//!   track of its recording ([`spread_like_in`]); «Любимые» and the search
//!   show one row of it (`recording_spare`); the plays of either count for
//!   the recording ([`crate::events`]); the lyrics found for one are the
//!   other's when the two are as long ([`Library::share_recording_lyrics`]);
//!   a track item of «Хочу скачать» is done when another album has the
//!   recording's file (`masters::has_recording_file`).

use std::collections::{HashMap, HashSet};

use nikgob_core::clip_title::{fold, same_dual_title, version_split};
use nikgob_core::model::{ArtistCredit, ReleaseId, Source, SourceId, TrackId, Uuid, score};
use nikgob_core::streaming::{EntityKind, StreamTrack, TrackKind};
use nikgob_core::translit::same_translit;
use rusqlite::{Connection, OptionalExtension, params};

use crate::catalog::{SOURCE_COLS, source_from_row};
use crate::db::Library;
use crate::error::Result;
use crate::prints::print_from_blob;
use crate::streams::{credit_keys, linked, normal_isrc, refresh_in_library, song_key};
use crate::util::{get_id, get_json, get_opt_id, meta_get, now_ms, opt_u32, sort_key};

/// Maximum duration delta for metadata-based cross-release recording links
/// (pre-release single vs album track padding/fade differences).
pub const RECORDING_SLACK_MS: i64 = 2_000;

/// Maximum duration delta when matching a stream track to a local file by ISRC.
const ISRC_SLACK_MS: i64 = 10_000;

/// SQL condition (track alias `t`): `t` is eligible for automatic recording
/// linking. Prevents previewing an un-added album from spreading likes into
/// `in_library = 1`.
macro_rules! meta_eligible_sql {
    () => {
        "(t.in_library = 1 OR t.has_local = 1 \
          OR EXISTS (SELECT 1 FROM wishlist w WHERE w.track_id = t.id) \
          OR (t.release_id IS NOT NULL AND (\
                EXISTS (SELECT 1 FROM wishlist w WHERE w.release_id = t.release_id) \
                OR EXISTS (SELECT 1 FROM track o \
                            WHERE o.release_id = t.release_id \
                              AND o.deleted_at IS NULL \
                              AND (o.in_library = 1 OR o.has_local = 1)))))"
    };
}

const META_TRACK_COLS: &str = concat!(
    "t.id, t.title, t.artist_display, t.artist_credit, t.release_id, ",
    "t.duration_ms, t.isrc, t.recording_mbid, ",
    "(t.has_local = 1 AND coalesce(t.active_quality, 0) > 295), ",
    meta_eligible_sql!(),
    ", (SELECT group_concat(ta.artist_id, ',') FROM track_artist ta WHERE ta.track_id = t.id)"
);

const META_TRACK_COL_COUNT: usize = 11;

struct MetaTrack {
    id: String,
    title: String,
    title_key: String,
    version_tags: Vec<String>,
    artist_ids: Vec<String>,
    credit_keys: Vec<String>,
    release_id: Option<String>,
    duration_ms: i64,
    isrc: Option<String>,
    recording_mbid: Option<String>,
    real_local: bool,
    eligible: bool,
}

fn normal_mbid(mbid: Option<&str>) -> Option<String> {
    let s = mbid?.trim().to_ascii_lowercase();
    (!s.is_empty()).then_some(s)
}

/// Edition qualifiers that distinguish separate mixes/masters of a song.
const EDITION_QUALIFIERS: &[(&str, &str)] = &[
    ("explicit", "explicit"),
    ("clean", "clean"),
    ("mono", "mono"),
    ("stereo", "stereo"),
    ("bonus", "bonus"),
    ("бонус", "bonus"),
];

/// Release-only noise words that may accompany "version" without marking an
/// alternate recording ("(Album Version)", "(Original Version)", "(The Full Version)").
const VERSION_RELEASE_NOISE: &[&str] = &[
    "album",
    "original",
    "single",
    "remaster",
    "remastered",
    "remastering",
    "ремастер",
    "ремастеринг",
    "digital",
    "digitally",
    "deluxe",
    "edition",
    "anniversary",
    "expanded",
    "reissue",
    "full",
    "the",
    "version",
    "ver",
    "версия",
];

fn is_year(w: &str) -> bool {
    w.len() == 4
        && (w.starts_with("19") || w.starts_with("20"))
        && w.bytes().all(|b| b.is_ascii_digit())
}

fn extract_edition_tags(segment: &str, tags: &mut Vec<String>) {
    let trimmed = segment.trim_start().to_lowercase();
    if ["feat.", "feat ", "ft.", "ft ", "featuring ", "with ", "при участии "]
        .iter()
        .any(|p| trimmed.starts_with(p))
    {
        return;
    }
    let words: Vec<&str> = trimmed
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    if words.is_empty() {
        return;
    }
    for &word in &words {
        if let Some((_, canonical)) = EDITION_QUALIFIERS.iter().find(|(k, _)| *k == word) {
            tags.push((*canonical).to_owned());
        }
    }
    // Non-year bare numeric qualifier like "(1)" vs "(2)" or " - 1" vs " - 2".
    if words.len() == 1 && words[0].bytes().all(|b| b.is_ascii_digit()) && !is_year(words[0]) {
        tags.push(format!("num:{}", words[0]));
        return;
    }
    // Qualified version labels like "(Japanese Version)", "(English Version)",
    // "(Alternate Version)", "(1st Version)", "(Ver. 2)".
    let has_ver_word = words.iter().any(|w| matches!(*w, "version" | "ver" | "версия"));
    if has_ver_word && words.iter().any(|w| !VERSION_RELEASE_NOISE.contains(w) && !is_year(w)) {
        let f = fold(&trimmed);
        if !f.is_empty() {
            tags.push(f);
        }
    }
}

fn version_tags(title: &str) -> Vec<String> {
    let mut cur = title.to_owned();
    let mut tags = Vec::new();
    while let Some((base, ver)) = version_split(&cur) {
        let f = fold(&ver);
        if !f.is_empty() {
            tags.push(f);
        }
        cur = base;
    }
    // Also detect edition qualifiers in remaining brackets or dash tails
    // (only when a non-empty base title precedes them, so songs literally
    // named "Clean" or "Bonus" keep no qualifier tag).
    let mut rest = cur.as_str();
    let mut has_base = false;
    while let Some(open) = rest.find(['(', '[', '（', '【']) {
        if !fold(&rest[..open]).is_empty() {
            has_base = true;
        }
        let ch = rest[open..].chars().next().unwrap_or('(');
        let close = match ch {
            '(' => ')',
            '[' => ']',
            '（' => '）',
            _ => '】',
        };
        let after = &rest[open + ch.len_utf8()..];
        let (body, next) = match after.find(close) {
            Some(c) => (&after[..c], &after[c + close.len_utf8()..]),
            None => (after, ""),
        };
        if has_base || !fold(next).is_empty() {
            extract_edition_tags(body, &mut tags);
        }
        rest = next;
    }
    for sep in [" - ", " – ", " — "] {
        let mut parts = cur.split(sep);
        if let Some(first) = parts.next()
            && !fold(first).is_empty()
        {
            for tail in parts {
                extract_edition_tags(tail, &mut tags);
            }
        }
    }
    tags.sort();
    tags.dedup();
    tags
}

/// Whether two titles carry different recording versions (live, remix, etc.).
pub fn version_pair(a: &str, b: &str) -> bool {
    version_tags(a) != version_tags(b)
}

fn same_artist_ids_or_keys(
    a_ids: &[String],
    a_keys: &[String],
    b_ids: &[String],
    b_keys: &[String],
) -> bool {
    if a_ids.iter().any(|id| b_ids.contains(id)) {
        return true;
    }
    a_keys
        .iter()
        .any(|ka| b_keys.iter().any(|kb| ka == kb || same_translit(ka, kb)))
}

fn meta_track_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<MetaTrack> {
    let id: String = r.get(0)?;
    let title: String = r.get(1)?;
    let artist_display: String = r.get(2)?;
    let credit: ArtistCredit = get_json(r, 3)?;
    let release_id: Option<String> = r.get(4)?;
    let duration_ms: i64 = r.get(5)?;
    let isrc = normal_isrc(r.get::<_, Option<String>>(6)?.as_deref());
    let recording_mbid = normal_mbid(r.get::<_, Option<String>>(7)?.as_deref());
    let real_local: bool = r.get(8)?;
    let eligible: bool = r.get(9)?;
    let mut artist_ids: Vec<String> = r
        .get::<_, Option<String>>(10)?
        .map(|s| s.split(',').filter(|x| !x.is_empty()).map(str::to_owned).collect())
        .unwrap_or_default();
    for p in &credit.0 {
        if let Some(aid) = p.artist_id {
            let s = aid.to_string();
            if !artist_ids.contains(&s) {
                artist_ids.push(s);
            }
        }
    }
    let mut keys = credit_keys(&artist_display);
    for p in &credit.0 {
        for k in credit_keys(&p.name) {
            if !keys.contains(&k) {
                keys.push(k);
            }
        }
    }
    let title_key = song_key(&title);
    let version_tags = version_tags(&title);
    Ok(MetaTrack {
        id,
        title,
        title_key,
        version_tags,
        artist_ids,
        credit_keys: keys,
        release_id,
        duration_ms,
        isrc,
        recording_mbid,
        real_local,
        eligible,
    })
}

fn meta_match(a: &MetaTrack, b: &MetaTrack) -> bool {
    if a.id == b.id {
        return false;
    }
    if a.release_id.is_some() && a.release_id == b.release_id {
        return false;
    }
    if (a.duration_ms - b.duration_ms).abs() > RECORDING_SLACK_MS {
        return false;
    }
    if a.version_tags != b.version_tags {
        return false;
    }
    if a.title_key.is_empty() || b.title_key.is_empty() {
        return false;
    }
    if a.title_key != b.title_key
        && !same_dual_title(&a.title, &b.title, song_key)
        && !same_translit(&a.title_key, &b.title_key)
    {
        return false;
    }
    if let (Some(x), Some(y)) = (&a.isrc, &b.isrc)
        && x != y
    {
        return false;
    }
    if let (Some(x), Some(y)) = (&a.recording_mbid, &b.recording_mbid)
        && x != y
    {
        return false;
    }
    same_artist_ids_or_keys(&a.artist_ids, &a.credit_keys, &b.artist_ids, &b.credit_keys)
}

/// What decides whether a track is the same recording as another one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordingSide {
    pub track_id: TrackId,
    pub title: String,
    pub release_id: Option<ReleaseId>,
    pub duration_ms: Option<u32>,
    pub isrc: Option<String>,
    pub recording_mbid: Option<String>,
    pub acoustid: Option<String>,
}

/// A stored print not yet compared with the other albums.
#[derive(Clone, Debug, PartialEq)]
pub struct PrintToLink {
    pub source_id: SourceId,
    pub track_id: TrackId,
    pub print: Vec<u32>,
    /// Length of the file (the track's when the print does not say).
    pub duration_ms: Option<u32>,
}

/// A link as exported (`recordings.json`).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RecordingLink {
    pub track_id: TrackId,
    pub recording: String,
    pub how: String,
    pub at: i64,
}

/// Two tracks the user said are different songs, as exported.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RecordingApart {
    pub track_id: TrackId,
    pub other_track: TrackId,
    pub at: i64,
}

const SIDE_COLS: &str = "id, title, release_id, duration_ms, isrc, recording_mbid, acoustid";

fn side_at(r: &rusqlite::Row<'_>, at: usize) -> rusqlite::Result<RecordingSide> {
    Ok(RecordingSide {
        track_id: get_id(r, at)?,
        title: r.get(at + 1)?,
        release_id: get_opt_id(r, at + 2)?,
        duration_ms: opt_u32(r, at + 3)?,
        isrc: r.get(at + 4)?,
        recording_mbid: r.get(at + 5)?,
        acoustid: r.get(at + 6)?,
    })
}

/// The recording `track` is in, if any.
fn group_in(c: &Connection, track: &str) -> Result<Option<String>> {
    Ok(c.prepare_cached("SELECT recording FROM recording_link WHERE track_id = ?1")?
        .query_row([track], |r| r.get(0))
        .optional()?)
}

/// The tracks of the recording `track` is in (just `track` without one).
fn members_in(c: &Connection, track: &str) -> Result<Vec<String>> {
    let Some(g) = group_in(c, track)? else { return Ok(vec![track.to_owned()]) };
    let mut stmt = c.prepare_cached("SELECT track_id FROM recording_link WHERE recording = ?1 ORDER BY track_id")?;
    let rows = stmt.query_map([g], |r| r.get::<_, String>(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The other live tracks of `track`'s recording, the oldest first.
pub(crate) fn twins_in(c: &Connection, track: &str) -> Result<Vec<String>> {
    let mut stmt = c.prepare_cached(
        "SELECT b.track_id FROM recording_link a
           JOIN recording_link b ON b.recording = a.recording AND b.track_id != a.track_id
           JOIN track t ON t.id = b.track_id
          WHERE a.track_id = ?1 AND t.deleted_at IS NULL
          ORDER BY t.seq",
    )?;
    let rows = stmt.query_map([track], |r| r.get::<_, String>(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub(crate) fn apart_in(c: &Connection, a: &str, b: &str) -> Result<bool> {
    Ok(c
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM recording_apart
                            WHERE (track_id = ?1 AND other_track = ?2) OR (track_id = ?2 AND other_track = ?1))",
        )?
        .query_row(params![a, b], |r| r.get(0))?)
}

fn put_apart_in(c: &Connection, a: &str, b: &str, at: i64) -> Result<()> {
    if a == b {
        return Ok(());
    }
    let (x, y) = if a <= b { (a, b) } else { (b, a) };
    c.execute(
        "INSERT OR IGNORE INTO recording_apart(track_id, other_track, at) VALUES (?1, ?2, ?3)",
        params![x, y, at],
    )?;
    Ok(())
}

/// Links `a` and `b` (merging their recordings) unless they are one
/// already or a track of one was said to be another song than a track of
/// the other. A like of any track of the result goes to all of them.
/// Returns whether anything changed.
pub(crate) fn link_in(c: &Connection, a: &str, b: &str, how: &str, at: i64, device: &str) -> Result<bool> {
    if a == b {
        return Ok(false);
    }
    let (ga, gb) = (group_in(c, a)?, group_in(c, b)?);
    if ga.is_some() && ga == gb {
        return Ok(false);
    }
    let (ma, mb) = (members_in(c, a)?, members_in(c, b)?);
    for x in &ma {
        for y in &mb {
            if apart_in(c, x, y)? {
                return Ok(false);
            }
        }
    }
    let insert = |track: &str, group: &str| -> Result<()> {
        c.execute(
            "INSERT INTO recording_link(track_id, recording, how, at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(track_id) DO UPDATE SET recording = excluded.recording",
            params![track, group, how, at],
        )?;
        Ok(())
    };
    match (ga, gb) {
        (Some(x), Some(y)) => {
            c.execute("UPDATE recording_link SET recording = ?1 WHERE recording = ?2", params![x, y])?;
        }
        (Some(x), None) => insert(b, &x)?,
        (None, Some(y)) => insert(a, &y)?,
        (None, None) => {
            let g = Uuid::now_v7().to_string();
            insert(a, &g)?;
            insert(b, &g)?;
        }
    }
    // One ♡ for the recording: liked once, liked everywhere — preserving the
    // earliest original timestamp so linking another edition never bumps an old
    // liked track to the top of «Любимые».
    let all = members_in(c, a)?;
    let earliest_like: Option<i64> = {
        let mut stmt = c.prepare_cached(
            "SELECT updated_at FROM likes WHERE target_kind = 'track' AND target_id = ?1 AND deleted = 0",
        )?;
        let mut min_at: Option<i64> = None;
        for t in &all {
            if let Some(ts) = stmt.query_row([t], |r| r.get::<_, i64>(0)).optional()? {
                min_at = Some(min_at.map_or(ts, |m| m.min(ts)));
            }
        }
        min_at
    };
    if let Some(like_at) = earliest_like {
        for t in &all {
            like_row_in(c, t, false, like_at, device)?;
        }
    }
    crate::masters::settle_wishlist_in(c, a)?;
    crate::masters::settle_wishlist_in(c, b)?;
    Ok(true)
}

/// Fast single-track metadata linking inside an existing write transaction.
/// Links `track` with any eligible cross-release twin (at least one side having
/// a real local file) matching strict metadata rules. Returns how many links
/// were added.
pub(crate) fn link_recording_for_track_in(tx: &Connection, track: &str) -> Result<usize> {
    link_recording_for_track_inner(tx, track, false)
}

/// Like [`link_recording_for_track_in`], treating `track` as eligible for
/// automatic recording linking before its new like flips `in_library` to 1.
/// This ensures a newly pulled stream track (e.g. a YouTube single edition)
/// links to an already-liked local album file immediately and inherits its
/// original like timestamp instead of flashing at the top of «Любимые».
pub(crate) fn link_recording_for_liked_track_in(tx: &Connection, track: &str) -> Result<usize> {
    link_recording_for_track_inner(tx, track, true)
}

fn link_recording_for_track_inner(tx: &Connection, track: &str, assume_eligible: bool) -> Result<usize> {
    let me: Option<MetaTrack> = tx
        .prepare_cached(&format!(
            "SELECT {META_TRACK_COLS} FROM track t
              WHERE t.id = ?1 AND t.deleted_at IS NULL
                AND coalesce(t.active_quality, 0) != {clip}
                AND t.duration_ms IS NOT NULL",
            clip = score::STREAM_YOUTUBE_CLIP,
        ))?
        .query_row([track], meta_track_from_row)
        .optional()?;
    let Some(me) = me else { return Ok(0) };
    if !me.real_local && !me.eligible && !assume_eligible {
        return Ok(0);
    }
    let other_guard = if me.real_local {
        meta_eligible_sql!()
    } else {
        "(t.has_local = 1 AND coalesce(t.active_quality, 0) > 295)"
    };
    let sql = format!(
        "SELECT {META_TRACK_COLS} FROM track t
          WHERE t.deleted_at IS NULL AND t.id != ?1
            AND coalesce(t.active_quality, 0) != {clip}
            AND t.duration_ms IS NOT NULL
            AND abs(t.duration_ms - ?2) <= {slack}
            AND NOT (?3 IS NOT NULL AND t.release_id = ?3)
            AND {other_guard}
            AND NOT EXISTS (SELECT 1 FROM recording_link la
                              JOIN recording_link lb ON lb.recording = la.recording
                             WHERE la.track_id = ?1 AND lb.track_id = t.id)
            AND NOT EXISTS (SELECT 1 FROM recording_apart ra
                             WHERE (ra.track_id = ?1 AND ra.other_track = t.id)
                                OR (ra.track_id = t.id AND ra.other_track = ?1))
          ORDER BY t.has_local DESC, t.active_quality DESC, t.seq",
        clip = score::STREAM_YOUTUBE_CLIP,
        slack = RECORDING_SLACK_MS,
    );
    let candidates: Vec<MetaTrack> = {
        let mut stmt = tx.prepare_cached(&sql)?;
        let rows = stmt.query_map(params![&me.id, me.duration_ms, &me.release_id], meta_track_from_row)?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let matched: Vec<String> = candidates
        .iter()
        .filter(|other| meta_match(&me, other))
        .map(|other| other.id.clone())
        .collect();
    if matched.is_empty() {
        return Ok(0);
    }
    let device = meta_get(tx, "device_id")?.unwrap_or_default();
    let at = now_ms();
    let mut n = 0;
    for other in &matched {
        let (a, b) = if me.real_local { (&me.id, other) } else { (other, &me.id) };
        if link_in(tx, a, b, "meta", at, &device)? {
            n += 1;
        }
    }
    Ok(n)
}

/// Runs [`link_recording_for_track_in`] for every live track of `release`.
pub(crate) fn link_recordings_for_release_in(tx: &Connection, release: &str) -> Result<usize> {
    let ids: Vec<String> = {
        let mut stmt = tx.prepare_cached(
            "SELECT id FROM track WHERE release_id = ?1 AND deleted_at IS NULL ORDER BY disc_no, track_no, seq",
        )?;
        let rows = stmt.query_map([release], |r| r.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let mut n = 0;
    for id in &ids {
        n += link_recording_for_track_in(tx, id)?;
    }
    Ok(n)
}

/// Sets the like row of track `t` (a tombstone only over a live like;
/// a row that says so already keeps its stamp).
fn like_row_in(c: &Connection, t: &str, deleted: bool, at: i64, device: &str) -> Result<()> {
    let changed = if deleted {
        c.execute(
            "UPDATE likes SET deleted = 1, updated_at = ?2, updated_by = ?3
              WHERE target_kind = 'track' AND target_id = ?1 AND deleted = 0",
            params![t, at, device],
        )?
    } else {
        c.execute(
            "INSERT INTO likes(target_kind, target_id, updated_at, updated_by, deleted)
             VALUES ('track', ?1, ?2, ?3, 0)
             ON CONFLICT(target_kind, target_id) DO UPDATE SET
                updated_at = max(excluded.updated_at, likes.updated_at + 1), updated_by = excluded.updated_by, deleted = 0
              WHERE likes.deleted != 0",
            params![t, at, device],
        )?
    };
    if changed > 0 {
        refresh_in_library(c, t)?;
    }
    Ok(())
}

/// Earliest live like timestamp among `track`'s twin recordings, if any.
pub(crate) fn earliest_twin_like_in(c: &Connection, track: &str) -> Result<Option<i64>> {
    let mut stmt = c.prepare_cached(
        "SELECT updated_at FROM likes WHERE target_kind = 'track' AND target_id = ?1 AND deleted = 0",
    )?;
    let mut min_at: Option<i64> = None;
    for t in twins_in(c, track)? {
        if let Some(ts) = stmt.query_row([&t], |r| r.get::<_, i64>(0)).optional()? {
            min_at = Some(min_at.map_or(ts, |m| m.min(ts)));
        }
    }
    Ok(min_at)
}

/// Whether any twin recording of `track` has a tombstoned (explicitly unliked)
/// row in `likes`.
pub(crate) fn has_tombstoned_twin_in(c: &Connection, track: &str) -> Result<bool> {
    let mut stmt = c.prepare_cached(
        "SELECT EXISTS(SELECT 1 FROM likes WHERE target_kind = 'track' AND target_id = ?1 AND deleted != 0)",
    )?;
    for t in twins_in(c, track)? {
        if stmt.query_row([&t], |r| r.get::<_, bool>(0))? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// A like (or, `deleted`, an unlike) of `track` goes to the other tracks of
/// its recording: one ♡ for the song.
pub(crate) fn spread_like_in(c: &Connection, track: &str, deleted: bool, at: i64, device: &str) -> Result<()> {
    for t in twins_in(c, track)? {
        like_row_in(c, &t, deleted, at, device)?;
    }
    Ok(())
}

/// `from` folds into `into` (one track imported twice): its place in a
/// recording and what it was said to be apart from go to `into`.
pub(crate) fn carry_recording_in(c: &Connection, from: &str, into: &str) -> Result<()> {
    match (group_in(c, from)?, group_in(c, into)?) {
        (Some(_), None) => {
            c.execute("UPDATE recording_link SET track_id = ?2 WHERE track_id = ?1", params![from, into])?;
        }
        (Some(f), Some(i)) => {
            if f != i {
                c.execute("UPDATE recording_link SET recording = ?2 WHERE recording = ?1", params![f, i])?;
            }
            c.execute("DELETE FROM recording_link WHERE track_id = ?1", [from])?;
        }
        _ => {}
    }
    // Preserve canonical `(track_id <= other_track)` ordering when carrying apart pairs.
    let others: Vec<String> = {
        let mut stmt = c.prepare_cached(
            "SELECT CASE WHEN track_id = ?1 THEN other_track ELSE track_id END
               FROM recording_apart WHERE track_id = ?1 OR other_track = ?1",
        )?;
        let rows = stmt.query_map([from], |r| r.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for other in others {
        if other == into {
            continue;
        }
        let (a, b) = if into <= other.as_str() { (into, other.as_str()) } else { (other.as_str(), into) };
        c.execute("INSERT OR IGNORE INTO recording_apart(track_id, other_track) VALUES (?1, ?2)", params![a, b])?;
    }
    c.execute("DELETE FROM recording_apart WHERE track_id = ?1 OR other_track = ?1", [from])?;
    Ok(())
}

fn parse(s: &str) -> Result<TrackId> {
    s.parse().map_err(|_| crate::error::LibraryError::Invalid(s.to_owned()))
}

impl Library {
    /// `a` and `b` are one recording (`how`: `ids`, `audio`, `user`).
    /// Returns whether anything changed (nothing when they are one already,
    /// or were said to be different songs).
    pub fn link_recording(&self, a: TrackId, b: TrackId, how: &str) -> Result<bool> {
        let device = self.device_id();
        let now = self.tick();
        self.write(|tx| link_in(tx, &a.to_string(), &b.to_string(), how, now, device.as_str()))
    }

    /// «Разные песни»: `a` and `b` are never linked, whatever finds them.
    pub fn set_recording_apart(&self, a: TrackId, b: TrackId) -> Result<()> {
        self.write(|tx| put_apart_in(tx, &a.to_string(), &b.to_string(), now_ms()))
    }

    /// Whether `a` and `b` were said to be different songs.
    pub fn recording_apart(&self, a: TrackId, b: TrackId) -> Result<bool> {
        self.read(|c| apart_in(c, &a.to_string(), &b.to_string()))
    }

    /// Takes `track` out of its recording: it is another song than every
    /// track that was linked with it (never linked again). Returns those.
    pub fn unlink_recording(&self, track: TrackId) -> Result<Vec<TrackId>> {
        self.write(|tx| {
            let t = track.to_string();
            let Some(g) = group_in(tx, &t)? else { return Ok(Vec::new()) };
            let others: Vec<String> = members_in(tx, &t)?.into_iter().filter(|m| *m != t).collect();
            tx.execute("DELETE FROM recording_link WHERE track_id = ?1", [&t])?;
            let at = now_ms();
            for o in &others {
                put_apart_in(tx, &t, o, at)?;
            }
            // A recording of one track is none.
            tx.execute(
                "DELETE FROM recording_link WHERE recording = ?1
                    AND (SELECT count(*) FROM recording_link WHERE recording = ?1) < 2",
                [&g],
            )?;
            others.iter().map(|o| parse(o)).collect()
        })
    }

    /// Whether `a` and `b` are one recording.
    pub fn same_recording(&self, a: TrackId, b: TrackId) -> Result<bool> {
        if a == b {
            return Ok(true);
        }
        self.read(|c| {
            let (ga, gb) = (group_in(c, &a.to_string())?, group_in(c, &b.to_string())?);
            Ok(ga.is_some() && ga == gb)
        })
    }

    /// The other live tracks of `track`'s recording (the same song on other
    /// albums), the oldest first.
    pub fn recording_twins(&self, track: TrackId) -> Result<Vec<TrackId>> {
        self.read(|c| twins_in(c, &track.to_string())?.iter().map(|t| parse(t)).collect())
    }

    /// Every linked track that is not the copy standing for its recording,
    /// with that copy (`recording_canon`): what «Любимые», the search, the
    /// history and the mixes fold into one.
    pub fn recording_spares(&self) -> Result<HashMap<TrackId, TrackId>> {
        self.read(|c| {
            let mut stmt = c.prepare_cached("SELECT track_id, canon FROM recording_spare")?;
            let rows = stmt.query_map([], |r| Ok((get_id(r, 0)?, get_id(r, 1)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// What decides whether `track` is another track's recording.
    pub fn recording_side(&self, track: TrackId) -> Result<Option<RecordingSide>> {
        self.read(|c| {
            Ok(c.prepare_cached(&format!("SELECT {SIDE_COLS} FROM track WHERE id = ?1 AND deleted_at IS NULL"))?
                .query_row([track.to_string()], |r| side_at(r, 0))
                .optional()?)
        })
    }

    /// Two live tracks on different albums (or without one) with the same
    /// ISRC, recording MBID or AcoustID, at least one with a file, not one
    /// recording yet nor said to be different songs: `track`'s only
    /// (`Some`), or all of them once. Tracks in the library, with a file or
    /// wished for only (not every stream track the history saw).
    pub fn recording_id_pairs(&self, track: Option<TrackId>) -> Result<Vec<(RecordingSide, RecordingSide)>> {
        self.read(|c| {
            let mut stmt = c.prepare_cached(
                "WITH live AS (
                     SELECT t.id, t.title, t.release_id, t.duration_ms, t.isrc, t.recording_mbid, t.acoustid, t.has_local
                       FROM track t
                      WHERE t.deleted_at IS NULL
                        AND (t.in_library = 1 OR t.has_local = 1
                             OR EXISTS (SELECT 1 FROM wishlist w WHERE w.track_id = t.id))),
                 pairs AS (
                     SELECT a.id AS x, b.id AS y FROM live a JOIN live b ON b.isrc = a.isrc AND b.id != a.id
                      WHERE coalesce(a.isrc, '') != ''
                     UNION
                     SELECT a.id, b.id FROM live a JOIN live b ON b.recording_mbid = a.recording_mbid AND b.id != a.id
                      WHERE coalesce(a.recording_mbid, '') != ''
                     UNION
                     SELECT a.id, b.id FROM live a JOIN live b ON b.acoustid = a.acoustid AND b.id != a.id
                      WHERE coalesce(a.acoustid, '') != '')
                 SELECT a.id, a.title, a.release_id, a.duration_ms, a.isrc, a.recording_mbid, a.acoustid,
                        b.id, b.title, b.release_id, b.duration_ms, b.isrc, b.recording_mbid, b.acoustid
                   FROM pairs p JOIN live a ON a.id = p.x JOIN live b ON b.id = p.y
                  WHERE (?1 IS NULL OR a.id = ?1) AND (?1 IS NOT NULL OR a.id < b.id)
                    AND (a.has_local = 1 OR b.has_local = 1)
                    AND NOT (a.release_id IS NOT NULL AND a.release_id = b.release_id)
                    AND NOT EXISTS (SELECT 1 FROM recording_link la JOIN recording_link lb ON lb.recording = la.recording
                                     WHERE la.track_id = a.id AND lb.track_id = b.id)
                    AND NOT EXISTS (SELECT 1 FROM recording_apart ra
                                     WHERE (ra.track_id = a.id AND ra.other_track = b.id)
                                        OR (ra.track_id = b.id AND ra.other_track = a.id))
                  ORDER BY a.id, b.id",
            )?;
            let rows = stmt.query_map([track.map(|t| t.to_string())], |r| Ok((side_at(r, 0)?, side_at(r, 7)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// Stored prints of live local files not yet compared with the other
    /// albums (a new print of a file is compared again), the newest first.
    pub fn prints_to_link(&self, limit: usize) -> Result<Vec<PrintToLink>> {
        self.read(|c| {
            let mut stmt = c.prepare_cached(
                "SELECT p.source_id, s.track_id, p.print, coalesce(p.duration_ms, t.duration_ms)
                   FROM audio_print p
                   JOIN source s ON s.id = p.source_id
                   JOIN track t ON t.id = s.track_id
                  WHERE p.linked_at IS NULL AND p.print IS NOT NULL
                    AND s.kind = 'local_file' AND s.trashed_at IS NULL AND t.deleted_at IS NULL
                  ORDER BY p.at DESC, p.source_id
                  LIMIT ?1",
            )?;
            let rows = stmt.query_map([limit as i64], |r| {
                Ok(PrintToLink {
                    source_id: get_id(r, 0)?,
                    track_id: get_id(r, 1)?,
                    print: print_from_blob(&r.get::<_, Vec<u8>>(2)?),
                    duration_ms: opt_u32(r, 3)?,
                })
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// The print of `source` was compared with the other albums.
    pub fn mark_print_linked(&self, source: SourceId) -> Result<()> {
        self.write(|tx| {
            tx.execute("UPDATE audio_print SET linked_at = ?2 WHERE source_id = ?1", params![source.to_string(), now_ms()])?;
            Ok(())
        })
    }

    /// Another album has `track`'s recording with a file (a track item of
    /// it needs no download).
    pub fn recording_has_file(&self, track: TrackId) -> Result<bool> {
        self.read(|c| {
            let sql = format!("SELECT {}", crate::masters::has_recording_file("?1"));
            Ok(c.prepare_cached(&sql)?.query_row([track.to_string()], |r| r.get(0))?)
        })
    }

    /// Best available non-trashed local file belonging to a live
    /// `recording_link` twin of `track`, preferring real files
    /// (`quality_score > score::SAVED_STREAM`), then highest `quality_score`
    /// and oldest `added_at`.
    pub fn recording_local_source(&self, track: TrackId) -> Result<Option<Source>> {
        self.read(|c| {
            let sql = format!(
                "SELECT {SOURCE_COLS} FROM source
                  WHERE kind = 'local_file' AND trashed_at IS NULL AND available = 1
                    AND track_id IN (
                        SELECT rb.track_id FROM recording_link ra
                          JOIN recording_link rb ON rb.recording = ra.recording AND rb.track_id != ra.track_id
                          JOIN track tb ON tb.id = rb.track_id
                         WHERE ra.track_id = ?1 AND tb.deleted_at IS NULL)
                  ORDER BY (quality_score > {saved}) DESC, quality_score DESC, added_at ASC, id ASC
                  LIMIT 1",
                saved = score::SAVED_STREAM,
            );
            Ok(c.prepare_cached(&sql)?
                .query_row([track.to_string()], source_from_row)
                .optional()?)
        })
    }

    /// Links every live real-local track against eligible cross-release tracks
    /// matching strict metadata rules (`how = "meta"`). Returns how many new
    /// links were added.
    pub fn link_recordings_by_meta(&self) -> Result<usize> {
        let pairs: Vec<(String, String)> = self.read(|c| {
            let sql = format!(
                "SELECT {META_TRACK_COLS} FROM track t
                  WHERE t.deleted_at IS NULL
                    AND coalesce(t.active_quality, 0) != {clip}
                    AND t.duration_ms IS NOT NULL
                    AND {eligible}
                  ORDER BY t.duration_ms, t.seq",
                clip = score::STREAM_YOUTUBE_CLIP,
                eligible = meta_eligible_sql!(),
            );
            let tracks: Vec<MetaTrack> = {
                let mut stmt = c.prepare_cached(&sql)?;
                let rows = stmt.query_map([], meta_track_from_row)?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            let locals: Vec<usize> = tracks
                .iter()
                .enumerate()
                .filter_map(|(i, t)| t.real_local.then_some(i))
                .collect();
            if locals.is_empty() || tracks.len() < 2 {
                return Ok(Vec::new());
            }
            let links: HashMap<String, String> = {
                let mut stmt = c.prepare_cached("SELECT track_id, recording FROM recording_link")?;
                let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            let aparts: HashSet<(String, String)> = {
                let mut stmt = c.prepare_cached("SELECT track_id, other_track FROM recording_apart")?;
                let rows = stmt.query_map([], |r| {
                    let a: String = r.get(0)?;
                    let b: String = r.get(1)?;
                    Ok(if a <= b { (a, b) } else { (b, a) })
                })?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            let mut out = Vec::new();
            for &li in &locals {
                let a = &tracks[li];
                let lo = tracks.partition_point(|t| t.duration_ms < a.duration_ms - RECORDING_SLACK_MS);
                let mut j = lo;
                while j < tracks.len() && tracks[j].duration_ms <= a.duration_ms + RECORDING_SLACK_MS {
                    let b = &tracks[j];
                    j += 1;
                    if b.real_local && li >= j - 1 {
                        continue;
                    }
                    if a.id == b.id {
                        continue;
                    }
                    if let (Some(ga), Some(gb)) = (links.get(&a.id), links.get(&b.id))
                        && ga == gb
                    {
                        continue;
                    }
                    if !meta_match(a, b) {
                        continue;
                    }
                    let key = if a.id <= b.id {
                        (a.id.clone(), b.id.clone())
                    } else {
                        (b.id.clone(), a.id.clone())
                    };
                    if aparts.contains(&key) {
                        continue;
                    }
                    out.push((a.id.clone(), b.id.clone()));
                }
            }
            Ok(out)
        })?;
        if pairs.is_empty() {
            return Ok(0);
        }
        let device = self.device_id();
        let now = self.tick();
        self.write(|tx| {
            let mut n = 0;
            for (a, b) in &pairs {
                if link_in(tx, a, b, "meta", now, device.as_str())? {
                    n += 1;
                }
            }
            Ok(n)
        })
    }

    /// Runs strict metadata linking for a single track; returns how many new
    /// links were added.
    pub fn link_recording_by_meta(&self, track: TrackId) -> Result<usize> {
        let tid = track.to_string();
        self.write(|tx| link_recording_for_track_in(tx, &tid))
    }

    /// Runs strict metadata linking for every live track of `release`; returns
    /// how many new links were added.
    pub fn link_recordings_for_release(&self, release: ReleaseId) -> Result<usize> {
        let rid = release.to_string();
        self.write(|tx| link_recordings_for_release_in(tx, &rid))
    }

    /// Read-only check: whether `track` matches any live cross-release track
    /// with a real local file by strict metadata (ignoring eligibility, still
    /// respecting `recording_apart` and excluding YouTube clips).
    pub fn has_matching_local_recording(&self, track: TrackId) -> Result<bool> {
        self.read(|c| {
            let tid = track.to_string();
            let me: Option<MetaTrack> = c
                .prepare_cached(&format!(
                    "SELECT {META_TRACK_COLS} FROM track t
                      WHERE t.id = ?1 AND t.deleted_at IS NULL
                        AND coalesce(t.active_quality, 0) != {clip}
                        AND t.duration_ms IS NOT NULL",
                    clip = score::STREAM_YOUTUBE_CLIP,
                ))?
                .query_row([&tid], meta_track_from_row)
                .optional()?;
            let Some(me) = me else { return Ok(false) };
            let sql = format!(
                "SELECT {META_TRACK_COLS} FROM track t
                  WHERE t.deleted_at IS NULL AND t.id != ?1
                    AND t.has_local = 1 AND coalesce(t.active_quality, 0) > {saved}
                    AND t.duration_ms IS NOT NULL
                    AND abs(t.duration_ms - ?2) <= {slack}
                    AND NOT (?3 IS NOT NULL AND t.release_id = ?3)
                    AND NOT EXISTS (SELECT 1 FROM recording_apart ra
                                     WHERE (ra.track_id = ?1 AND ra.other_track = t.id)
                                        OR (ra.track_id = t.id AND ra.other_track = ?1))",
                saved = score::SAVED_STREAM,
                slack = RECORDING_SLACK_MS,
            );
            let mut stmt = c.prepare_cached(&sql)?;
            let rows = stmt.query_map(params![&me.id, me.duration_ms, &me.release_id], meta_track_from_row)?;
            for row in rows {
                let other = row?;
                if meta_match(&me, &other) {
                    return Ok(true);
                }
            }
            Ok(false)
        })
    }

    /// Read-only lookup of a live real-local track on another release matching
    /// `stream` (by existing link, ISRC, or strict metadata), without mutating
    /// the database. Ignores whether the local track already has a source of
    /// `stream`'s service, and respects `recording_apart`.
    /// Returns `(twin_track_id, twin_release_title, twin_liked)`.
    pub fn matching_local_recording(&self, stream: &StreamTrack) -> Result<Option<(TrackId, Option<String>, bool)>> {
        if stream.kind == TrackKind::Video {
            return Ok(None);
        }
        self.read(|c| {
            let existing = linked(c, "track", stream.id.service, EntityKind::Track, &stream.id.id)?;
            let stream_release = match stream.album.as_ref().and_then(|a| a.id.as_ref()) {
                Some(rid) => linked(c, "release", rid.service, EntityKind::Album, &rid.id)?,
                None => None,
            };
            if let Some(eid) = existing.as_deref() {
                let linked_twin: Option<(TrackId, Option<String>, bool)> = c
                    .prepare_cached(
                        "SELECT tb.id, r.title,
                                EXISTS(SELECT 1 FROM likes lk WHERE lk.target_kind = 'track'
                                          AND lk.target_id = tb.id AND lk.deleted = 0)
                           FROM recording_link ra
                           JOIN recording_link rb ON rb.recording = ra.recording AND rb.track_id != ra.track_id
                           JOIN track tb ON tb.id = rb.track_id
                           LEFT JOIN release r ON r.id = tb.release_id
                          WHERE ra.track_id = ?1 AND tb.deleted_at IS NULL
                            AND tb.has_local = 1 AND coalesce(tb.active_quality, 0) > ?2
                          ORDER BY tb.active_quality DESC, tb.seq
                          LIMIT 1",
                    )?
                    .query_row(params![eid, score::SAVED_STREAM], |r| {
                        Ok((get_id::<TrackId>(r, 0)?, r.get(1)?, r.get(2)?))
                    })
                    .optional()?;
                if linked_twin.is_some() {
                    return Ok(linked_twin);
                }
            }
            let stream_isrc = normal_isrc(stream.isrc.as_deref());
            let stream_dur = stream.duration_ms.filter(|&d| d > 0).map(|d| d as i64);
            if let Some(ref isrc) = stream_isrc {
                struct IsrcCand {
                    id: String,
                    title: String,
                    release_id: Option<String>,
                    duration_ms: Option<i64>,
                    release_title: Option<String>,
                    liked: bool,
                }
                let cands: Vec<IsrcCand> = {
                    let mut stmt = c.prepare_cached(
                        "SELECT t.id, t.title, t.release_id, t.duration_ms, r.title,
                                EXISTS(SELECT 1 FROM likes lk WHERE lk.target_kind = 'track'
                                          AND lk.target_id = t.id AND lk.deleted = 0)
                           FROM track t
                           LEFT JOIN release r ON r.id = t.release_id
                          WHERE t.deleted_at IS NULL AND t.has_local = 1
                            AND coalesce(t.active_quality, 0) > ?1
                            AND t.isrc = ?2
                          ORDER BY t.active_quality DESC, t.seq",
                    )?;
                    let rows = stmt.query_map(params![score::SAVED_STREAM, isrc], |r| {
                        Ok(IsrcCand {
                            id: r.get(0)?,
                            title: r.get(1)?,
                            release_id: r.get(2)?,
                            duration_ms: r.get(3)?,
                            release_title: r.get(4)?,
                            liked: r.get(5)?,
                        })
                    })?;
                    rows.collect::<rusqlite::Result<_>>()?
                };
                for cand in cands {
                    if existing.as_deref() == Some(cand.id.as_str()) {
                        continue;
                    }
                    if stream_release.is_some() && stream_release == cand.release_id {
                        continue;
                    }
                    if let Some(eid) = existing.as_deref()
                        && apart_in(c, eid, &cand.id)?
                    {
                        continue;
                    }
                    if version_pair(&cand.title, &stream.title) {
                        continue;
                    }
                    if let (Some(a), Some(b)) = (stream_dur, cand.duration_ms)
                        && (a - b).abs() > ISRC_SLACK_MS
                    {
                        continue;
                    }
                    return Ok(Some((parse(&cand.id)?, cand.release_title, cand.liked)));
                }
            }
            let Some(dur) = stream_dur else { return Ok(None) };
            let stream_title_key = song_key(&stream.title);
            if stream_title_key.is_empty() {
                return Ok(None);
            }
            let stream_versions = version_tags(&stream.title);
            let mut stream_artist_ids: Vec<String> = Vec::new();
            let mut stream_artist_keys: Vec<String> = Vec::new();
            for a in &stream.artists {
                if let Some(remote) = &a.id
                    && let Some(aid) = linked(c, "artist", remote.service, EntityKind::Artist, &remote.id)?
                    && !stream_artist_ids.contains(&aid)
                {
                    stream_artist_ids.push(aid);
                }
                let by_name: Option<String> = c
                    .prepare_cached("SELECT id FROM artist WHERE sort_key = ?1 ORDER BY seq LIMIT 1")?
                    .query_row([sort_key(&a.name)], |r| r.get(0))
                    .optional()?;
                let aid = match by_name {
                    Some(id) => Some(id),
                    None => crate::aliases::alias_of(c, &a.name)?,
                };
                if let Some(aid) = aid
                    && !stream_artist_ids.contains(&aid)
                {
                    stream_artist_ids.push(aid);
                }
                for k in credit_keys(&a.name) {
                    if !stream_artist_keys.contains(&k) {
                        stream_artist_keys.push(k);
                    }
                }
            }
            if stream_artist_ids.is_empty() && stream_artist_keys.is_empty() {
                return Ok(None);
            }
            let sql = format!(
                "SELECT {META_TRACK_COLS}, r.title,
                        EXISTS(SELECT 1 FROM likes lk WHERE lk.target_kind = 'track'
                                  AND lk.target_id = t.id AND lk.deleted = 0)
                   FROM track t
                   LEFT JOIN release r ON r.id = t.release_id
                  WHERE t.deleted_at IS NULL AND t.has_local = 1
                    AND coalesce(t.active_quality, 0) > {saved}
                    AND t.duration_ms IS NOT NULL
                    AND abs(t.duration_ms - ?1) <= {slack}
                  ORDER BY t.active_quality DESC, t.seq",
                saved = score::SAVED_STREAM,
                slack = RECORDING_SLACK_MS,
            );
            let cands: Vec<(MetaTrack, Option<String>, bool)> = {
                let mut stmt = c.prepare_cached(&sql)?;
                let rows = stmt.query_map([dur], |r| {
                    Ok((
                        meta_track_from_row(r)?,
                        r.get::<_, Option<String>>(META_TRACK_COL_COUNT)?,
                        r.get::<_, bool>(META_TRACK_COL_COUNT + 1)?,
                    ))
                })?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            for (cand, rtitle, liked) in cands {
                if existing.as_deref() == Some(cand.id.as_str()) {
                    continue;
                }
                if stream_release.is_some() && stream_release == cand.release_id {
                    continue;
                }
                if let Some(eid) = existing.as_deref()
                    && apart_in(c, eid, &cand.id)?
                {
                    continue;
                }
                if let (Some(x), Some(y)) = (&stream_isrc, &cand.isrc)
                    && x != y
                {
                    continue;
                }
                if cand.version_tags != stream_versions {
                    continue;
                }
                if cand.title_key.is_empty() {
                    continue;
                }
                if cand.title_key != stream_title_key
                    && !same_dual_title(&cand.title, &stream.title, song_key)
                    && !same_translit(&cand.title_key, &stream_title_key)
                {
                    continue;
                }
                if !same_artist_ids_or_keys(
                    &cand.artist_ids,
                    &cand.credit_keys,
                    &stream_artist_ids,
                    &stream_artist_keys,
                ) {
                    continue;
                }
                return Ok(Some((parse(&cand.id)?, rtitle, liked)));
            }
            Ok(None)
        })
    }

    /// Another album `track`'s recording is on (the one with a real local file
    /// first, then any local file, then the oldest).
    pub fn recording_album(&self, track: TrackId) -> Result<Option<(ReleaseId, String)>> {
        self.read(|c| {
            Ok(c.prepare_cached(
                "SELECT r.id, r.title FROM recording_link a
                   JOIN track ta ON ta.id = a.track_id
                   JOIN recording_link b ON b.recording = a.recording AND b.track_id != a.track_id
                   JOIN track tb ON tb.id = b.track_id
                   JOIN release r ON r.id = tb.release_id
                  WHERE a.track_id = ?1 AND ta.deleted_at IS NULL AND tb.deleted_at IS NULL
                    AND (ta.release_id IS NULL OR ta.release_id != tb.release_id)
                  ORDER BY (tb.has_local = 1 AND coalesce(tb.active_quality, 0) > ?2) DESC, tb.has_local DESC, tb.seq
                  LIMIT 1",
            )?
            .query_row(params![track.to_string(), score::SAVED_STREAM], |r| {
                Ok((get_id::<ReleaseId>(r, 0)?, r.get::<_, String>(1)?))
            })
            .optional()?)
        })
    }

    /// For each linked track, another album its recording is on: the album
    /// and its title (the one with a file first, then the oldest).
    pub fn recording_albums(&self) -> Result<HashMap<TrackId, (ReleaseId, String)>> {
        self.read(|c| {
            let mut stmt = c.prepare_cached(
                "SELECT a.track_id, r.id, r.title FROM recording_link a
                   JOIN track ta ON ta.id = a.track_id
                   JOIN recording_link b ON b.recording = a.recording AND b.track_id != a.track_id
                   JOIN track tb ON tb.id = b.track_id
                   JOIN release r ON r.id = tb.release_id
                  WHERE ta.deleted_at IS NULL AND tb.deleted_at IS NULL
                    AND (ta.release_id IS NULL OR ta.release_id != tb.release_id)
                  ORDER BY a.track_id, (tb.has_local = 1 AND coalesce(tb.active_quality, 0) > ?1) DESC, tb.has_local DESC, tb.seq",
            )?;
            let rows = stmt.query_map([score::SAVED_STREAM], |r| {
                Ok((get_id::<TrackId>(r, 0)?, get_id::<ReleaseId>(r, 1)?, r.get::<_, String>(2)?))
            })?;
            let mut out = HashMap::new();
            for row in rows {
                let (t, r, title) = row?;
                out.entry(t).or_insert((r, title));
            }
            Ok(out)
        })
    }

    /// The lyrics of `track` found once for its recording: when it has none
    /// (or only a "not found"), another track of its recording as long as
    /// it (within a second) gives it its lyrics, the other sources' texts
    /// and the word timing made against the recording. Copies of different
    /// lengths keep their own timing. Returns whether anything came.
    pub fn share_recording_lyrics(&self, track: TrackId) -> Result<bool> {
        let t = track.to_string();
        // Looked up first without the writer: most tracks have their own.
        let twin: Option<String> = self.read(|c| {
            let own: Option<bool> = c
                .prepare_cached(
                    "SELECT synced IS NULL AND plain IS NULL AND instrumental = 0 FROM lyrics WHERE track_id = ?1",
                )?
                .query_row([&t], |r| r.get(0))
                .optional()?;
            if own == Some(false) {
                return Ok(None);
            }
            Ok(c.prepare_cached(
                    "SELECT b.track_id FROM recording_link a
                       JOIN recording_link b ON b.recording = a.recording AND b.track_id != a.track_id
                       JOIN track ta ON ta.id = a.track_id
                       JOIN track tb ON tb.id = b.track_id
                       JOIN lyrics l ON l.track_id = b.track_id
                      WHERE a.track_id = ?1 AND tb.deleted_at IS NULL
                        AND (l.synced IS NOT NULL OR l.plain IS NOT NULL OR l.instrumental = 1)
                        AND ta.duration_ms IS NOT NULL AND tb.duration_ms IS NOT NULL
                        AND abs(ta.duration_ms - tb.duration_ms) <= 1000
                      ORDER BY l.fetched_at DESC, tb.seq
                      LIMIT 1",
            )?
            .query_row([&t], |r| r.get(0))
            .optional()?)
        })?;
        let Some(twin) = twin else { return Ok(false) };
        self.write(|tx| {
            tx.execute(
                "INSERT INTO lyrics(track_id, synced, plain, instrumental, source, fetched_at)
                 SELECT ?1, synced, plain, instrumental, source, fetched_at FROM lyrics WHERE track_id = ?2
                 ON CONFLICT(track_id) DO UPDATE SET synced = excluded.synced, plain = excluded.plain,
                    instrumental = excluded.instrumental, source = excluded.source, fetched_at = excluded.fetched_at",
                params![t, twin],
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO lyrics_text(track_id, source, body, fetched_at)
                 SELECT ?1, source, body, fetched_at FROM lyrics_text WHERE track_id = ?2 AND body IS NOT NULL",
                params![t, twin],
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO lyrics_align(track_id, source, text_hash, fit, timing, offset_ms, covered, body,
                                                    made_by, made_at, saved, fits)
                 SELECT ?1, source, text_hash, fit, timing, offset_ms, covered, body, made_by, made_at, saved, fits
                   FROM lyrics_align WHERE track_id = ?2",
                params![t, twin],
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO lyrics_align_done(track_id, state, detail, made_by, at)
                 SELECT ?1, state, detail, made_by, at FROM lyrics_align_done WHERE track_id = ?2",
                params![t, twin],
            )?;
            Ok(true)
        })
    }
}

/// Every link and every «Разные песни», for the export.
pub(crate) fn read_recordings(c: &Connection) -> Result<(Vec<RecordingLink>, Vec<RecordingApart>)> {
    let mut stmt = c.prepare_cached("SELECT track_id, recording, how, at FROM recording_link ORDER BY recording, track_id")?;
    let links = stmt
        .query_map([], |r| Ok(RecordingLink { track_id: get_id(r, 0)?, recording: r.get(1)?, how: r.get(2)?, at: r.get(3)? }))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut stmt = c.prepare_cached("SELECT track_id, other_track, at FROM recording_apart ORDER BY track_id, other_track")?;
    let apart = stmt
        .query_map([], |r| Ok(RecordingApart { track_id: get_id(r, 0)?, other_track: get_id(r, 1)?, at: r.get(2)? }))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok((links, apart))
}

/// Merges exported links: the «Разные песни» first, then each exported
/// recording's tracks are linked here (the groups of two devices join;
/// what one said apart stays apart). Returns how many links were new.
pub(crate) fn merge_recordings_in(c: &Connection, links: &[RecordingLink], apart: &[RecordingApart], device: &str) -> Result<usize> {
    for p in apart {
        put_apart_in(c, &p.track_id.to_string(), &p.other_track.to_string(), p.at)?;
    }
    let mut groups: HashMap<&str, Vec<&RecordingLink>> = HashMap::new();
    for l in links {
        groups.entry(l.recording.as_str()).or_default().push(l);
    }
    let known = |t: &str| -> Result<bool> {
        Ok(c.prepare_cached("SELECT EXISTS(SELECT 1 FROM track WHERE id = ?1)")?.query_row([t], |r| r.get(0))?)
    };
    let mut n = 0;
    for list in groups.values() {
        let ids: Vec<(String, &RecordingLink)> = list.iter().map(|l| (l.track_id.to_string(), *l)).collect();
        let ids: Vec<(String, &RecordingLink)> = {
            let mut kept = Vec::new();
            for (id, l) in ids {
                if known(&id)? {
                    kept.push((id, l));
                }
            }
            kept
        };
        let Some((first, _)) = ids.first() else { continue };
        for (id, l) in ids.iter().skip(1) {
            if link_in(c, first, id, &l.how, l.at, device)? {
                n += 1;
            }
        }
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use nikgob_core::model::{ArtistCredit, Codec, EventContext, EventType, LikeTarget, Release, Source, SourceKind, Track};

    use super::*;

    fn album(lib: &Library, title: &str) -> ReleaseId {
        lib.upsert_release(&Release::new(title, ArtistCredit::single(String::from("Joe Hisaishi"), None))).unwrap().id
    }

    /// A track of `release` with a file (`file`) and an ISRC.
    fn song(lib: &Library, title: &str, release: Option<ReleaseId>, isrc: Option<&str>, ms: u32, file: bool) -> TrackId {
        let mut t = Track::new(title, ArtistCredit::single(String::from("Joe Hisaishi"), None));
        t.release_id = release;
        t.isrc = isrc.map(str::to_owned);
        t.duration_ms = Some(ms);
        let t = lib.upsert_track(&t).unwrap();
        if file {
            let s = Source::new(t.id, SourceKind::LocalFile, format!("/m/{}/{title}.opus", t.id), Codec::Opus);
            lib.add_source(&s).unwrap();
        }
        t.id
    }

    /// The same ISRC on two albums is one pair; one album's two tracks, or
    /// a pair said to be different songs, are none.
    #[test]
    fn the_same_isrc_on_two_albums_is_a_pair() {
        let lib = Library::open_in_memory().unwrap();
        let (ost, special) = (album(&lib, "OST"), album(&lib, "Special Edition"));
        let a = song(&lib, "Oración", Some(ost), Some("JPA123"), 276_900, true);
        let b = song(&lib, "Oración", Some(special), Some("JPA123"), 277_600, true);
        // One album's two tracks with one ISRC (a tagging slip): no pair.
        song(&lib, "Main Theme", Some(ost), Some("JPA999"), 100_000, true);
        song(&lib, "Main Theme (reprise)", Some(ost), Some("JPA999"), 100_000, true);
        let pairs = lib.recording_id_pairs(None).unwrap();
        assert_eq!(pairs.len(), 1, "{pairs:?}");
        let ids = [pairs[0].0.track_id, pairs[0].1.track_id];
        assert!(ids.contains(&a) && ids.contains(&b));
        assert_eq!(lib.recording_id_pairs(Some(a)).unwrap().len(), 1);
        assert!(lib.link_recording(a, b, "ids").unwrap());
        assert!(lib.recording_id_pairs(None).unwrap().is_empty(), "one recording already");
        assert!(lib.same_recording(a, b).unwrap());
        assert_eq!(lib.recording_twins(a).unwrap(), vec![b]);
        assert!(!lib.link_recording(b, a, "ids").unwrap(), "nothing changes");
        // Said to be different songs: never paired nor linked again.
        assert_eq!(lib.unlink_recording(a).unwrap(), vec![b]);
        assert!(!lib.same_recording(a, b).unwrap());
        assert!(lib.recording_apart(b, a).unwrap());
        assert!(lib.recording_id_pairs(None).unwrap().is_empty());
        assert!(!lib.link_recording(a, b, "audio").unwrap());
    }

    /// One ♡ for the recording: liking either likes both, unliking clears
    /// both, and a link of a liked track likes the other.
    #[test]
    fn a_like_of_one_copy_is_a_like_of_the_recording() {
        let lib = Library::open_in_memory().unwrap();
        let (ost, special) = (album(&lib, "OST"), album(&lib, "Special Edition"));
        let a = song(&lib, "Oración", Some(ost), None, 276_900, true);
        let b = song(&lib, "オラシオン", Some(special), None, 277_600, true);
        let c = song(&lib, "Oración", None, None, 276_900, false);
        lib.like(a).unwrap();
        assert!(lib.link_recording(a, b, "user").unwrap());
        assert!(lib.is_liked(b).unwrap(), "linked while liked: both liked");
        lib.unlike(b).unwrap();
        assert!(!lib.is_liked(a).unwrap() && !lib.is_liked(b).unwrap(), "unlike clears both");
        lib.like(LikeTarget::Track(b)).unwrap();
        assert!(lib.is_liked(a).unwrap());
        // «Любимые» shows the recording once: the copy with a file on the
        // album played more.
        assert_eq!(lib.liked_count().unwrap(), 1);
        let rows = lib.liked_tracks(0, 10).unwrap();
        assert_eq!(rows.len(), 1);
        for _ in 0..3 {
            lib.record_event(b, EventType::Start, None, Some(0), EventContext::Album).unwrap();
        }
        assert_eq!(lib.liked_tracks(0, 10).unwrap()[0].id, b, "the album played more");
        assert_eq!(lib.recording_spares().unwrap().get(&a), Some(&b));
        // Plays of either count for the recording once.
        lib.record_event(a, EventType::Start, None, Some(0), EventContext::Album).unwrap();
        assert_eq!(lib.track_stats(a).unwrap().plays, 4);
        assert_eq!(lib.track_stats(b).unwrap().plays, 4);
        let all = lib.all_track_stats().unwrap();
        assert_eq!(all.len(), 1, "one row for the recording: {all:?}");
        assert_eq!((all[0].0, all[0].1.plays), (b, 4));
        // A third copy without a file joins the recording's like.
        assert!(lib.link_recording(c, a, "ids").unwrap());
        assert!(lib.is_liked(c).unwrap());
        assert_eq!(lib.recording_albums().unwrap().get(&a).map(|x| x.1.as_str()), Some("Special Edition"));
    }

    /// The search shows one row of the recording.
    #[test]
    fn the_search_shows_one_row_of_a_recording() {
        let lib = Library::open_in_memory().unwrap();
        let (ost, special) = (album(&lib, "OST"), album(&lib, "Special Edition"));
        let a = song(&lib, "Oración", Some(ost), None, 276_900, true);
        let b = song(&lib, "Oración", Some(special), None, 277_600, true);
        assert_eq!(lib.search("Oración", 10).unwrap().tracks.len(), 2);
        lib.link_recording(a, b, "audio").unwrap();
        assert_eq!(lib.search("Oración", 10).unwrap().tracks.len(), 1);
    }

    /// A track item of a song the library has on another album is done;
    /// the recording's lyrics are found once when the lengths agree.
    #[test]
    fn a_wish_and_the_lyrics_follow_the_recording() {
        let lib = Library::open_in_memory().unwrap();
        let (ost, special) = (album(&lib, "OST"), album(&lib, "Special Edition"));
        let a = song(&lib, "Oración", Some(ost), Some("JPA123"), 276_900, true);
        let b = song(&lib, "Oración", Some(special), Some("JPA123"), 277_600, false);
        let far = song(&lib, "Oración", None, None, 290_000, false);
        assert!(!lib.recording_has_file(b).unwrap());
        lib.link_recording(a, b, "ids").unwrap();
        lib.link_recording(a, far, "user").unwrap();
        assert!(lib.recording_has_file(b).unwrap());
        assert!(!lib.recording_has_file(a).unwrap(), "only another track's file counts");
        lib.put_lyrics(a, Some("[00:01.00]Oración"), None, false).unwrap();
        assert!(lib.share_recording_lyrics(b).unwrap());
        assert_eq!(lib.lyrics(b).unwrap().unwrap().synced.as_deref(), Some("[00:01.00]Oración"));
        assert!(!lib.share_recording_lyrics(b).unwrap(), "it has its own now");
        assert!(!lib.share_recording_lyrics(far).unwrap(), "13 s longer: its own timing");
    }

    /// The links and the «Разные песни» go through the export.
    #[test]
    fn links_survive_an_export_and_an_import() {
        let lib = Library::open_in_memory().unwrap();
        let (ost, special) = (album(&lib, "OST"), album(&lib, "Special Edition"));
        let a = song(&lib, "Oración", Some(ost), None, 276_900, true);
        let b = song(&lib, "Oración", Some(special), None, 277_600, true);
        let c = song(&lib, "Other", Some(special), None, 100_000, true);
        lib.link_recording(a, b, "audio").unwrap();
        lib.set_recording_apart(a, c).unwrap();
        let (links, apart) = lib.read(read_recordings).unwrap();
        assert_eq!((links.len(), apart.len()), (2, 1));
        let other = Library::open_in_memory().unwrap();
        // The same tracks on another device.
        for t in [a, b, c] {
            let mut track = lib.get_track(t).unwrap().unwrap();
            track.release_id = None;
            other.upsert_track(&track).unwrap();
        }
        let n = other.write(|tx| merge_recordings_in(tx, &links, &apart, "other")).unwrap();
        assert_eq!(n, 1);
        assert!(other.same_recording(a, b).unwrap());
        assert!(other.recording_apart(c, a).unwrap());
    }

    /// Linking a newer edition to a track liked long ago preserves its original
    /// like timestamp so the old song stays at the bottom of «Любимые» instead
    /// of jumping above recently liked tracks.
    #[test]
    fn linking_recording_preserves_old_like_order() {
        let lib = Library::open_in_memory().unwrap();
        let (ost, deluxe) = (album(&lib, "OST"), album(&lib, "Deluxe"));
        let old_track = song(&lib, "Old Favorite", Some(ost), Some("ISRCOLD1"), 200_000, true);
        let recent_track = song(&lib, "New Favorite", Some(ost), Some("ISRCNEW2"), 200_000, true);
        let yt_copy = song(&lib, "Old Favorite", Some(deluxe), Some("ISRCOLD1"), 200_000, true);

        // User liked old_track a year ago, and recent_track yesterday.
        lib.like(old_track).unwrap();
        lib.like(recent_track).unwrap();
        lib.write(|tx| {
            tx.execute(
                "UPDATE likes SET updated_at = 1000000 WHERE target_kind = 'track' AND target_id = ?1",
                [old_track.to_string()],
            )?;
            tx.execute(
                "UPDATE likes SET updated_at = 2000000 WHERE target_kind = 'track' AND target_id = ?1",
                [recent_track.to_string()],
            )?;
            Ok(())
        })
        .unwrap();
        let before: Vec<TrackId> = lib.liked_tracks(0, 10).unwrap().into_iter().map(|t| t.id).collect();
        assert_eq!(before, vec![recent_track, old_track]);

        // Linking the newer edition (which may become recording_canon) must NOT
        // bump the old song above recent_track.
        assert!(lib.link_recording(old_track, yt_copy, "ids").unwrap());
        let after: Vec<TrackId> = lib.liked_tracks(0, 10).unwrap().into_iter().map(|t| t.id).collect();
        assert_eq!(after.len(), 2);
        assert_eq!(after[0], recent_track, "recently liked track stays on top: {after:?}");
    }

    /// Pre-release single (ISRC + real local file + YT ID A + liked) matched
    /// with a newly released album track (`isrc = None` + YT ID B + 476 ms
    /// delta): linked by metadata, like spreads, `recording_local = true`,
    /// `recording_local_source` returns the single's file, and release counts
    /// include it. Un-added album preview stays unpolluted (`in_library = 0`)
    /// while read-only `matching_local_recording` still recognises the single.
    #[test]
    fn prerelease_single_links_to_album_track_by_metadata_without_polluting_preview() {
        use nikgob_core::streaming::{AlbumRef, ArtistRef, RemoteId, Service, StreamTrack};

        let lib = Library::open_in_memory().unwrap();
        let artist = lib.upsert_artist(&nikgob_core::model::Artist::new("nyan.mp3")).unwrap();
        let credit = ArtistCredit::single("nyan.mp3", Some(artist.id));
        let title = "если я буду в средневековье у меня будет огромный меч";

        // Pre-release single: local FLAC + ISRC + YT source A + liked.
        let single_rel = lib.upsert_release(&Release::new(title, credit.clone())).unwrap().id;
        let mut single = Track::new(title, credit.clone());
        single.release_id = Some(single_rel);
        single.isrc = Some("RU1234567890".into());
        single.duration_ms = Some(142_000);
        let single = lib.upsert_track(&single).unwrap();
        let flac = Source::new(single.id, SourceKind::LocalFile, "/music/nyan/sword.flac", Codec::Flac);
        let flac = lib.add_source(&flac).unwrap();
        let yt_a = Source::new(single.id, SourceKind::Youtube, "yt-single-A", Codec::Opus);
        lib.add_source(&yt_a).unwrap();
        lib.set_external_id(EntityKind::Track, &RemoteId::new(Service::Youtube, "yt-single-A"), single.id.0).unwrap();
        lib.like(single.id).unwrap();

        // Stream album track on newly released `digital.castle` (no ISRC, YT ID B, +476 ms).
        let mut st = StreamTrack::new(RemoteId::new(Service::Youtube, "yt-album-B"), title);
        st.artists = vec![ArtistRef::new(None, "nyan.mp3")];
        st.album = Some(AlbumRef::new(Some(RemoteId::new(Service::Youtube, "MPREb_dc")), "digital.castle"));
        st.duration_ms = Some(142_476);
        st.track_no = Some(3);

        // Read-only matching before inserting anything into the library.
        let ro = lib.matching_local_recording(&st).unwrap();
        assert_eq!(ro, Some((single.id, Some(title.to_owned()), true)));

        // Previewing the un-added album creates the track outside the library:
        // must NOT link or spread likes into `in_library = 1`.
        let album_track_id = lib.upsert_stream_track(&st).unwrap();
        let album_rel = lib.get_track(album_track_id).unwrap().unwrap().release_id.unwrap();
        assert_ne!(album_rel, single_rel);
        assert!(!lib.same_recording(single.id, album_track_id).unwrap());
        assert!(!lib.is_liked(album_track_id).unwrap());
        assert!(!lib.get_track_row(album_track_id).unwrap().unwrap().in_library);
        assert_eq!(lib.link_recordings_by_meta().unwrap(), 0, "un-added album stays unpolluted");
        assert!(!lib.is_liked(album_track_id).unwrap());
        // Read-only matching still recognises the single even with a stream row present.
        assert_eq!(
            lib.matching_local_recording(&st).unwrap(),
            Some((single.id, Some(title.to_owned()), true))
        );

        // Once the album is added to the library, eager linking links the pair,
        // spreads the like, and shares the local file.
        lib.add_release_whole(album_rel).unwrap();
        assert!(lib.same_recording(single.id, album_track_id).unwrap());
        assert!(lib.is_liked(album_track_id).unwrap(), "like spread from pre-release single");
        let row = lib.get_track_row(album_track_id).unwrap().unwrap();
        assert!(!row.has_local, "has_local stays own-file only");
        assert!(row.recording_local, "recording_local reflects linked single");
        assert!(row.is_downloaded());
        assert!(!row.is_temporary());
        let shared = lib.recording_local_source(album_track_id).unwrap().unwrap();
        assert_eq!(shared.id, flac.id);
        assert_eq!(shared.locator, "/music/nyan/sword.flac");
        assert_eq!(lib.recording_album(album_track_id).unwrap(), Some((single_rel, title.to_owned())));
        let rel_row = lib.get_release_row(album_rel).unwrap().unwrap();
        assert_eq!(rel_row.local_tracks, 1);
        assert_eq!(rel_row.wanted_local, 1);
        assert_eq!(lib.count_tracks(crate::TrackFilter::LocalOnly).unwrap(), 2);
    }

    /// Strict metadata linking rejects version mismatches (`(Live)`, `(Remix)`,
    /// `(Acoustic)`, `(Instrumental)`, `(TV Size)`), conflicting ISRCs,
    /// YouTube clips, durations past `RECORDING_SLACK_MS`, and `recording_apart`.
    #[test]
    fn metadata_linking_rejects_versions_conflicting_isrc_clips_and_apart() {
        use nikgob_core::streaming::{AlbumRef, ArtistRef, RemoteId, Service, StreamTrack, TrackKind};

        let lib = Library::open_in_memory().unwrap();
        let (r_single, r_album) = (album(&lib, "Single"), album(&lib, "Full Album"));
        let base = song(&lib, "Castle", Some(r_single), Some("ISRC00000001"), 180_000, true);

        let variants = [
            "Castle (Live)",
            "Castle (Remix)",
            "Castle (Acoustic)",
            "Castle (Instrumental)",
            "Castle (TV Size)",
        ];
        let mut rejected = Vec::new();
        for title in variants {
            let id = song(&lib, title, Some(r_album), None, 180_200, false);
            rejected.push((title, id));
        }
        let wrong_isrc = song(&lib, "Castle", Some(r_album), Some("ISRC99999999"), 180_100, false);
        let too_far = song(&lib, "Castle", Some(r_album), None, 185_000, false);

        // YouTube clip on another release must be excluded even with identical title & duration.
        let clips_rel = album(&lib, "Clips");
        let clip_id = song(&lib, "Castle", Some(clips_rel), None, 180_100, false);
        let mut clip_src = Source::new(clip_id, SourceKind::Youtube, "yt-clip-1", Codec::Opus);
        clip_src.quality_score = score::STREAM_YOUTUBE_CLIP;
        lib.add_source(&clip_src).unwrap();
        lib.like(clip_id).unwrap();
        let mut clip_st = StreamTrack::new(RemoteId::new(Service::Youtube, "yt-clip-1"), "Castle");
        clip_st.kind = TrackKind::Video;
        clip_st.artists = vec![ArtistRef::new(None, "Joe Hisaishi")];
        clip_st.album = Some(AlbumRef::new(None, "Clips"));
        clip_st.duration_ms = Some(180_100);
        assert!(lib.matching_local_recording(&clip_st).unwrap().is_none());

        // `recording_apart` pair must stay unlinked even when metadata matches.
        let apart_rel = album(&lib, "Anthology");
        let apart_id = song(&lib, "Castle", Some(apart_rel), None, 180_300, false);
        lib.set_recording_apart(base, apart_id).unwrap();

        assert_eq!(lib.link_recordings_by_meta().unwrap(), 0);
        for (label, id) in rejected {
            assert!(!lib.same_recording(base, id).unwrap(), "{label} must not link");
        }
        assert!(!lib.same_recording(base, wrong_isrc).unwrap(), "conflicting ISRC must not link");
        assert!(!lib.same_recording(base, too_far).unwrap(), "duration delta > 2s must not link");
        assert!(!lib.same_recording(base, clip_id).unwrap(), "YouTube clip must not link");
        assert!(!lib.same_recording(base, apart_id).unwrap(), "recording_apart must not link");
    }
}
