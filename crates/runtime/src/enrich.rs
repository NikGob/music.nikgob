//! Background enrichment from the network: lyrics for tracks that have none,
//! artist photos and readable artist names ([`crate::artist_names`]). All are cached in the library (including "nothing found"
//! markers, so the services are not asked again and again) and both stay off
//! when the app is offline (`ImportService::metadata` is `None`).
//!
//! The network parts are plain async functions over the metadata clients and the
//! library, so tests can run them against a mock server; the `Worker` glue at
//! the bottom only spawns them and applies their results to the view state.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nikgob_core::model::ArtistId;
use nikgob_core::names::is_latin;
use nikgob_core::streaming::{EntityKind, SearchKind, Service, StreamError, StreamService};
use nikgob_library::{Library, ROMAJI, StoredLyrics, TrackRow, now_ms};
use nikgob_metadata::text::{SHARED_TITLES_PROOF, artist_key, titles_shared};
use nikgob_metadata::{ArtistPicture, Deezer, Lrclib, Lyrics, Metadata, MetadataError};
use nikgob_view as v;

use crate::Worker;
use crate::artist_names::After;
use crate::import::Internal;

/// A lyrics lookup that found nothing is repeated after this long.
pub(crate) const LYRICS_RETRY_MS: i64 = 7 * 86_400_000;
/// Same for artist photos.
const PHOTO_RETRY_MS: i64 = 14 * 86_400_000;
const BATCH: u32 = 25;
/// Consecutive network failures after which a background job gives up until the next trigger.
pub(crate) const MAX_FAILURES: u32 = 3;

/// Delays of the background jobs (zero in tests).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Pace {
    /// Before the first request: playback and the first screens go first.
    pub(crate) start: Duration,
    /// Between two tracks / artists.
    pub(crate) between: Duration,
}

impl Pace {
    const LYRICS: Self = Self {
        start: Duration::from_secs(20),
        between: Duration::from_secs(1),
    };
    const PHOTOS: Self = Self {
        start: Duration::ZERO,
        between: Duration::from_millis(800),
    };
}

/// What a photo or names run found, for the worker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Found {
    /// A new photo of the artist.
    Photo(ArtistId),
    /// The artist's readable name, or that it is a role.
    Name(ArtistId),
    /// Roles of voice credits newly marked: the library's artists are
    /// read again.
    Reload,
}

/// Results of the background jobs on their way to the worker.
pub(crate) enum Event {
    Found(Found),
    PhotosDone,
    NamesDone,
    BackfillDone,
    LyricsReady(nikgob_core::model::TrackId, crate::lyrics::TrackLyrics),
    /// A larger cover of this album was found ([`crate::hd_covers`]).
    HdCover(nikgob_core::model::ReleaseId),
    /// Real art was found for poor covers ([`crate::better_covers`]).
    BetterCovers,
}

#[derive(Default)]
pub(crate) struct Enrich {
    photos_running: bool,
    names_running: bool,
    backfill_running: bool,
    /// Artists whose pages were opened: fetched before the rest.
    priority: Arc<Mutex<Vec<(ArtistId, String)>>>,
}

// ------------------------------------------------------------------- lyrics

/// Lyrics that came with the file: a `.lrc` next to it, else the tag. Returns
/// `(synced LRC text, plain text)`.
pub(crate) fn local_lyrics(
    file: &Path,
    tags: Option<&nikgob_import::tags::TagSet>,
) -> Option<(Option<String>, Option<String>)> {
    let lrc = nikgob_import::sanitize::long_path(&file.with_extension("lrc"));
    if let Ok(text) = std::fs::read_to_string(&lrc)
        && !nikgob_metadata::parse_lrc(&text).is_empty()
    {
        return Some((Some(text), None));
    }
    let text = tags?.lyrics.clone().filter(|t| !t.trim().is_empty())?;
    if nikgob_metadata::parse_lrc(&text).is_empty() {
        Some((None, Some(text)))
    } else {
        Some((Some(text), None))
    }
}

/// Asks LRCLIB (with a deadline) and caches the answer, "not found" included.
/// Only a definite answer is cached: lyrics, or LRCLIB saying it has none
/// (which never replaces lyrics stored before).
/// Any error (5xx, 429, network, timeout) is returned and nothing is stored.
pub(crate) async fn fetch_and_store(
    lrclib: &Lrclib,
    lib: &Library,
    row: &TrackRow,
) -> Result<StoredLyrics, MetadataError> {
    // A stream row without a known length carries 0: that is "unknown".
    let duration = row
        .duration_ms
        .filter(|&ms| ms > 0)
        .map(|ms| Duration::from_millis(ms.into()));
    let lookup = tokio::time::timeout(
        crate::lyrics::LOOKUP_TIMEOUT,
        lrclib.find(&row.artist, &row.title, row.album.as_deref(), duration),
    )
    .await
    .unwrap_or_else(|_| Err(MetadataError::Network("timeout".into())));
    let found: Option<Lyrics> = match lookup {
        Ok(found) => found,
        // Only a clean "no such track" (404 / empty search) is a miss; every
        // other failure (5xx, 429, timeouts, bad bodies) is retried later.
        Err(e) => return Err(e),
    };
    let stored = StoredLyrics {
        synced: found
            .as_ref()
            .filter(|l| l.has_synced())
            .and_then(|l| l.synced_lyrics.clone()),
        plain: found
            .as_ref()
            .and_then(|l| l.plain_lyrics.clone())
            .filter(|p| !p.trim().is_empty()),
        instrumental: found.as_ref().is_some_and(|l| l.instrumental),
        fetched_at: now_ms(),
    };
    // A miss never takes the place of lyrics found earlier (a search asked
    // again): they are kept.
    if stored.is_miss() && lib.lyrics(row.id).ok().flatten().is_some_and(|old| !old.is_miss()) {
        return Ok(stored);
    }
    if let Err(e) = lib.put_lyrics(
        row.id,
        stored.synced.as_deref(),
        stored.plain.as_deref(),
        stored.instrumental,
    ) {
        log::warn!("caching lyrics: {e}");
    }
    Ok(stored)
}

/// Fills in the lyrics of every local track that has none, slowly, for as long
/// as there is work, using the same source chain as playback. Its requests
/// give way to the shown song's ([`nikgob_metadata::in_background`]).
pub(crate) async fn backfill_lyrics(
    meta: Metadata,
    lib: Library,
    library_dir: PathBuf,
    pace: Pace,
    tx: crossbeam_channel::Sender<Internal>,
    genius: bool,
) {
    tokio::time::sleep(pace.start).await;
    crate::quiet::free().await;
    let mut failures = 0;
    loop {
        let ids = match lib.tracks_needing_lyrics(now_ms() - LYRICS_RETRY_MS, BATCH) {
            Ok(ids) if !ids.is_empty() => ids,
            Ok(_) => return,
            Err(e) => {
                log::warn!("lyrics backfill: {e}");
                return;
            }
        };
        for id in ids {
            // Yield immediately while the playing/shown track has pending lyrics lookups.
            crate::lyrics::wait_foreground_idle().await;
            let Some(row) = lib.get_track_row(id).ok().flatten() else {
                let _ = lib.put_lyrics(id, None, None, false);
                continue;
            };
            let file = lib
                .active_source(id)
                .ok()
                .flatten()
                .filter(|s| s.kind.is_local())
                .map(|s| resolve(&library_dir, &s.locator));
            // The playing song's lookups go first (`in_background`).
            let tl = nikgob_metadata::in_background(crate::lyrics::fetch_track_lyrics(meta.clone(), lib.clone(), row, file, genius, None)).await;
            if tl.failed {
                failures += 1;
                if failures >= MAX_FAILURES { return }
            } else {
                failures = 0;
            }
            let _ = tx.send(Internal::Enrich(Event::LyricsReady(id, tl)));
            tokio::time::sleep(pace.between).await;
            // Unattended: waits while a game is in front.
            crate::quiet::free().await;
        }
    }
}

fn resolve(root: &Path, locator: &str) -> PathBuf {
    let p = Path::new(locator);
    if p.is_absolute() {
        p.to_owned()
    } else {
        root.join(p)
    }
}

// ------------------------------------------------------------------- photos

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PhotoOutcome {
    Saved(PathBuf),
    /// Deezer has no usable photo; recorded, retried much later.
    NotFound,
    /// Deezer has same-named artists with photos, none proved this one;
    /// recorded, asked again by the next session.
    Unverified,
    /// Deezer could not answer for now (a 404, out of time); recorded,
    /// asked again after a day, then after longer each time in a row.
    Later,
    /// No network or an unexpected answer; nothing recorded, not asked
    /// again in this run.
    Failed,
}

/// When this session's first photo run started: an unverified photo
/// recorded before it is asked again.
fn session_start() -> i64 {
    static START: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    *START.get_or_init(now_ms)
}

/// Photos whose file is gone (a deleted «Artists» folder) are looked up
/// again; not while the folder above theirs is missing too (a drive that
/// is not there now). Returns how many.
fn forget_gone_photos(lib: &Library) -> usize {
    let gone: Vec<ArtistId> = lib
        .artist_photos()
        .unwrap_or_default()
        .into_iter()
        .filter(|(_, p)| {
            let p = Path::new(p);
            p.is_absolute() && !p.exists() && p.parent().and_then(Path::parent).is_some_and(Path::exists)
        })
        .map(|(id, _)| id)
        .collect();
    lib.forget_artist_photos(&gone).unwrap_or_else(|e| {
        log::warn!("forgetting the photos whose files are gone: {e}");
        0
    })
}

pub(crate) fn looks_like_image(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0xFF, 0xD8, 0xFF]) || bytes.starts_with(&[0x89, b'P', b'N', b'G'])
}

/// How many local tracks are tried as anchors before falling back to the name.
const ANCHOR_TRACKS: usize = 3;
/// Local track / album titles handed to the name-search verification.
const VERIFY_TITLES: u32 = 60;

/// How long one name's Deezer lookup may take, and the image download.
#[cfg(not(test))]
const NAME_BUDGET: Duration = Duration::from_secs(40);
#[cfg(not(test))]
const DOWNLOAD_BUDGET: Duration = Duration::from_secs(20);
#[cfg(test)]
const NAME_BUDGET: Duration = Duration::from_secs(2);
#[cfg(test)]
const DOWNLOAD_BUDGET: Duration = Duration::from_secs(2);

/// What Deezer says of an artist's photo, before anything is recorded.
enum Verdict {
    Image(Vec<u8>),
    /// Deezer has no usable photo.
    Missing,
    /// Same-named artists with photos, none proved this one.
    Unverified,
    /// Deezer could not answer for this artist now: a 404 somewhere in the
    /// lookup or the image download with nothing else proved, or out of
    /// time.
    Later,
    /// No network or an unexpected answer.
    Failed,
}

impl Verdict {
    /// Of the answers without a photo, the stronger: a lookup that did not
    /// finish (no answer for now, or failed) is never taken for «no photo»
    /// nor for «not proved», and a failed one wins so that it is asked
    /// again by the next run.
    fn rank(&self) -> u8 {
        match self {
            Verdict::Missing => 0,
            Verdict::Unverified => 1,
            Verdict::Later => 2,
            Verdict::Failed => 3,
            Verdict::Image(_) => 4,
        }
    }
}

/// `best` or `v`, whichever is stronger ([`Verdict::rank`]).
fn sooner(best: Option<Verdict>, v: Verdict) -> Option<Verdict> {
    Some(match best {
        Some(b) if b.rank() >= v.rank() => b,
        _ => v,
    })
}

/// What one name finds on Deezer: a photo's url, or why not.
enum Named {
    Url(String),
    Not(Verdict),
}

/// Maximum distinct name/alias candidates tried per artist for photo lookup.
const MAX_PHOTO_NAMES: usize = 6;
/// Same-named service candidates checked during alias fallback.
const ALIAS_SERVICE_CANDIDATES: usize = 3;

/// Turns a MusicBrainz-style sort name (`"Saso, Ayako"`) into display order
/// (`"Ayako Saso"`), or returns the trimmed name as-is when it has no comma.
fn sort_name_alias(sort: &str) -> Option<String> {
    let sort = sort.trim();
    if sort.is_empty() {
        return None;
    }
    if let Some((last, first)) = sort.split_once(',') {
        let (last, first) = (last.trim(), first.trim());
        if !last.is_empty() && !first.is_empty() && !first.contains(',') {
            return Some(format!("{first} {last}"));
        }
    }
    Some(sort.to_owned())
}

/// Strips common Latin macrons and diacritics (e.g. `"Yōko Hikasa"` → `"Yoko Hikasa"`,
/// `"Håkan Hellström"` → `"Hakan Hellstrom"`, `"MØ"` → `"MO"`)
/// so artist photo lookups on Deezer/YouTube also match plain ASCII artist names.
fn strip_latin_diacritics(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            'ā' | 'á' | 'à' | 'â' | 'ä' | 'ã' | 'å' | 'ą' | 'ă' => 'a',
            'Ā' | 'Á' | 'À' | 'Â' | 'Ä' | 'Ã' | 'Å' | 'Ą' | 'Ă' => 'A',
            'ē' | 'é' | 'è' | 'ê' | 'ë' | 'ę' | 'ě' => 'e',
            'Ē' | 'É' | 'È' | 'Ê' | 'Ë' | 'Ę' | 'Ě' => 'E',
            'ī' | 'í' | 'ì' | 'î' | 'ï' | 'ı' => 'i',
            'Ī' | 'Í' | 'Ì' | 'Î' | 'Ï' | 'İ' => 'I',
            'ō' | 'ó' | 'ò' | 'ô' | 'ö' | 'õ' | 'ø' | 'ő' => 'o',
            'Ō' | 'Ó' | 'Ò' | 'Ô' | 'Ö' | 'Õ' | 'Ø' | 'Ő' => 'O',
            'ū' | 'ú' | 'ù' | 'û' | 'ü' | 'ů' | 'ű' => 'u',
            'Ū' | 'Ú' | 'Ù' | 'Û' | 'Ü' | 'Ů' | 'Ű' => 'U',
            'ñ' | 'ń' | 'ň' => 'n',
            'Ñ' | 'Ń' | 'Ň' => 'N',
            'ç' | 'ć' | 'č' => 'c',
            'Ç' | 'Ć' | 'Č' => 'C',
            'š' | 'ś' => 's',
            'Š' | 'Ś' => 'S',
            'ž' | 'ź' | 'ż' => 'z',
            'Ž' | 'Ź' | 'Ż' => 'Z',
            'ý' | 'ÿ' => 'y',
            'Ý' | 'Ÿ' => 'Y',
            'ł' => 'l',
            'Ł' => 'L',
            'đ' | 'ð' => 'd',
            'Đ' | 'Ð' => 'D',
            'ř' => 'r',
            'Ř' => 'R',
            'ť' => 't',
            'Ť' => 'T',
            'ď' => 'd',
            'Ď' => 'D',
            _ => c,
        })
        .collect()
}

/// The names asked by when looking up an artist's photo: the artist's own
/// and its plain ASCII spelling, its verified Latin name (never a romaji
/// guess), stored aliases, flipped `sort_name`, and swapped two-word Latin
/// variants (`"Ayako Saso"` ↔ `"Saso Ayako"`), deduplicated by spelling:
/// `"Yōko Hikasa"` and `"Yoko Hikasa"` are one name to the library and two
/// to a catalogue.
fn photo_names(lib: &Library, id: ArtistId, name: &str) -> Vec<String> {
    fn push(names: &mut Vec<String>, seen: &mut HashSet<String>, cand: String) {
        if names.len() >= MAX_PHOTO_NAMES {
            return;
        }
        let trimmed = cand.trim();
        if trimmed.is_empty() {
            return;
        }
        // The key keeps the diacritics: the plain spelling of a name is a
        // name of its own to ask for, not a repeat of the first.
        let key = nikgob_core::names::name_key(trimmed);
        if key.is_empty() || !seen.insert(key) {
            return;
        }
        names.push(trimmed.to_owned());
    }
    let mut names = Vec::new();
    let mut seen = HashSet::new();
    push(&mut names, &mut seen, name.to_owned());
    // A name written with diacritics is asked without them too: Deezer and
    // the services spell «Yōko Hikasa» either way.
    let own_plain = strip_latin_diacritics(name);
    push(&mut names, &mut seen, own_plain);
    if let Some(latin) = lib
        .artist_latin(id)
        .ok()
        .flatten()
        .filter(|l| l.source != ROMAJI)
        .and_then(|l| l.name)
    {
        let plain = strip_latin_diacritics(&latin);
        push(&mut names, &mut seen, plain);
        push(&mut names, &mut seen, latin);
    }
    for alias in lib.aliases_of_artist(id).unwrap_or_default() {
        let plain = strip_latin_diacritics(&alias);
        push(&mut names, &mut seen, plain);
        push(&mut names, &mut seen, alias);
    }
    if let Some(sort) = lib
        .get_artist(id)
        .ok()
        .flatten()
        .and_then(|a| sort_name_alias(&a.sort_name))
    {
        let plain = strip_latin_diacritics(&sort);
        push(&mut names, &mut seen, plain);
        push(&mut names, &mut seen, sort);
    }
    let base = names.clone();
    for cand in base {
        if is_latin(&cand) {
            let mut parts = cand.split_whitespace();
            if let (Some(a), Some(b), None) = (parts.next(), parts.next(), parts.next()) {
                push(&mut names, &mut seen, format!("{b} {a}"));
            }
        }
    }
    names
}

/// Collects track titles, album titles, and track aliases of `id` for
/// cross-script verification on Deezer and connected services.
fn artist_known_titles(tracks: &[TrackRow], track_aliases: &[Vec<String>]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut known = Vec::new();
    let mut push = |s: &str| {
        let trimmed = s.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_lowercase()) {
            known.push(trimmed.to_owned());
        }
    };
    for (t, aliases) in tracks.iter().zip(track_aliases) {
        push(&t.title);
        if let Some(al) = &t.album {
            push(al);
        }
        for alias in aliases {
            push(alias);
        }
    }
    known
}

/// Ordered `(title, duration)` anchor pairs for looking up `who`: local tracks
/// first, and when `who` is Latin, tracks/aliases with Latin titles are tried
/// ahead of non-Latin ones so cross-script catalogues match cleanly.
fn anchors_for(who: &str, tracks: &[TrackRow], track_aliases: &[Vec<String>]) -> Vec<(String, Option<Duration>)> {
    let mut ordered: Vec<(usize, &TrackRow)> = tracks.iter().enumerate().filter(|(_, t)| t.has_local).collect();
    ordered.extend(tracks.iter().enumerate().filter(|(_, t)| !t.has_local));
    let mut entries: Vec<(String, Option<Duration>)> = Vec::new();
    let mut seen = HashSet::new();
    let mut push = |title: &str, duration: Option<Duration>| {
        let trimmed = title.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_lowercase()) {
            entries.push((trimmed.to_owned(), duration));
        }
    };
    for (idx, t) in ordered {
        let dur = t.duration_ms.map(|ms| Duration::from_millis(ms.into()));
        push(&t.title, dur);
        for alias in &track_aliases[idx] {
            push(alias, dur);
        }
    }
    if is_latin(who) {
        let (mut latin, mut other): (Vec<_>, Vec<_>) =
            entries.into_iter().partition(|(title, _)| is_latin(title));
        latin.append(&mut other);
        latin
    } else {
        entries
    }
}

/// One name's lookup: an anchor on the artist's own tracks (local ones
/// first), else the name search whose candidates' albums / top tracks must
/// overlap ours. With nothing proved, an anchor that failed makes it
/// [`Verdict::Failed`], a 404 on the way [`Verdict::Later`].
async fn named_lookup(
    deezer: &Deezer,
    anchors: &[(String, Option<Duration>)],
    known: &[String],
    who: &str,
) -> Result<Named, MetadataError> {
    let mut gap = false;
    let mut failed = false;
    for (title, duration) in anchors.iter().take(ANCHOR_TRACKS) {
        match deezer.artist_picture_by_track(who, title, *duration).await {
            Ok(Some(u)) => return Ok(Named::Url(u)),
            Ok(None) => {}
            Err(MetadataError::NotFound) => gap = true,
            // The name search may still prove the artist.
            Err(_) => failed = true,
        }
    }
    let found = deezer.verified_artist_lookup(who, known).await;
    if failed && !matches!(found, Ok(ArtistPicture::Found(_))) {
        return Ok(Named::Not(Verdict::Failed));
    }
    Ok(match found {
        Ok(ArtistPicture::Found(u)) => Named::Url(u),
        Ok(ArtistPicture::Unverified) if !gap => Named::Not(Verdict::Unverified),
        Ok(ArtistPicture::Missing) if !gap => Named::Not(Verdict::Missing),
        Ok(ArtistPicture::Missing | ArtistPicture::Unverified) | Err(MetadataError::NotFound) => {
            Named::Not(Verdict::Later)
        }
        Err(e) => return Err(e),
    })
}

/// Finds the artist on Deezer and downloads its photo; records nothing.
///
/// A photo is only taken from a Deezer artist proved to be this one: the
/// Deezer artist the library has linked it to, one of the artist's own
/// tracks (its `artist.id`), or a name search, the linked one and the
/// searched ones only when their albums / top tracks overlap the local
/// titles. No proof, no photo. When the own name brings no photo, known
/// Latin names and aliases are asked the same way. Each lookup has its own
/// time. Nothing found while one of them did not finish is never «no
/// photo» nor «not proved»: [`Verdict::Later`] after a 404 or out of time,
/// else [`Verdict::Failed`].
async fn deezer_verdict(deezer: &Deezer, lib: &Library, id: ArtistId, name: &str) -> Verdict {
    let tracks = lib.tracks_of_artist(id, 0, VERIFY_TITLES).unwrap_or_default();
    let track_aliases: Vec<Vec<String>> = tracks
        .iter()
        .map(|t| lib.track_aliases(t.id).unwrap_or_default())
        .collect();
    let known = artist_known_titles(&tracks, &track_aliases);
    let linked = lib
        .external_ids(EntityKind::Artist, *id.as_uuid())
        .unwrap_or_default()
        .into_iter()
        .find(|r| r.service == Service::Deezer)
        .and_then(|r| r.id.parse::<u64>().ok());
    let mut url = None;
    let mut best = None;
    if let Some(n) = linked {
        match tokio::time::timeout(NAME_BUDGET, deezer.linked_artist_lookup(n, &known)).await {
            Ok(Ok(ArtistPicture::Found(u))) => url = Some(u),
            Ok(Ok(ArtistPicture::Unverified)) => best = sooner(best, Verdict::Unverified),
            Ok(Ok(ArtistPicture::Missing)) => {}
            Ok(Err(MetadataError::NotFound)) | Err(_) => best = sooner(best, Verdict::Later),
            Ok(Err(e)) => {
                log::debug!("photo of {name}: {e}");
                best = sooner(best, Verdict::Failed);
            }
        }
    }
    for who in &photo_names(lib, id, name) {
        if url.is_some() {
            break;
        }
        let anchors = anchors_for(who, &tracks, &track_aliases);
        match tokio::time::timeout(NAME_BUDGET, named_lookup(deezer, &anchors, &known, who)).await {
            Ok(Ok(Named::Url(u))) => url = Some(u),
            Ok(Ok(Named::Not(v))) => best = sooner(best, v),
            Ok(Err(e)) => {
                log::debug!("photo of {name} as {who}: {e}");
                best = sooner(best, Verdict::Failed);
            }
            Err(_) => best = sooner(best, Verdict::Later),
        }
    }
    let Some(url) = url else {
        return best.unwrap_or(Verdict::Missing);
    };
    match tokio::time::timeout(DOWNLOAD_BUDGET, deezer.download_image(&url)).await {
        Ok(Ok(b)) if looks_like_image(&b) => Verdict::Image(b),
        Ok(Ok(_)) => Verdict::Missing,
        // A picture that is not there now, or slow: no answer.
        Ok(Err(MetadataError::NotFound)) | Err(_) => Verdict::Later,
        Ok(Err(e)) => {
            log::debug!("photo of {name}: {e}");
            Verdict::Failed
        }
    }
}

/// Records a verdict without a photo: a miss of days, an unverified one
/// asked again by the next session, or one asked again later.
fn record_verdict(lib: &Library, id: ArtistId, verdict: &Verdict) -> PhotoOutcome {
    match verdict {
        Verdict::Missing => {
            let _ = lib.set_artist_photo_miss(id);
            PhotoOutcome::NotFound
        }
        Verdict::Unverified => {
            let _ = lib.set_artist_photo_unverified(id);
            PhotoOutcome::Unverified
        }
        Verdict::Later => {
            let _ = lib.set_artist_photo_later(id);
            PhotoOutcome::Later
        }
        Verdict::Image(_) | Verdict::Failed => PhotoOutcome::Failed,
    }
}

/// Deezer's photo of the artist, downloaded into `dir` and recorded (see
/// [`deezer_verdict`]). A photo locked by the user is left alone.
#[cfg(test)]
pub(crate) async fn fetch_artist_photo(
    deezer: &Deezer,
    lib: &Library,
    id: ArtistId,
    name: &str,
    dir: &Path,
) -> PhotoOutcome {
    if lib.artist_photo_locked(id).unwrap_or(false) {
        return PhotoOutcome::NotFound;
    }
    match deezer_verdict(deezer, lib, id, name).await {
        Verdict::Image(bytes) => save_photo(lib, id, name, dir, &bytes, "deezer"),
        v => record_verdict(lib, id, &v),
    }
}

/// Writes the photo `bytes` of `id` into `dir` and records it as from
/// `source`; never for a role (checked again right before) nor over a
/// photo the user chose.
fn save_photo(lib: &Library, id: ArtistId, name: &str, dir: &Path, bytes: &[u8], source: &str) -> PhotoOutcome {
    let role = lib.artist_latin(id).ok().flatten().is_some_and(|r| r.character);
    if role || lib.artist_photo_locked(id).unwrap_or(false) {
        return PhotoOutcome::NotFound;
    }
    let path = dir.join(format!("{id}.jpg"));
    let tmp = path.with_extension("part");
    let saved = std::fs::create_dir_all(dir)
        .and_then(|()| std::fs::write(&tmp, bytes))
        .and_then(|()| std::fs::rename(&tmp, &path));
    if let Err(e) = saved {
        log::warn!("saving the photo of {name}: {e}");
        return PhotoOutcome::Failed;
    }
    if let Err(e) = lib.set_artist_photo_from(id, Some(&path.display().to_string()), source) {
        log::warn!("recording the photo of {name}: {e}");
        return PhotoOutcome::Failed;
    }
    PhotoOutcome::Saved(path)
}

fn service_transient(e: &StreamError) -> bool {
    matches!(
        e,
        StreamError::RateLimited { .. } | StreamError::Network(_) | StreamError::Http { status: 500..=599 }
    )
}

/// Alias-aware fallback over connected services when [`crate::artist_names::photo_after_deezer`]
/// found nothing: checks linked artists whose service name matches a flipped
/// `sort_name` or swapped Latin alias (`"Saso Ayako"` ↔ `"Ayako Saso"`), and
/// searches extra alias candidates (`artist_alias`, `sort_name`, swapped) with
/// strict multi-title verification to prevent namesake collisions.
async fn photo_from_service_aliases(
    after: &After,
    lib: &Library,
    id: ArtistId,
    name: &str,
) -> Option<(Vec<u8>, &'static str)> {
    let meta = after.meta.as_ref()?;
    if after.services.is_empty() {
        return None;
    }
    let all_names = photo_names(lib, id, name);
    let keys: HashSet<String> = all_names
        .iter()
        .map(|n| artist_key(n))
        .filter(|k| !k.is_empty())
        .collect();
    if keys.is_empty() {
        return None;
    }
    let mut base_keys = HashSet::new();
    let base = artist_key(name);
    if !base.is_empty() {
        base_keys.insert(base);
    }
    if let Some(l) = lib
        .artist_latin(id)
        .ok()
        .flatten()
        .filter(|l| l.source != ROMAJI)
        .and_then(|l| l.name)
    {
        let k = artist_key(&l);
        if !k.is_empty() {
            base_keys.insert(k);
        }
    }
    let extra_names: Vec<&str> = all_names
        .iter()
        .map(String::as_str)
        .filter(|n| !base_keys.contains(&artist_key(n)))
        .collect();
    let tracks = lib.tracks_of_artist(id, 0, VERIFY_TITLES).unwrap_or_default();
    let track_aliases: Vec<Vec<String>> = tracks
        .iter()
        .map(|t| lib.track_aliases(t.id).unwrap_or_default())
        .collect();
    let known = artist_known_titles(&tracks, &track_aliases);
    let external = lib.external_ids(EntityKind::Artist, *id.as_uuid()).unwrap_or_default();

    for svc in &after.services {
        let kind = svc.service();
        let key = kind.as_str();
        if !after.gate.open(key) {
            continue;
        }
        let linked = external.iter().find(|r| r.service == kind);
        let url = if let Some(remote) = linked {
            match svc.artist(&remote.id).await {
                Ok(a) => {
                    after.gate.ok(key);
                    if keys.contains(&artist_key(&a.name)) {
                        a.image_url
                    } else {
                        None
                    }
                }
                Err(e) if service_transient(&e) => {
                    after.gate.failed(key);
                    None
                }
                Err(_) => None,
            }
        } else if !extra_names.is_empty() && !known.is_empty() {
            service_alias_search(&**svc, lib, id, &extra_names, &keys, &known, after).await
        } else {
            None
        };
        let Some(url) = url else { continue };
        match meta.web_images.download(&url).await {
            Ok(bytes) if looks_like_image(&bytes) => return Some((bytes, key)),
            Ok(_) => {}
            Err(e) => log::debug!("{kind} alias photo of {name}: {e}"),
        }
    }
    None
}

async fn service_alias_search(
    svc: &dyn StreamService,
    lib: &Library,
    id: ArtistId,
    extra_names: &[&str],
    keys: &HashSet<String>,
    known: &[String],
    after: &After,
) -> Option<String> {
    let key = svc.service().as_str();
    let mut asked = HashSet::new();
    for alias in extra_names {
        let hits = match svc.search_kind(alias, SearchKind::Artists).await {
            Ok(s) => {
                after.gate.ok(key);
                s.artists
            }
            Err(e) if service_transient(&e) => {
                after.gate.failed(key);
                return None;
            }
            Err(_) => continue,
        };
        let matching: Vec<_> = hits
            .into_iter()
            .filter(|h| keys.contains(&artist_key(&h.name)) && asked.insert(h.id.id.clone()))
            .take(ALIAS_SERVICE_CANDIDATES)
            .collect();
        let mut proved = Vec::new();
        for hit in matching {
            let full = match svc.artist(&hit.id.id).await {
                Ok(f) => f,
                Err(e) if service_transient(&e) => {
                    after.gate.failed(key);
                    return None;
                }
                Err(_) => continue,
            };
            let mut theirs: Vec<String> = full.albums.iter().map(|al| al.title.clone()).collect();
            let mut shared = titles_shared(known, &theirs);
            if shared < SHARED_TITLES_PROOF {
                match svc.artist_top(&full.id.id).await {
                    Ok(top) => {
                        theirs.extend(top.into_iter().map(|t| t.title));
                        shared = titles_shared(known, &theirs);
                    }
                    Err(e) if service_transient(&e) => {
                        after.gate.failed(key);
                        return None;
                    }
                    Err(_) => {}
                }
            }
            if shared >= SHARED_TITLES_PROOF {
                proved.push((hit, full));
            }
        }
        if proved.len() > 1 {
            return None;
        }
        if let Some((hit, full)) = proved.pop() {
            let _ = lib.set_external_id(EntityKind::Artist, &hit.id, *id.as_uuid());
            return hit.image_url.or(full.image_url);
        }
    }
    None
}

/// The photo of an artist from every source ([`crate::artist_names`]):
///
/// 1. who it is is settled first: a role gets no lookup at all, and when
///    that cannot be settled now (MusicBrainz busy) nothing is asked or
///    recorded;
/// 2. Deezer;
/// 3. when Deezer has no photo it could prove this artist's: the
///    connected services, then Wikimedia Commons. Deezer's verdict is
///    recorded when none has one; when one of them could not answer for
///    now, the artist is asked again by the next session, not after days,
///    unless Deezer itself did not answer: then it waits its backoff.
pub(crate) async fn fetch_photo(
    deezer: &Deezer,
    after: &After,
    lib: &Library,
    id: ArtistId,
    name: &str,
    dir: &Path,
    found: &impl Fn(Found),
) -> PhotoOutcome {
    if lib.artist_photo_locked(id).unwrap_or(false) {
        return PhotoOutcome::NotFound;
    }
    let known = match crate::artist_names::known(after, lib, id, name, found).await {
        Ok(k) => k,
        Err(_) => return PhotoOutcome::Failed,
    };
    if known.character {
        return PhotoOutcome::NotFound;
    }
    let verdict = match deezer_verdict(deezer, lib, id, name).await {
        Verdict::Image(bytes) => return save_photo(lib, id, name, dir, &bytes, "deezer"),
        Verdict::Failed => return PhotoOutcome::Failed,
        v => v,
    };
    let more = crate::artist_names::photo_after_deezer(after, lib, id, name, &known);
    match tokio::time::timeout(Duration::from_secs(90), more).await {
        Ok(Ok(Some((bytes, source)))) => save_photo(lib, id, name, dir, &bytes, source),
        Ok(Ok(None)) => {
            if let Ok(Some((bytes, source))) =
                tokio::time::timeout(Duration::from_secs(30), photo_from_service_aliases(after, lib, id, name)).await
            {
                return save_photo(lib, id, name, dir, &bytes, source);
            }
            record_verdict(lib, id, &verdict)
        }
        Ok(Err(_)) | Err(_) if matches!(verdict, Verdict::Later) => record_verdict(lib, id, &verdict),
        Ok(Err(_)) | Err(_) => record_verdict(lib, id, &Verdict::Unverified),
    }
}

/// Fetches photos ONLY for artists explicitly pushed into `priority` (e.g.
/// when the user opens an artist page), without launching a library-wide sweep.
#[allow(clippy::too_many_arguments)]
async fn run_priority_photos(
    deezer: &Deezer,
    after: &After,
    lib: &Library,
    dir: &Path,
    unverified_before: i64,
    priority: &Mutex<Vec<(ArtistId, String)>>,
    pace: Pace,
    found: &impl Fn(Found),
) {
    let mut seen: HashSet<ArtistId> = HashSet::new();
    let mut failures = 0;
    let mut tally = PhotoTally::default();
    loop {
        let Some((id, name)) = priority.lock().ok().and_then(|mut p| p.pop()) else {
            break;
        };
        let due = lib
            .artist_photo_due(id, now_ms() - PHOTO_RETRY_MS, unverified_before)
            .unwrap_or(true);
        if !seen.insert(id) || !due {
            continue;
        }
        match fetch_photo(deezer, after, lib, id, &name, dir, found).await {
            PhotoOutcome::Saved(_) => {
                failures = 0;
                tally.saved += 1;
                found(Found::Photo(id));
            }
            PhotoOutcome::NotFound => {
                failures = 0;
                tally.not_found += 1;
            }
            PhotoOutcome::Unverified => {
                failures = 0;
                tally.unverified += 1;
            }
            PhotoOutcome::Later => {
                failures = 0;
                tally.later += 1;
            }
            PhotoOutcome::Failed => {
                failures += 1;
                tally.failed += 1;
                if failures >= MAX_FAILURES {
                    break;
                }
            }
        }
        if priority.lock().ok().is_some_and(|p| !p.is_empty()) {
            tokio::time::sleep(pace.between).await;
        }
    }
    tally.log();
}

/// Fetches photos for artists that have none (artists whose pages were opened
/// first), telling `found` of each new one; an unverified one recorded
/// before `unverified_before` is asked again, a photo whose file is gone
/// too. Says in one log line what the run did.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_photos(
    deezer: Deezer,
    after: After,
    lib: Library,
    dir: PathBuf,
    unverified_before: i64,
    priority: Arc<Mutex<Vec<(ArtistId, String)>>>,
    pace: Pace,
    found: impl Fn(Found),
) {
    tokio::time::sleep(pace.start).await;
    crate::quiet::free().await;
    let mut tally = PhotoTally {
        gone: forget_gone_photos(&lib),
        ..PhotoTally::default()
    };
    let queue = PhotoQueue {
        priority: &priority,
        unverified_before,
        pace,
    };
    photo_batches(&deezer, &after, &lib, &dir, &queue, &found, &mut tally).await;
    tally.log();
}

/// What one photo run did, for its log line.
#[derive(Default)]
struct PhotoTally {
    saved: u32,
    not_found: u32,
    unverified: u32,
    later: u32,
    failed: u32,
    /// Photos whose file was gone, looked up again.
    gone: usize,
}

impl PhotoTally {
    fn log(&self) {
        if self.saved + self.not_found + self.unverified + self.later + self.failed == 0 && self.gone == 0 {
            return;
        }
        let gone = if self.gone > 0 { format!(", {} files gone", self.gone) } else { String::new() };
        log::info!(
            "artist photos: {} saved, {} not found, {} unverified, {} later, {} failed{gone}",
            self.saved,
            self.not_found,
            self.unverified,
            self.later,
            self.failed
        );
    }
}

/// Which artists a photo run takes, in what order and at what pace.
struct PhotoQueue<'a> {
    /// Artists whose pages were opened: first.
    priority: &'a Mutex<Vec<(ArtistId, String)>>,
    unverified_before: i64,
    pace: Pace,
}

/// [`run_photos`]' batches until nothing is due (or the network failed
/// [`MAX_FAILURES`] times in a row). Each artist is asked at most once a
/// run (an opened page's and the queue's alike), and only while it is
/// still due: an artist whose lookup failed is passed and the queue goes on.
async fn photo_batches(
    deezer: &Deezer,
    after: &After,
    lib: &Library,
    dir: &Path,
    q: &PhotoQueue<'_>,
    found: &impl Fn(Found),
    tally: &mut PhotoTally,
) {
    let mut failures = 0;
    let mut seen: HashSet<ArtistId> = HashSet::new();
    loop {
        // The ones asked already that are still due (failed): asked for on
        // top, then left out.
        let limit = BATCH.saturating_add(u32::try_from(seen.len()).unwrap_or(u32::MAX));
        let batch: Vec<(ArtistId, String)> =
            match lib.artists_needing_photo(now_ms() - PHOTO_RETRY_MS, q.unverified_before, limit) {
                Ok(b) => b.into_iter().filter(|(id, _)| !seen.contains(id)).collect(),
                Err(e) => {
                    log::warn!("photo queue: {e}");
                    return;
                }
            };
        let mut queue = batch.into_iter();
        let mut did_any = false;
        loop {
            let urgent = q.priority.lock().ok().and_then(|mut p| p.pop());
            let Some((id, name)) = urgent.or_else(|| queue.next()) else {
                break;
            };
            let due = || lib.artist_photo_due(id, now_ms() - PHOTO_RETRY_MS, q.unverified_before).unwrap_or(true);
            if seen.contains(&id) || !due() {
                continue;
            }
            seen.insert(id);
            did_any = true;
            match fetch_photo(deezer, after, lib, id, &name, dir, found).await {
                PhotoOutcome::Saved(_) => {
                    failures = 0;
                    tally.saved += 1;
                    found(Found::Photo(id));
                }
                PhotoOutcome::NotFound => {
                    failures = 0;
                    tally.not_found += 1;
                }
                PhotoOutcome::Unverified => {
                    failures = 0;
                    tally.unverified += 1;
                }
                PhotoOutcome::Later => {
                    failures = 0;
                    tally.later += 1;
                }
                PhotoOutcome::Failed => {
                    failures += 1;
                    tally.failed += 1;
                    if failures >= MAX_FAILURES {
                        return;
                    }
                }
            }
            tokio::time::sleep(q.pace.between).await;
            // Unattended: waits while a game is in front.
            crate::quiet::free().await;
        }
        if !did_any {
            return;
        }
    }
}

/// Marks the roles of the voice credits ([`Library::mark_voice_roles`]):
/// they get no photo lookups. Returns how many were new.
fn mark_roles(lib: &Library, found: &dyn Fn(Found)) -> usize {
    let roles = lib.mark_voice_roles().unwrap_or_else(|e| {
        log::warn!("marking the roles of voice credits: {e}");
        0
    });
    if roles > 0 {
        found(Found::Reload);
    }
    roles
}

// ------------------------------------------------------------------- worker

/// Suspend a long library pass at its next await when playback needs the
/// link or the user pauses enrichment. Keep the queue and resume in place.
pub(crate) async fn run_when_ready<F: std::future::Future>(
    mut ready: tokio::sync::watch::Receiver<bool>,
    work: F,
) {
    use futures_util::future::{Either, select};

    let mut work = std::pin::pin!(nikgob_metadata::in_background(work));
    loop {
        let allowed = *ready.borrow_and_update();
        if allowed {
            let changed = std::pin::pin!(ready.changed());
            match select(changed, work.as_mut()).await {
                Either::Left((Ok(()), _)) => continue,
                Either::Left((Err(_), _)) | Either::Right(_) => return,
            }
        }
        if ready.changed().await.is_err() {
            return;
        }
    }
}

impl Worker {
    /// Starts the background jobs that make sense right now (idempotent).
    /// Mobile (`stream_only_downloads`) disables library-wide sweeps and relies
    /// on on-demand foreground lookups and Mesh sync.
    pub(crate) fn start_enrich(&mut self) {
        if self.stream_only_downloads || self.effective_offline() || !self.allow_bg_enrichment() {
            return;
        }
        self.kick_lyrics_backfill();
        self.kick_photos(None);
        self.kick_better_covers(None);
    }

    pub(crate) fn kick_lyrics_backfill(&mut self) {
        if self.stream_only_downloads || self.effective_offline() || !self.allow_bg_enrichment() {
            return;
        }
        let lib = self.lib.clone();
        let Some(svc) = &mut self.import else { return };
        let Some(meta) = svc.metadata() else { return };
        if !svc.config().fetch_lyrics || svc.enrich.backfill_running {
            return;
        }
        svc.enrich.backfill_running = true;
        let dir = svc.config().library_dir.clone();
        let tx = svc.internal();
        let genius = self.state.read().prefs.lyrics_genius;
        let ready = self.enrichment_ready.subscribe();
        let gate = Arc::clone(&self.enrich_gate);
        let start = self.streaming.schedule.jittered(Pace::LYRICS.start);
        let pace = Pace { start: Duration::ZERO, ..Pace::LYRICS };
        svc.spawn(async move {
            run_when_ready(ready, async {
                tokio::time::sleep(start).await;
                if let Ok(_permit) = gate.acquire_owned().await {
                    backfill_lyrics(meta, lib, dir, pace, tx.clone(), genius).await;
                }
            })
            .await;
            let _ = tx.send(Internal::Enrich(Event::BackfillDone));
        });
    }

    /// Looks for artist photos in the background, then for the readable
    /// names of the artists that need one ([`crate::artist_names`]); `first`
    /// (an artist page that was just opened) goes ahead of the photo queue.
    pub(crate) fn kick_photos(&mut self, first: Option<ArtistId>) {
        if self.effective_offline() || !self.allow_bg_enrichment() {
            return;
        }
        if self.stream_only_downloads && first.is_none() {
            return;
        }
        let priority_only = self.stream_only_downloads;
        let lib = self.lib.clone();
        // The connected services are photo sources after Deezer.
        let services: Vec<Arc<dyn nikgob_core::streaming::StreamService>> =
            [nikgob_core::streaming::Service::Youtube, nikgob_core::streaming::Service::Spotify]
                .into_iter()
                .filter_map(|k| self.service(k))
                .collect();
        let session = session_start();
        let first = first.and_then(|id| {
            let due = lib.artist_photo_due(id, now_ms() - PHOTO_RETRY_MS, session).ok()?;
            let artist = lib.get_artist(id).ok().flatten().filter(|a| due && !nikgob_core::names::is_various_artists(&a.name))?;
            Some((id, artist.name))
        });
        if priority_only && first.is_none() {
            return;
        }
        let Some(svc) = &mut self.import else { return };
        let Some(meta) = svc.metadata() else { return };
        if !svc.config().fetch_cover_online {
            return;
        }
        if let Some(first) = first
            && let Ok(mut p) = svc.enrich.priority.lock()
            && !p.iter().any(|(id, _)| *id == first.0)
        {
            p.push(first);
        }
        let tx = svc.internal();
        let found_tx = tx.clone();
        let found = move |f: Found| {
            let _ = found_tx.send(Internal::Enrich(Event::Found(f)));
        };
        // The roles of voice credits are marked by whichever run starts
        // first ([`mark_roles`]). Mobile skips library-wide name sweeps.
        if !priority_only && !svc.enrich.names_running {
            svc.enrich.names_running = true;
            let (meta, services, lib, tx, found) = (meta.clone(), services.clone(), lib.clone(), tx.clone(), found.clone());
            let ready = self.enrichment_ready.subscribe();
            let gate = Arc::clone(&self.enrich_gate);
            let start = self.streaming.schedule.jittered(Duration::from_secs(45));
            svc.spawn(async move {
                run_when_ready(ready, async {
                    tokio::time::sleep(start).await;
                    if let Ok(_permit) = gate.acquire_owned().await {
                        let roles = mark_roles(&lib, &found);
                        crate::artist_names::run_names(meta, services, lib, Pace::PHOTOS, roles, &found).await;
                    }
                })
                .await;
                let _ = tx.send(Internal::Enrich(Event::NamesDone));
            });
        }
        if svc.enrich.photos_running {
            return;
        }
        svc.enrich.photos_running = true;
        let cfg = svc.config();
        let dir = cfg
            .downloads_dir
            .parent()
            .unwrap_or(&cfg.library_dir)
            .join("Artists");
        let priority = svc.enrich.priority.clone();
        let ready = self.enrichment_ready.subscribe();
        let gate = Arc::clone(&self.enrich_gate);
        let start = self.streaming.schedule.jittered(Duration::from_secs(10));
        let pace = Pace { start: Duration::ZERO, ..Pace::PHOTOS };
        svc.spawn(async move {
            run_when_ready(ready, async {
                let deezer = meta.deezer.clone();
                let after = After { meta: Some(meta), services, gate: Arc::default() };
                if priority_only {
                    run_priority_photos(&deezer, &after, &lib, &dir, session, &priority, pace, &found).await;
                    return;
                }
                // Serve any explicitly opened artist page immediately without waiting
                // for another library sweep to release `enrich_gate`.
                if priority.lock().ok().is_some_and(|p| !p.is_empty()) {
                    run_priority_photos(&deezer, &after, &lib, &dir, session, &priority, pace, &found).await;
                }
                tokio::time::sleep(start).await;
                if let Ok(_permit) = gate.acquire_owned().await {
                    mark_roles(&lib, &found);
                    run_photos(deezer, after, lib, dir, session, priority, pace, &found).await;
                }
            })
            .await;
            let _ = tx.send(Internal::Enrich(Event::PhotosDone));
        });
    }

    /// A new photo or readable name of `id`: its cards everywhere show it.
    fn artist_card_changed(&mut self, id: ArtistId) {
        self.res.invalidate_photos();
        let image = self.res.photo(id);
        let name = self.lib.get_artist(id).ok().flatten().map(|a| a.name).unwrap_or_default();
        let (latin, character) = self.res.latin_name(id, &name);
        self.publish(|s| {
            let fix = |a: &mut v::ArtistCard| {
                if a.id == id {
                    // A role shows no automatic photo.
                    if image.is_some() || character {
                        a.image = image.clone();
                    }
                    a.latin = latin.clone();
                    a.character = character;
                }
            };
            s.library.artists.iter_mut().for_each(fix);
            s.search.artists.iter_mut().for_each(fix);
            if let Some(a) = s.artist.as_mut() {
                fix(&mut a.card);
            }
        });
        // Kept for a home page on its way too.
        self.patch_home(move |home| {
            let fix = |a: &mut v::ArtistCard| {
                if a.id == id {
                    // A role shows no automatic photo.
                    if image.is_some() || character {
                        a.image = image.clone();
                    }
                    a.latin = latin.clone();
                    a.character = character;
                }
            };
            home.artist_mixes.iter_mut().for_each(fix);
            for sc in &mut home.shortcuts {
                if let v::Shortcut::Artist(a) = sc {
                    fix(a);
                }
            }
        });
    }

    pub(crate) fn enrich_event(&mut self, ev: Event) {
        match ev {
            Event::Found(Found::Photo(id)) => self.artist_card_changed(id),
            Event::Found(Found::Name(id)) => {
                self.artist_card_changed(id);
                if self.lib.artist_photo(id).ok().flatten().is_none()
                    && self
                        .lib
                        .artist_photo_due(id, now_ms() - PHOTO_RETRY_MS, session_start())
                        .unwrap_or(false)
                {
                    self.kick_photos(Some(id));
                }
            }
            Event::Found(Found::Reload) => {
                self.res.invalidate_photos();
                self.home_input_changed();
                self.load_library();
            }
            Event::PhotosDone => {
                let has_priority = if let Some(svc) = &mut self.import {
                    svc.enrich.photos_running = false;
                    svc.enrich.priority.lock().ok().is_some_and(|p| !p.is_empty())
                } else {
                    false
                };
                if has_priority {
                    self.kick_photos(None);
                }
            }
            Event::NamesDone => {
                if let Some(svc) = &mut self.import {
                    svc.enrich.names_running = false;
                }
            }
            Event::LyricsReady(track, tl) => self.lyrics_backfilled(track, tl),
            Event::HdCover(id) => self.hd_cover_found(id),
            Event::BetterCovers => self.better_covers_found(),
            Event::BackfillDone => {
                if let Some(svc) = &mut self.import {
                    svc.enrich.backfill_running = false;
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "enrich_tests.rs"]
mod tests;
