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

impl Worker {
    /// Starts the background jobs that make sense right now (idempotent).
    pub(crate) fn start_enrich(&mut self) {
        if self.effective_offline() {
            return;
        }
        self.kick_lyrics_backfill();
        self.kick_photos(None);
        self.kick_better_covers(None);
    }

    pub(crate) fn kick_lyrics_backfill(&mut self) {
        if self.effective_offline() {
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
        svc.spawn(async move {
            backfill_lyrics(meta, lib, dir, Pace::LYRICS, tx.clone(), genius).await;
            let _ = tx.send(Internal::Enrich(Event::BackfillDone));
        });
    }

    /// Looks for artist photos in the background, then for the readable
    /// names of the artists that need one ([`crate::artist_names`]); `first`
    /// (an artist page that was just opened) goes ahead of the photo queue.
    pub(crate) fn kick_photos(&mut self, first: Option<ArtistId>) {
        if self.effective_offline() {
            return;
        }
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
        // first ([`mark_roles`]).
        if !svc.enrich.names_running {
            svc.enrich.names_running = true;
            let (meta, services, lib, tx, found) = (meta.clone(), services.clone(), lib.clone(), tx.clone(), found.clone());
            svc.spawn(async move {
                let roles = mark_roles(&lib, &found);
                crate::artist_names::run_names(meta, services, lib, Pace::PHOTOS, roles, &found).await;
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
        svc.spawn(async move {
            mark_roles(&lib, &found);
            let deezer = meta.deezer.clone();
            let after = After { meta: Some(meta), services, gate: Arc::default() };
            run_photos(deezer, after, lib, dir, session, priority, Pace::PHOTOS, &found).await;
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
                if let Some(svc) = &mut self.import {
                    svc.enrich.photos_running = false;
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
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use nikgob_core::model::{Artist, ArtistCredit, Codec, Source, SourceKind, Track};
    use nikgob_metadata::{Http, MetadataConfig, RateLimits, RetryPolicy};
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    const NO_WAIT: Pace = Pace {
        start: Duration::ZERO,
        between: Duration::ZERO,
    };

    fn http() -> Http {
        Http::new(&MetadataConfig::new("tests@example.invalid"))
            .unwrap()
            .with_rate_limits(RateLimits::unlimited())
            .with_retry_policy(RetryPolicy {
                max_attempts: 1,
                base_delay: Duration::from_millis(1),
                max_delay: Duration::from_millis(1),
            })
    }

    async fn metadata(server: &MockServer) -> Metadata {
        let mut meta = Metadata::new(&MetadataConfig::new("tests@example.invalid")).unwrap();
        meta.lrclib = Lrclib::with_base_url(http(), &server.uri()).unwrap();
        meta.lyricsplus = nikgob_metadata::LyricsPlus::with_base_url(http(), &server.uri()).unwrap();
        meta.lrcred = nikgob_metadata::LrcRed::with_base_url(http(), &server.uri()).unwrap();
        meta.deezer = Deezer::with_base_url(http(), &server.uri()).unwrap();
        meta.betterlyrics = nikgob_metadata::BetterLyrics::with_base_urls(http(), &server.uri(), &server.uri()).unwrap();
        Mock::given(path("/search/track")).respond_with(json(r#"{"data":[]}"#)).mount(server).await;
        meta
    }

    fn json(body: &str) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_raw(body.as_bytes().to_vec(), "application/json")
    }

    fn library_track(lib: &Library, artist: &str, title: &str) -> (Artist, Track) {
        let a = lib.upsert_artist(&Artist::new(artist)).unwrap();
        let mut t = Track::new(title, ArtistCredit::single(artist, Some(a.id)));
        t.duration_ms = Some(285_000);
        let t = lib.upsert_track(&t).unwrap();
        lib.add_source(
            &Source::new(t.id, SourceKind::LocalFile, format!("/nonexistent/{title}.flac"), Codec::Flac)
                .with_quality(false),
        )
        .unwrap();
        (a, t)
    }

    const LRC_HIT: &str = r#"{"id": 1, "trackName": "Группа крови", "artistName": "Кино",
        "duration": 285, "instrumental": false, "plainLyrics": "Тёплое место",
        "syncedLyrics": "[00:12.00]Тёплое место"}"#;

    #[tokio::test]
    async fn lyrics_are_fetched_cached_and_misses_are_remembered() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/get"))
            .and(query_param("track_name", "Группа крови"))
            .respond_with(json(LRC_HIT))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/get"))
            .respond_with(ResponseTemplate::new(404).set_body_raw(r#"{"code":404}"#, "application/json"))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/search"))
            .respond_with(json("[]"))
            .mount(&server)
            .await;
        let lrclib = Lrclib::with_base_url(http(), &server.uri()).unwrap();
        let lib = Library::open_in_memory().unwrap();
        let (_, hit) = library_track(&lib, "Кино", "Группа крови");
        let (_, miss) = library_track(&lib, "Кино", "Нет такой песни");

        let row = lib.get_track_row(hit.id).unwrap().unwrap();
        let st = fetch_and_store(&lrclib, &lib, &row).await.unwrap();
        assert_eq!(st.synced.as_deref(), Some("[00:12.00]Тёплое место"));
        assert_eq!(lib.lyrics(hit.id).unwrap().unwrap().plain.as_deref(), Some("Тёплое место"));

        let row = lib.get_track_row(miss.id).unwrap().unwrap();
        let st = fetch_and_store(&lrclib, &lib, &row).await.unwrap();
        assert!(st.is_miss());
        assert!(lib.lyrics(miss.id).unwrap().unwrap().is_miss());

        // Lyrics stored earlier stay when LRCLIB has none now (asked again).
        lib.put_lyrics(miss.id, Some("[00:01.00]Было"), None, false).unwrap();
        assert!(fetch_and_store(&lrclib, &lib, &row).await.unwrap().is_miss());
        assert_eq!(lib.lyrics(miss.id).unwrap().unwrap().synced.as_deref(), Some("[00:01.00]Было"));
    }

    #[tokio::test]
    async fn server_errors_are_not_cached_as_misses_and_stop_the_backfill() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(502).set_body_raw("bad gateway", "text/plain"))
            .mount(&server)
            .await;
        let lrclib = Lrclib::with_base_url(http(), &server.uri()).unwrap();
        let lib = Library::open_in_memory().unwrap();
        let tracks: Vec<_> = (0..6)
            .map(|i| library_track(&lib, "Кино", &format!("Песня {i}")).1)
            .collect();
        let row = lib.get_track_row(tracks[0].id).unwrap().unwrap();
        assert!(fetch_and_store(&lrclib, &lib, &row).await.is_err());

        backfill_lyrics(metadata(&server).await, lib.clone(), PathBuf::from("/nonexistent"), NO_WAIT, crossbeam_channel::unbounded().0, false).await;
        for t in &tracks {
            assert!(lib.lyrics(t.id).unwrap().is_none(), "outage must not leave misses");
        }
        // Gave up after a few consecutive failures instead of hammering every track.
        let requests = server.received_requests().await.unwrap().len();
        assert!(requests < tracks.len() * 3, "{requests} requests");
    }

    #[tokio::test]
    async fn network_failure_is_not_cached() {
        let lib = Library::open_in_memory().unwrap();
        let (_, t) = library_track(&lib, "Кино", "Группа крови");
        // Nothing listens on this port.
        let lrclib = Lrclib::with_base_url(http(), "http://127.0.0.1:9/").unwrap();
        let row = lib.get_track_row(t.id).unwrap().unwrap();
        assert!(fetch_and_store(&lrclib, &lib, &row).await.is_err());
        assert!(lib.lyrics(t.id).unwrap().is_none());
    }

    #[tokio::test]
    async fn backfill_covers_every_track_once_and_stops() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/get"))
            .and(query_param("track_name", "Группа крови"))
            .respond_with(json(LRC_HIT))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/get"))
            .respond_with(ResponseTemplate::new(404).set_body_raw(r#"{"code":404}"#, "application/json"))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/search"))
            .respond_with(json("[]"))
            .mount(&server)
            .await;
        let lib = Library::open_in_memory().unwrap();
        let (_, a) = library_track(&lib, "Кино", "Группа крови");
        let (_, b) = library_track(&lib, "Кино", "Нет такой песни");

        backfill_lyrics(metadata(&server).await, lib.clone(), PathBuf::from("/nonexistent"), NO_WAIT, crossbeam_channel::unbounded().0, false).await;
        assert!(!lib.lyrics(a.id).unwrap().unwrap().is_miss());
        assert!(lib.lyrics(b.id).unwrap().unwrap().is_miss());
        assert!(lib.tracks_needing_lyrics(now_ms() - LYRICS_RETRY_MS, 10).unwrap().is_empty());
    }

    #[tokio::test]
    async fn photos_are_downloaded_once_and_misses_recorded() {
        let server = MockServer::start().await;
        let body = |name: &str, pic: &str| {
            format!(
                r#"{{"data": [{{"id": 1, "name": "{name}", "nb_fan": 10, "picture_xl": "{}/img/{pic}.jpg"}}]}}"#,
                server.uri()
            )
        };
        Mock::given(method("GET"))
            .and(path("/search/artist"))
            .and(query_param("q", "Кино"))
            .respond_with(json(&body("Кино", "kino")))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/search/track"))
            .respond_with(json(r#"{"data": []}"#))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/search/artist"))
            .respond_with(json(r#"{"data": []}"#))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/artist/1/albums"))
            .respond_with(json(r#"{"data": [{"id": 5, "title": "Группа крови"}]}"#))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/artist/1/top"))
            .respond_with(json(r#"{"data": []}"#))
            .mount(&server)
            .await;
        let jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 1, 2, 3];
        Mock::given(method("GET"))
            .and(path("/img/kino.jpg"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(jpeg.clone(), "image/jpeg"))
            .expect(1)
            .mount(&server)
            .await;
        let deezer = Deezer::with_base_url(http(), &server.uri()).unwrap();
        let lib = Library::open_in_memory().unwrap();
        let (kino, _) = library_track(&lib, "Кино", "Группа крови");
        let (nobody, _) = library_track(&lib, "Никто Неизвестный", "x");
        let dir = tempfile::tempdir().unwrap();

        let saved = Arc::new(AtomicUsize::new(0));
        let counter = saved.clone();
        run_photos(
            deezer.clone(),
            After::default(),
            lib.clone(),
            dir.path().to_owned(),
            now_ms(),
            Arc::default(),
            NO_WAIT,
            move |_| {
                counter.fetch_add(1, Ordering::SeqCst);
            },
        )
        .await;

        assert_eq!(saved.load(Ordering::SeqCst), 1);
        let stored = lib.artist_photo(kino.id).unwrap().expect("photo path");
        assert_eq!(std::fs::read(&stored).unwrap(), jpeg);
        assert!(stored.starts_with(&dir.path().display().to_string()));
        assert_eq!(lib.artist_photo(nobody.id).unwrap(), None);
        assert!(lib.artist_photo_lookup(nobody.id).unwrap().is_some(), "miss is recorded");

        // A second pass has nothing to do (the mock expects a single download).
        run_photos(deezer, After::default(), lib.clone(), dir.path().to_owned(), now_ms() + 1, Arc::default(), NO_WAIT, |_| {
            panic!("no new photos expected")
        })
        .await;

        // A photo whose file is gone is looked up again.
        std::fs::remove_file(&stored).unwrap();
        assert_eq!(forget_gone_photos(&lib), 1);
        assert_eq!(lib.artist_photo(kino.id).unwrap(), None);
        assert!(lib.artist_photo_due(kino.id, now_ms() - PHOTO_RETRY_MS, 0).unwrap());
    }

    #[tokio::test]
    async fn placeholder_images_and_html_are_not_saved() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/search/artist"))
            .respond_with(json(&format!(
                r#"{{"data": [{{"id": 1, "name": "Кино", "picture_xl": "{}/img/x.jpg"}}]}}"#,
                server.uri()
            )))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/img/x.jpg"))
            .respond_with(ResponseTemplate::new(200).set_body_raw("<html>oops</html>", "text/html"))
            .mount(&server)
            .await;
        for tail in ["albums", "top"] {
            Mock::given(method("GET"))
                .and(path(format!("/artist/1/{tail}")))
                .respond_with(json(r#"{"data": [{"id": 5, "title": "Группа крови"}]}"#))
                .mount(&server)
                .await;
        }
        let deezer = Deezer::with_base_url(http(), &server.uri()).unwrap();
        let lib = Library::open_in_memory().unwrap();
        let (kino, _) = library_track(&lib, "Кино", "Группа крови");
        let dir = tempfile::tempdir().unwrap();
        let out = fetch_artist_photo(&deezer, &lib, kino.id, "Кино", dir.path()).await;
        assert_eq!(out, PhotoOutcome::NotFound);
        assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());
    }

    /// Two artists share a name; the photo must come from the one who recorded
    /// the local track, or from nobody.
    #[tokio::test]
    async fn namesakes_get_the_photo_of_the_track_anchored_artist_or_none() {
        let server = MockServer::start().await;
        let jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 9];
        Mock::given(method("GET"))
            .and(path("/search/track"))
            .respond_with(json(
                r#"{"data": [{"id": 1, "title": "Hollow Knight", "duration": 285,
                    "artist": {"id": 77, "name": "Christopher Larkin"}}]}"#,
            ))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/artist/77"))
            .respond_with(json(&format!(
                r#"{{"id": 77, "name": "Christopher Larkin", "picture_xl": "{}/img/composer.jpg"}}"#,
                server.uri()
            )))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/img/composer.jpg"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(jpeg.clone(), "image/jpeg"))
            .mount(&server)
            .await;
        // The name search would find a namesake with unrelated records.
        Mock::given(method("GET"))
            .and(path("/search/artist"))
            .respond_with(json(&format!(
                r#"{{"data": [{{"id": 5, "name": "Christopher Larkin", "nb_fan": 99,
                    "picture_xl": "{}/img/actor.jpg"}}]}}"#,
                server.uri()
            )))
            .mount(&server)
            .await;
        for tail in ["albums", "top"] {
            Mock::given(method("GET"))
                .and(path(format!("/artist/5/{tail}")))
                .respond_with(json(r#"{"data": [{"id": 1, "title": "Unrelated"}]}"#))
                .mount(&server)
                .await;
        }
        let deezer = Deezer::with_base_url(http(), &server.uri()).unwrap();
        let lib = Library::open_in_memory().unwrap();
        let (larkin, _) = library_track(&lib, "Christopher Larkin", "Hollow Knight");
        let dir = tempfile::tempdir().unwrap();
        let out = fetch_artist_photo(&deezer, &lib, larkin.id, "Christopher Larkin", dir.path()).await;
        let PhotoOutcome::Saved(saved) = out else { panic!("{out:?}") };
        assert_eq!(std::fs::read(saved).unwrap(), jpeg);

        // Without an anchor (track unknown to Deezer) the namesake is rejected.
        server.reset().await;
        Mock::given(method("GET"))
            .and(path("/search/track"))
            .respond_with(json(r#"{"data": []}"#))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/search/artist"))
            .respond_with(json(&format!(
                r#"{{"data": [{{"id": 5, "name": "Christopher Larkin",
                    "picture_xl": "{}/img/actor.jpg"}}]}}"#,
                server.uri()
            )))
            .mount(&server)
            .await;
        for tail in ["albums", "top"] {
            Mock::given(method("GET"))
                .and(path(format!("/artist/5/{tail}")))
                .respond_with(json(r#"{"data": [{"id": 1, "title": "Unrelated"}]}"#))
                .mount(&server)
                .await;
        }
        let dir2 = tempfile::tempdir().unwrap();
        let (fresh, _) = library_track(&lib, "Another Larkin", "Some Local Rip 2");
        let out = fetch_artist_photo(&deezer, &lib, fresh.id, "Christopher Larkin", dir2.path()).await;
        // Not «Deezer has no photo»: asked again by the next session.
        assert_eq!(out, PhotoOutcome::Unverified);
        assert_eq!(lib.artist_photo(fresh.id).unwrap(), None);
        let retry = now_ms() - PHOTO_RETRY_MS;
        assert!(!lib.artist_photo_due(fresh.id, retry, now_ms() - 60_000).unwrap(), "not again this session");
        assert!(lib.artist_photo_due(fresh.id, retry, now_ms() + 1).unwrap(), "again the next one");
    }

    /// Deezer has no photo of a seiyuu: her MusicBrainz artist (the id her
    /// files carry) links a Wikidata item whose Commons picture is hers,
    /// and her English alias becomes the name shown beside her own.
    #[tokio::test]
    async fn a_photo_deezer_lacks_comes_from_wikimedia_through_musicbrainz() {
        const MBID: &str = "0b2f0b5a-0000-4000-8000-000000000001";
        let server = MockServer::start().await;
        for p in ["/search", "/search/track", "/search/artist"] {
            Mock::given(method("GET")).and(path(p)).respond_with(json(r#"{"data": []}"#)).mount(&server).await;
        }
        Mock::given(method("GET"))
            .and(path(format!("/artist/{MBID}")))
            .respond_with(json(&format!(
                r#"{{"id": "{MBID}", "name": "佐宗綾子", "sort-name": "Saso, Ayako", "type": "Person",
                    "aliases": [{{"name": "Ayako Saso", "locale": "en", "type": "Artist name", "primary": true}}],
                    "relations": [{{"type": "wikidata", "url": {{"resource": "https://www.wikidata.org/wiki/Q11"}}}}]}}"#
            )))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/w/api.php"))
            .respond_with(json(&format!(
                r#"{{"entities": {{"Q11": {{"labels": {{"en": {{"value": "Ayako Saso"}}}},
                    "claims": {{"P18": [{{"mainsnak": {{"datavalue": {{"value": "Saso.jpg"}}}}}}],
                                "P434": [{{"mainsnak": {{"datavalue": {{"value": "{MBID}"}}}}}}]}}}}}}}}"#
            )))
            .mount(&server)
            .await;
        let jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 7];
        Mock::given(method("GET"))
            .and(path("/wiki/Special:FilePath/Saso.jpg"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(jpeg.clone(), "image/jpeg"))
            .mount(&server)
            .await;
        let mut meta = Metadata::new(&MetadataConfig::new("tests@example.invalid")).unwrap();
        meta.deezer = Deezer::with_base_url(http(), &server.uri()).unwrap();
        meta.musicbrainz = nikgob_metadata::MusicBrainz::with_base_url(http(), &server.uri()).unwrap();
        meta.wikidata =
            nikgob_metadata::Wikidata::with_base_urls(http(), &format!("{}/w/", server.uri()), &format!("{}/wiki/", server.uri()))
                .unwrap();
        let lib = Library::open_in_memory().unwrap();
        let mut saso = Artist::new("佐宗綾子");
        saso.mbid = Some(MBID.into());
        let saso = lib.upsert_artist(&saso).unwrap();
        let t = lib.upsert_track(&Track::new("Song", ArtistCredit::single("佐宗綾子", Some(saso.id)))).unwrap();
        lib.add_source(&Source::new(t.id, SourceKind::LocalFile, "/nonexistent/song.flac", Codec::Flac).with_quality(false)).unwrap();
        let dir = tempfile::tempdir().unwrap();

        // Deezer alone has nothing.
        let alone = fetch_photo(&meta.deezer, &After::default(), &lib, saso.id, "佐宗綾子", dir.path(), &|_| {}).await;
        assert_eq!(alone, PhotoOutcome::NotFound);
        let found = Mutex::new(Vec::new());
        let after = After { meta: Some(meta.clone()), ..After::default() };
        let out = fetch_photo(&meta.deezer, &after, &lib, saso.id, "佐宗綾子", dir.path(), &|f| found.lock().unwrap().push(f)).await;
        let PhotoOutcome::Saved(saved) = out else { panic!("{out:?}") };
        assert_eq!(std::fs::read(saved).unwrap(), jpeg);
        assert_eq!(found.lock().unwrap().as_slice(), [Found::Name(saso.id)]);
        let row = lib.artist_latin(saso.id).unwrap().unwrap();
        assert_eq!((row.name.as_deref(), row.wikidata.as_deref()), (Some("Ayako Saso"), Some("Q11")));
    }

    /// The artist a photo is looked up for, with its MusicBrainz id, and
    /// clients pointed at `server`.
    fn tagged(server: &MockServer, name: &str) -> (Metadata, Library, ArtistId) {
        let mut meta = Metadata::new(&MetadataConfig::new("tests@example.invalid")).unwrap();
        meta.deezer = Deezer::with_base_url(http(), &server.uri()).unwrap();
        meta.musicbrainz = nikgob_metadata::MusicBrainz::with_base_url(http(), &server.uri()).unwrap();
        meta.wikidata =
            nikgob_metadata::Wikidata::with_base_urls(http(), &format!("{}/w/", server.uri()), &format!("{}/wiki/", server.uri()))
                .unwrap();
        let lib = Library::open_in_memory().unwrap();
        let mut a = Artist::new(name);
        a.mbid = Some(TAGGED.into());
        let a = lib.upsert_artist(&a).unwrap();
        let t = lib.upsert_track(&Track::new("Song", ArtistCredit::single(name, Some(a.id)))).unwrap();
        lib.add_source(&Source::new(t.id, SourceKind::LocalFile, "/nonexistent/song.flac", Codec::Flac).with_quality(false)).unwrap();
        (meta, lib, a.id)
    }

    const TAGGED: &str = "0b2f0b5a-0000-4000-8000-000000000003";

    /// A role is known before any photo lookup: MusicBrainz says Character,
    /// so Deezer and the rest are never asked and nothing is saved.
    #[tokio::test]
    async fn a_role_is_settled_before_any_photo_lookup() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/artist/{TAGGED}")))
            .respond_with(json(&format!(r#"{{"id": "{TAGGED}", "name": "ナナチ", "type": "Character"}}"#)))
            .mount(&server)
            .await;
        let (meta, lib, id) = tagged(&server, "ナナチ");
        let dir = tempfile::tempdir().unwrap();
        let after = After { meta: Some(meta.clone()), ..After::default() };
        let out = fetch_photo(&meta.deezer, &after, &lib, id, "ナナチ", dir.path(), &|_| {}).await;
        assert_eq!(out, PhotoOutcome::NotFound);
        let asked: Vec<String> = server.received_requests().await.unwrap().iter().map(|r| r.url.path().to_owned()).collect();
        assert_eq!(asked, vec![format!("/artist/{TAGGED}")], "only who it is");
        assert!(lib.artist_latin(id).unwrap().unwrap().character);
        assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());
        assert!(!lib.artist_photo_due(id, 0, now_ms() + 1).unwrap(), "never queued again");
    }

    /// MusicBrainz busy: who it is cannot be settled, so no photo lookup and
    /// nothing recorded.
    #[tokio::test]
    async fn a_busy_identity_lookup_records_nothing() {
        let server = MockServer::start().await;
        Mock::given(method("GET")).respond_with(ResponseTemplate::new(503)).mount(&server).await;
        let (meta, lib, id) = tagged(&server, "佐宗綾子");
        let dir = tempfile::tempdir().unwrap();
        let after = After { meta: Some(meta.clone()), ..After::default() };
        let out = fetch_photo(&meta.deezer, &after, &lib, id, "佐宗綾子", dir.path(), &|_| {}).await;
        assert_eq!(out, PhotoOutcome::Failed);
        assert_eq!(lib.artist_photo_lookup(id).unwrap(), None, "no miss");
        assert_eq!(lib.artist_latin(id).unwrap(), None);
    }

    /// A recent identity: its Wikidata item is read again for the picture
    /// and checked against the MusicBrainz id. Wikidata busy: asked again by
    /// the next session, not a miss of days. An item that names another
    /// MusicBrainz artist: no photo.
    #[tokio::test]
    async fn a_cached_wikidata_item_is_checked_and_a_busy_one_is_no_miss() {
        let server = MockServer::start().await;
        for p in ["/search/track", "/search/artist"] {
            Mock::given(method("GET")).and(path(p)).respond_with(json(r#"{"data": []}"#)).mount(&server).await;
        }
        Mock::given(method("GET")).and(path("/w/api.php")).respond_with(ResponseTemplate::new(503)).mount(&server).await;
        let (meta, lib, id) = tagged(&server, "佐宗綾子");
        let known = nikgob_library::LatinFound {
            mbid: Some(TAGGED.into()),
            wikidata: Some("Q11".into()),
            complete: true,
            ..nikgob_library::LatinFound::default()
        };
        lib.set_artist_latin(id, &known).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let after = After { meta: Some(meta.clone()), ..After::default() };
        let out = fetch_photo(&meta.deezer, &after, &lib, id, "佐宗綾子", dir.path(), &|_| {}).await;
        assert_eq!(out, PhotoOutcome::Unverified);
        assert!(!lib.artist_photo_due(id, now_ms() - PHOTO_RETRY_MS, now_ms() - 60_000).unwrap(), "not again this session");
        assert!(lib.artist_photo_due(id, now_ms() - PHOTO_RETRY_MS, now_ms() + 1).unwrap(), "again the next one");

        server.reset().await;
        for p in ["/search/track", "/search/artist"] {
            Mock::given(method("GET")).and(path(p)).respond_with(json(r#"{"data": []}"#)).mount(&server).await;
        }
        Mock::given(method("GET"))
            .and(path("/w/api.php"))
            .respond_with(json(
                r#"{"entities": {"Q11": {"claims": {
                    "P18": [{"mainsnak": {"datavalue": {"value": "Someone.jpg"}}}],
                    "P434": [{"mainsnak": {"datavalue": {"value": "0b2f0b5a-0000-4000-8000-000000000009"}}}]}}}}"#,
            ))
            .mount(&server)
            .await;
        let after = After { meta: Some(meta.clone()), ..After::default() };
        let out = fetch_photo(&meta.deezer, &after, &lib, id, "佐宗綾子", dir.path(), &|_| {}).await;
        assert_eq!(out, PhotoOutcome::NotFound);
        let asked = server.received_requests().await.unwrap();
        assert!(asked.iter().all(|r| !r.url.path().contains("FilePath")), "another artist's picture is not fetched");
    }

    /// The searches and pages of a Deezer artist `id` called `name`, with
    /// a picture and `titles` as its albums and top tracks.
    async fn deezer_artist(server: &MockServer, id: u64, name: &str, titles: &str) {
        Mock::given(method("GET"))
            .and(path("/search/artist"))
            .and(query_param("q", name))
            .respond_with(json(&format!(
                r#"{{"data": [{{"id": {id}, "name": "{name}", "nb_fan": 9, "picture_xl": "{}/img/{id}.jpg"}}]}}"#,
                server.uri()
            )))
            .mount(server)
            .await;
        for tail in ["albums", "top"] {
            Mock::given(method("GET"))
                .and(path(format!("/artist/{id}/{tail}")))
                .respond_with(json(&format!(r#"{{"data": [{{"id": 5, "title": "{titles}"}}]}}"#)))
                .mount(server)
                .await;
        }
    }

    async fn picture(server: &MockServer, id: u64, jpeg: &[u8]) {
        Mock::given(method("GET"))
            .and(path(format!("/img/{id}.jpg")))
            .respond_with(ResponseTemplate::new(200).set_body_raw(jpeg.to_vec(), "image/jpeg"))
            .mount(server)
            .await;
    }

    async fn empty_searches(server: &MockServer) {
        for p in ["/search/track", "/search/artist"] {
            Mock::given(method("GET")).and(path(p)).respond_with(json(r#"{"data": []}"#)).mount(server).await;
        }
    }

    /// A picture the CDN answers 404 for is not «Deezer has no photo»: it
    /// is asked again after a day, not for two weeks, and not by the next
    /// session either.
    #[tokio::test]
    async fn a_404_picture_is_asked_again_later_not_every_session() {
        let server = MockServer::start().await;
        deezer_artist(&server, 1, "Кино", "Группа крови").await;
        empty_searches(&server).await;
        let deezer = Deezer::with_base_url(http(), &server.uri()).unwrap();
        let lib = Library::open_in_memory().unwrap();
        let (kino, _) = library_track(&lib, "Кино", "Группа крови");
        let dir = tempfile::tempdir().unwrap();
        let out = fetch_artist_photo(&deezer, &lib, kino.id, "Кино", dir.path()).await;
        assert_eq!(out, PhotoOutcome::Later);
        let retry = now_ms() - PHOTO_RETRY_MS;
        assert!(!lib.artist_photo_due(kino.id, retry, now_ms() + 1).unwrap(), "not by the next session");
        // The next session's run asks Deezer nothing.
        server.reset().await;
        run_photos(deezer, After::default(), lib.clone(), dir.path().to_owned(), now_ms() + 1, Arc::default(), NO_WAIT, |_| {
            panic!("no photo expected")
        })
        .await;
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    /// The track anchors meet a 404 and the name search finds nobody:
    /// not proved absent, so no miss of days.
    #[tokio::test]
    async fn an_anchor_404_with_nothing_found_is_no_miss() {
        let server = MockServer::start().await;
        Mock::given(method("GET")).and(path("/search/artist")).respond_with(json(r#"{"data": []}"#)).mount(&server).await;
        let deezer = Deezer::with_base_url(http(), &server.uri()).unwrap();
        let lib = Library::open_in_memory().unwrap();
        let (a, _) = library_track(&lib, "Кино", "Группа крови");
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(fetch_artist_photo(&deezer, &lib, a.id, "Кино", dir.path()).await, PhotoOutcome::Later);
    }

    /// Deezer knows the artist only by the Latin name the app found for
    /// it: that name is asked, and the photo is still proved by a title.
    #[tokio::test]
    async fn the_latin_name_is_asked_when_the_own_one_finds_nothing() {
        let server = MockServer::start().await;
        let jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 4];
        deezer_artist(&server, 3, "Yoshiaki Fujisawa", "ギレーヌと二人きり").await;
        picture(&server, 3, &jpeg).await;
        empty_searches(&server).await;
        let deezer = Deezer::with_base_url(http(), &server.uri()).unwrap();
        let lib = Library::open_in_memory().unwrap();
        let (a, _) = library_track(&lib, "藤澤慶昌", "ギレーヌと二人きり");
        let latin = nikgob_library::LatinFound {
            name: Some("Yoshiaki Fujisawa".into()),
            source: "musicbrainz".into(),
            complete: true,
            ..nikgob_library::LatinFound::default()
        };
        lib.set_artist_latin(a.id, &latin).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let out = fetch_artist_photo(&deezer, &lib, a.id, "藤澤慶昌", dir.path()).await;
        let PhotoOutcome::Saved(saved) = out else { panic!("{out:?}") };
        assert_eq!(std::fs::read(saved).unwrap(), jpeg);
    }

    /// A romaji reading is a guess, not the artist: Deezer is never asked
    /// by it.
    #[tokio::test]
    async fn a_romaji_guess_is_never_asked() {
        let server = MockServer::start().await;
        empty_searches(&server).await;
        let deezer = Deezer::with_base_url(http(), &server.uri()).unwrap();
        let lib = Library::open_in_memory().unwrap();
        let (a, _) = library_track(&lib, "ふじさわ", "ギレーヌと二人きり");
        let guess = nikgob_library::LatinFound {
            name: Some("Fujisawa".into()),
            source: ROMAJI.into(),
            complete: true,
            ..nikgob_library::LatinFound::default()
        };
        lib.set_artist_latin(a.id, &guess).unwrap();
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(fetch_artist_photo(&deezer, &lib, a.id, "ふじさわ", dir.path()).await, PhotoOutcome::NotFound);
        let asked = server.received_requests().await.unwrap();
        assert!(!asked.is_empty());
        assert!(asked.iter().all(|r| !r.url.query().unwrap_or("").contains("Fujisawa")), "asked by the guess");
    }

    /// The Latin name's lookup runs out of time: nothing is proved absent,
    /// so neither the own name's «no such artist» nor its «unverified
    /// namesake» is recorded; the artist is asked again later.
    #[tokio::test]
    async fn a_slow_latin_lookup_is_no_answer() {
        let server = MockServer::start().await;
        deezer_artist(&server, 4, "藤澤慶昌", "『無職転生』 オリジナル･サウンドトラック").await;
        for latin in ["Yoshiaki Fujisawa", "Takahiro Eguchi"] {
            Mock::given(method("GET"))
                .and(path("/search/artist"))
                .and(query_param("q", latin))
                .respond_with(json(r#"{"data": []}"#).set_delay(NAME_BUDGET * 3))
                .mount(&server)
                .await;
        }
        empty_searches(&server).await;
        let deezer = Deezer::with_base_url(http(), &server.uri()).unwrap();
        let lib = Library::open_in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        for (own, latin) in [("藤澤慶昌", "Yoshiaki Fujisawa"), ("江口孝宏", "Takahiro Eguchi")] {
            let (a, _) = library_track(&lib, own, "ギレーヌと二人きり");
            let found = nikgob_library::LatinFound {
                name: Some(latin.into()),
                source: "musicbrainz".into(),
                complete: true,
                ..nikgob_library::LatinFound::default()
            };
            lib.set_artist_latin(a.id, &found).unwrap();
            assert_eq!(fetch_artist_photo(&deezer, &lib, a.id, own, dir.path()).await, PhotoOutcome::Later, "{own}");
        }
    }

    /// A Deezer artist the library linked by itself (a discography's only
    /// hit of the name) proves nothing: its photo needs the titles like any
    /// other candidate.
    #[tokio::test]
    async fn a_linked_deezer_artist_needs_the_same_proof() {
        let server = MockServer::start().await;
        let jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 6];
        for (id, titles) in [(4u64, "Someone Else's Album"), (5, "Song")] {
            Mock::given(method("GET"))
                .and(path(format!("/artist/{id}")))
                .respond_with(json(&format!(
                    r#"{{"id": {id}, "name": "Namesake", "picture_xl": "{}/img/{id}.jpg"}}"#,
                    server.uri()
                )))
                .mount(&server)
                .await;
            for tail in ["albums", "top"] {
                Mock::given(method("GET"))
                    .and(path(format!("/artist/{id}/{tail}")))
                    .respond_with(json(&format!(r#"{{"data": [{{"id": 1, "title": "{titles}"}}]}}"#)))
                    .mount(&server)
                    .await;
            }
            picture(&server, id, &jpeg).await;
        }
        empty_searches(&server).await;
        let deezer = Deezer::with_base_url(http(), &server.uri()).unwrap();
        let lib = Library::open_in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (wrong, _) = library_track(&lib, "Namesake", "Song");
        let (right, _) = library_track(&lib, "Namesake Two", "Song");
        for (a, n) in [(&wrong, "4"), (&right, "5")] {
            let link = nikgob_core::streaming::RemoteId::new(Service::Deezer, n);
            lib.set_external_id(EntityKind::Artist, &link, *a.id.as_uuid()).unwrap();
        }
        let out = fetch_artist_photo(&deezer, &lib, wrong.id, "Namesake", dir.path()).await;
        assert_eq!(out, PhotoOutcome::Unverified);
        assert_eq!(lib.artist_photo(wrong.id).unwrap(), None);
        let out = fetch_artist_photo(&deezer, &lib, right.id, "Namesake Two", dir.path()).await;
        let PhotoOutcome::Saved(saved) = out else { panic!("{out:?}") };
        assert_eq!(std::fs::read(saved).unwrap(), jpeg);
    }

    /// Deezer's picture answers 404 and Wikimedia is busy: the busy fallback
    /// does not turn Deezer's «no answer» into «unverified», so the next
    /// session does not ask Deezer again; the backoff decides.
    #[tokio::test]
    async fn a_deezer_404_with_a_busy_fallback_keeps_its_backoff() {
        let server = MockServer::start().await;
        deezer_artist(&server, 1, "佐宗綾子", "Song").await;
        empty_searches(&server).await;
        Mock::given(method("GET")).and(path("/w/api.php")).respond_with(ResponseTemplate::new(503)).mount(&server).await;
        let (meta, lib, id) = tagged(&server, "佐宗綾子");
        let known = nikgob_library::LatinFound {
            mbid: Some(TAGGED.into()),
            wikidata: Some("Q11".into()),
            complete: true,
            ..nikgob_library::LatinFound::default()
        };
        lib.set_artist_latin(id, &known).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let after = After { meta: Some(meta.clone()), ..After::default() };
        let out = fetch_photo(&meta.deezer, &after, &lib, id, "佐宗綾子", dir.path(), &|_| {}).await;
        assert_eq!(out, PhotoOutcome::Later);
        assert!(!lib.artist_photo_due(id, now_ms() - PHOTO_RETRY_MS, now_ms() + 1).unwrap(), "not by the next session");
        // The next session's run asks nobody.
        server.reset().await;
        let next = now_ms() + 1;
        run_photos(meta.deezer.clone(), after, lib.clone(), dir.path().to_owned(), next, Arc::default(), NO_WAIT, |_| {
            panic!("no photo expected")
        })
        .await;
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    /// An artist whose page was opened as the run started is in the queue
    /// too: it is asked once, and its backoff counts one try.
    #[tokio::test]
    async fn an_artist_is_asked_once_per_run_from_the_page_and_the_queue() {
        let server = MockServer::start().await;
        deezer_artist(&server, 1, "Кино", "Группа крови").await;
        empty_searches(&server).await;
        let deezer = Deezer::with_base_url(http(), &server.uri()).unwrap();
        let lib = Library::open_in_memory().unwrap();
        let (kino, _) = library_track(&lib, "Кино", "Группа крови");
        let dir = tempfile::tempdir().unwrap();
        let priority = Arc::new(Mutex::new(vec![(kino.id, "Кино".to_owned())]));
        run_photos(deezer, After::default(), lib.clone(), dir.path().to_owned(), now_ms(), priority, NO_WAIT, |_| {}).await;
        let asked = server.received_requests().await.unwrap();
        assert_eq!(asked.iter().filter(|r| r.url.path() == "/img/1.jpg").count(), 1, "the picture once");
        // Recorded as no answer for now, not asked again this session.
        assert!(!lib.artist_photo_due(kino.id, now_ms() - PHOTO_RETRY_MS, now_ms() + 1).unwrap());
    }

    /// The track search fails (500) and the name search finds nobody: the
    /// anchor could have proved the artist, so it is no miss but a failure,
    /// asked again by the next run. A stale linked id (404) beside a failed
    /// search is a failure too, not a wait of days.
    #[tokio::test]
    async fn a_failed_anchor_is_no_miss_and_a_failure_wins_over_a_404() {
        let server = MockServer::start().await;
        Mock::given(method("GET")).and(path("/search/track")).respond_with(ResponseTemplate::new(500)).mount(&server).await;
        Mock::given(method("GET")).and(path("/search/artist")).respond_with(json(r#"{"data": []}"#)).mount(&server).await;
        let deezer = Deezer::with_base_url(http(), &server.uri()).unwrap();
        let lib = Library::open_in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (a, _) = library_track(&lib, "Кино", "Группа крови");
        assert_eq!(fetch_artist_photo(&deezer, &lib, a.id, "Кино", dir.path()).await, PhotoOutcome::Failed);
        assert_eq!(lib.artist_photo_lookup(a.id).unwrap(), None, "nothing recorded");

        let (b, _) = library_track(&lib, "Аквариум", "Город");
        let stale = nikgob_core::streaming::RemoteId::new(Service::Deezer, "9");
        lib.set_external_id(EntityKind::Artist, &stale, *b.id.as_uuid()).unwrap();
        assert_eq!(fetch_artist_photo(&deezer, &lib, b.id, "Аквариум", dir.path()).await, PhotoOutcome::Failed);
        assert_eq!(lib.artist_photo_lookup(b.id).unwrap(), None);
    }

    /// An artist whose lookup fails is asked once per run; the queue goes
    /// on to the next one instead of asking it again until the run gives up.
    #[tokio::test]
    async fn a_failing_artist_is_asked_once_and_the_queue_goes_on() {
        let server = MockServer::start().await;
        let jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 8];
        Mock::given(method("GET"))
            .and(path("/search/artist"))
            .and(query_param("q", "Alpha"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;
        deezer_artist(&server, 2, "Beta", "Beta Song").await;
        picture(&server, 2, &jpeg).await;
        empty_searches(&server).await;
        let deezer = Deezer::with_base_url(http(), &server.uri()).unwrap();
        let lib = Library::open_in_memory().unwrap();
        let (alpha, _) = library_track(&lib, "Alpha", "Alpha Song");
        let (beta, _) = library_track(&lib, "Beta", "Beta Song");
        let dir = tempfile::tempdir().unwrap();
        run_photos(deezer, After::default(), lib.clone(), dir.path().to_owned(), now_ms(), Arc::default(), NO_WAIT, |_| {})
            .await;
        assert!(lib.artist_photo(beta.id).unwrap().is_some());
        assert_eq!(lib.artist_photo_lookup(alpha.id).unwrap(), None, "a failure is not recorded");
        let asked = server.received_requests().await.unwrap();
        let alpha_searches = asked
            .iter()
            .filter(|r| r.url.path() == "/search/artist" && r.url.query().unwrap_or("").contains("Alpha"))
            .count();
        assert_eq!(alpha_searches, 1);
    }

    #[tokio::test]
    async fn locked_photo_is_not_refetched() {
        let server = MockServer::start().await;
        let deezer = Deezer::with_base_url(http(), &server.uri()).unwrap();
        let lib = Library::open_in_memory().unwrap();
        let (a, _) = library_track(&lib, "Кино", "Группа крови");
        let dir = tempfile::tempdir().unwrap();
        let mine = lib.set_custom_artist_photo(a.id, dir.path(), &[0xFF, 0xD8, 0xFF, 1]).unwrap();
        let out = fetch_artist_photo(&deezer, &lib, a.id, "Кино", dir.path()).await;
        assert_eq!(out, PhotoOutcome::NotFound);
        assert!(server.received_requests().await.unwrap().is_empty());
        assert_eq!(lib.artist_photo(a.id).unwrap(), Some(mine.display().to_string()));
    }

    /// Japanese artists with known Latin aliases (`佐宗綾子` / `Ayako Saso`,
    /// `江口孝宏` / `Takahiro Eguchi`) resolve photos via `artist_alias`,
    /// flipped `sort_name`, swapped Latin order, and track aliases, and retry
    /// previously cached primary-name misses once an alias exists.
    #[tokio::test]
    async fn japanese_artist_photo_uses_aliases_sort_name_and_retries_cached_miss() {
        let server = MockServer::start().await;
        let jpeg_saso = vec![0xFF, 0xD8, 0xFF, 0xE0, 11];
        let jpeg_eguchi = vec![0xFF, 0xD8, 0xFF, 0xE0, 12];
        // Deezer lists Ayako Saso in swapped order ("Saso Ayako") with an
        // English track title that matches a local track alias.
        deezer_artist(&server, 41, "Saso Ayako", "Midnight Drive").await;
        picture(&server, 41, &jpeg_saso).await;
        // Deezer lists Takahiro Eguchi by his Latin alias from artist_alias.
        deezer_artist(&server, 42, "Takahiro Eguchi", "Ridge Racer").await;
        picture(&server, 42, &jpeg_eguchi).await;
        empty_searches(&server).await;

        let deezer = Deezer::with_base_url(http(), &server.uri()).unwrap();
        let lib = Library::open_in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();

        // 1. 佐宗綾子 with sort_name "Saso, Ayako" and a Japanese primary title
        //    plus English track alias; previously cached as a legacy miss.
        let mut saso = Artist::new("佐宗綾子");
        saso.sort_name = "Saso, Ayako".into();
        let saso = lib.upsert_artist(&saso).unwrap();
        let t1 = lib
            .upsert_track(&Track::new("真夜中のドライブ", ArtistCredit::single("佐宗綾子", Some(saso.id))))
            .unwrap();
        lib.add_source(
            &Source::new(t1.id, SourceKind::LocalFile, "/nonexistent/saso.flac", Codec::Flac)
                .with_quality(false),
        )
        .unwrap();
        lib.add_track_alias(t1.id, "Midnight Drive", "service").unwrap();
        lib.set_artist_photo(saso.id, None).unwrap();
        let retry = now_ms() - PHOTO_RETRY_MS;
        assert!(
            lib.artist_photo_due(saso.id, retry, now_ms() - 1000).unwrap(),
            "legacy miss with distinct sort_name is due for retry"
        );
        let names = photo_names(&lib, saso.id, "佐宗綾子");
        assert!(names.contains(&"Ayako Saso".to_owned()), "{names:?}");
        assert!(names.contains(&"Saso Ayako".to_owned()), "{names:?}");

        let out = fetch_artist_photo(&deezer, &lib, saso.id, "佐宗綾子", dir.path()).await;
        let PhotoOutcome::Saved(saved) = out else { panic!("expected saved photo for 佐宗綾子, got {out:?}") };
        assert_eq!(std::fs::read(saved).unwrap(), jpeg_saso);

        // 2. 江口孝宏 with Latin name stored in artist_alias.
        let (eguchi, _) = library_track(&lib, "江口孝宏", "Ridge Racer");
        lib.add_artist_alias(eguchi.id, "Takahiro Eguchi", "merged").unwrap();
        let out = fetch_artist_photo(&deezer, &lib, eguchi.id, "江口孝宏", dir.path()).await;
        let PhotoOutcome::Saved(saved) = out else { panic!("expected saved photo for 江口孝宏, got {out:?}") };
        assert_eq!(std::fs::read(saved).unwrap(), jpeg_eguchi);
    }

    /// A Latin name written with diacritics is asked in plain ASCII too: its
    /// own spelling first, then the plain one, both kept as candidates
    /// though the library's keys call them one name.
    #[test]
    fn a_diacritic_name_is_asked_plain_as_well() {
        let lib = Library::open_in_memory().unwrap();
        let a = lib.upsert_artist(&Artist::new("Yōko Hikasa")).unwrap();
        let names = photo_names(&lib, a.id, "Yōko Hikasa");
        assert_eq!(&names[..2], ["Yōko Hikasa", "Yoko Hikasa"], "{names:?}");
        assert!(names.contains(&"Hikasa Yoko".to_owned()), "{names:?}");
        // A name without diacritics is asked once (and its two words the
        // other way round), not twice.
        let plain = photo_names(&lib, a.id, "Christopher Larkin");
        assert_eq!(plain.iter().filter(|n| n.as_str() == "Christopher Larkin").count(), 1, "{plain:?}");
        assert_eq!(strip_latin_diacritics("Håkan Hellström"), "Hakan Hellstrom");
        assert_eq!(strip_latin_diacritics("Sigur Rós"), "Sigur Ros");
        // A ligature a one-letter fold cannot spell keeps its own name.
        assert_eq!(strip_latin_diacritics("Kælan Mikla"), "Kælan Mikla");
    }
}
