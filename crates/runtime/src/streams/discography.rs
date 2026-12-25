//! A library artist's page: popular tracks and albums missing from the library.
//!
//! * The artist is found in each enabled service by the id the library
//!   knows (`external_id`), else a hint from a search result or a search
//!   for the name. A hit whose name
//!   matches (folded like the importer folds names) is taken when one of
//!   our release titles is among its albums credited to this artist (an
//!   album of someone else on a merged channel, or one without credits,
//!   proves nothing): then it is remembered as the
//!   artist's id in the service and its image is kept. The only hit of
//!   that name without a shared album is shown for this visit, never
//!   linked and its image not kept: a name does not make it the artist.
//!   An id known before gives its image only with a shared album too. A
//!   hint alone carries no more weight than a single hit of the name.
//! * Only albums credited to this artist are offered (one of its names,
//!   aliases or its Latin name among the album's artists; an album without
//!   credits too): a service may have merged two artists into the one the
//!   library links to.
//! * Albums the page has (a release of the artist of the same kind —
//!   singles and EPs together, albums apart from them — with the
//!   same folded title and a year within ±1, or linked to it) are left out,
//!   and so are the same albums of a later service (Spotify first).
//! * Which services: Spotify when it is signed in, else the Deezer
//!   catalogue (its discographies are good and need no account), then
//!   YouTube Music. Deezer can also supply popular tracks when the chosen
//!   services have none and one lacks a top tracks endpoint.
//! * Order: albums, then singles and EPs, then compilations, the rest last;
//!   newest first in each group.
//! * The kept answer is shown at once, and the services are asked again in
//!   the background when it is an hour old ([`REFRESH_MS`]); one older than
//!   a day ([`TTL_MS`]) or one a service failed to give is looked up first.
//!   Spotify's public quota is shared by every user.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use nikgob_core::credit::{split_credit, split_pair};
use nikgob_core::model::{ArtistId, ReleaseType, TrackId, UnixMs};
use nikgob_core::streaming::{
    EntityKind, RemoteId, SearchKind, Service, StreamAlbum, StreamArtist, StreamError, StreamService, StreamTrack,
};
use nikgob_library::TrackRow;
use nikgob_metadata::text::{TitleKey, album_key, artist_key, title_key};
use nikgob_view as v;

use super::{Msg, error_text_in};
use crate::Worker;

/// How long a looked-up discography is good for…
pub(crate) const TTL_MS: UnixMs = 24 * 3600 * 1000;
/// …how old it may be before the services are asked again in the
/// background (a new release shows on the next look)…
pub(crate) const REFRESH_MS: UnixMs = 3600 * 1000;
/// …and how long one lasts that some service failed to give (not logged in
/// yet, no network).
const PARTIAL_TTL_MS: UnixMs = 3600 * 1000;
/// Hits of the right name whose albums are looked at.
const CANDIDATES: usize = 3;
const LOCAL_TOP: usize = 5;
const POPULAR: usize = 10;
/// Maximum number of artist hint entries kept in memory.
const HINTS_MAX: usize = 512;

fn close_lengths(a: Option<u64>, b: Option<u64>, slack_ms: u64) -> bool {
    matches!((a, b), (Some(a), Some(b)) if a.abs_diff(b) <= slack_ms)
}

fn same_popular_title(a: &str, a_key: &TitleKey, b: &str, b_key: &TitleKey) -> bool {
    if a_key.base.is_empty() || b_key.base.is_empty() {
        return false;
    }
    if a_key.variant != b_key.variant || nikgob_library::version_pair(a, b) {
        return false;
    }
    a_key.base == b_key.base
        || nikgob_core::translit::same_translit(a, b)
        || nikgob_core::translit::same_translit(&a_key.base, &b_key.base)
        || nikgob_core::clip_title::same_dual_title(a, b, title_key)
}

pub(crate) struct DiscoMsg {
    artist: ArtistId,
    found: Vec<Found>,
    fallback_top: Vec<StreamTrack>,
    fallback_matched: Option<RemoteId>,
    aborted: bool,
}

/// What one service gave.
struct Found {
    service: Service,
    /// The artist in the service, and whether this lookup matched it.
    artist: Option<RemoteId>,
    matched_now: bool,
    /// Its image in the service.
    image: Option<String>,
    albums: Result<Vec<StreamAlbum>, StreamError>,
    top_tracks: Vec<StreamTrack>,
    /// True when an artist was selected but `artist_top` yielded nothing
    /// (unsupported, not logged in, network failure, or empty regional response).
    artist_top_needed: bool,
    ambiguous: bool,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Cached {
    albums: Vec<StreamAlbum>,
    #[serde(default)]
    top_tracks: Vec<StreamTrack>,
    error: Option<String>,
    /// Some service failed: looked up again sooner.
    #[serde(default)]
    partial: bool,
}

impl Cached {
    /// Old versions could keep an unresolved name as a full day's answer.
    fn usable(&self) -> bool {
        self.error.is_some() || !self.albums.is_empty() || !self.top_tracks.is_empty()
    }
}

#[derive(Default)]
pub(crate) struct DiscoState {
    loading: HashSet<ArtistId>,
    pub(crate) hints: HashMap<ArtistId, HashMap<Service, RemoteId>>,
    hint_order: VecDeque<ArtistId>,
    /// Last resolved service `top_tracks` for the open artist (enables read-only
    /// Guest browsing and lossless Mesh detail refresh without SQLite writes).
    last_top: Option<(ArtistId, Vec<StreamTrack>)>,
}

impl DiscoState {
    /// Only a shared, credited album can turn a search hint into a link.
    pub(crate) fn record_hint(&mut self, artist: ArtistId, remote: RemoteId) {
        if !self.hints.contains_key(&artist) {
            while self.hints.len() >= HINTS_MAX {
                if let Some(old) = self.hint_order.pop_front() {
                    self.hints.remove(&old);
                } else {
                    break;
                }
            }
            self.hint_order.push_back(artist);
        }
        self.hints.entry(artist).or_default().insert(remote.service, remote);
    }
}

pub(crate) fn cache_key(artist: ArtistId) -> String {
    format!("discography.{artist}")
}

fn group_rank(t: ReleaseType) -> u8 {
    match t {
        ReleaseType::Album => 0,
        ReleaseType::Single | ReleaseType::Ep => 1,
        ReleaseType::Compilation => 2,
        ReleaseType::Other => 3,
    }
}

/// The kind a release is deduplicated within: a single or an EP (one
/// service's single is another's EP), or an album (a compilation and the rest count as one; the services file them
/// differently).
fn kind(t: ReleaseType) -> u8 {
    match t {
        ReleaseType::Single | ReleaseType::Ep => 0,
        ReleaseType::Album | ReleaseType::Compilation | ReleaseType::Other => 2,
    }
}

/// Whether a release of kind `have` and year `year` is `a` of the same
/// title: of one kind, and their years within one (a year missing on
/// either side does not part them).
fn stands_for(have: ReleaseType, year: Option<i32>, a: &StreamAlbum) -> bool {
    kind(have) == kind(a.release_type)
        && match (year, a.year) {
            (Some(x), Some(y)) => (x - y).abs() <= 1,
            _ => true,
        }
}

/// A release on the page or found already: its folded title, year and
/// kind.
pub(crate) type Have = (String, Option<i32>, ReleaseType);

/// The albums not on the page (`ours`: each release shown there),
/// deduplicated, grouped and sorted.
pub(crate) fn missing<'a>(
    albums: &'a [StreamAlbum],
    ours: &[Have],
    linked: impl Fn(&RemoteId) -> bool,
) -> Vec<&'a StreamAlbum> {
    let mut seen: Vec<Have> = Vec::new();
    let mut out = Vec::new();
    for a in albums {
        let key = album_key(&a.title);
        let same = |(k, y, t): &Have| *k == key && stands_for(*t, *y, a);
        if linked(&a.id) || ours.iter().any(same) || seen.iter().any(same) {
            continue;
        }
        seen.push((key, a.year, a.release_type));
        out.push(a);
    }
    // Newest first: by year, then by the day out where a service tells it.
    out.sort_by(|a, b| {
        group_rank(a.release_type)
            .cmp(&group_rank(b.release_type))
            .then_with(|| b.year.unwrap_or(i32::MIN).cmp(&a.year.unwrap_or(i32::MIN)))
            .then_with(|| b.release_date.cmp(&a.release_date))
    });
    out
}

/// A service can put a whole collaboration into one artist field. Match
/// complete names only, including the whole field for established duos.
fn credit_matches_keys(raw_name: &str, keys: &[String]) -> bool {
    let matches = |name: &str| {
        let key = artist_key(name.trim());
        !key.is_empty() && keys.contains(&key)
    };
    if matches(raw_name) {
        return true;
    }
    for (_, name) in split_credit(raw_name) {
        if matches(&name) || split_pair(&name).is_some_and(|pair| pair.iter().any(|(_, n)| matches(n))) {
            return true;
        }
    }
    // The credit parser preserves some pairs and lists as band names.
    // Here we also have the library's names to check each part against.
    let mut line = raw_name.to_ascii_lowercase();
    for sep in [", ", " & ", " × ", " x ", " / ", "; ", "、", "，", " feat. ", " feat ", " ft. ", " featuring "] {
        if line.contains(sep) {
            line = line.replace(sep, "\n");
        }
    }
    line.split('\n').any(matches)
}

/// Whether `album` is credited to the artist named by `keys`
/// ([`crate::artist_names::credit_keys`]); an album without credits is.
fn credited(album: &StreamAlbum, keys: &[String]) -> bool {
    keys.is_empty() || album.artists.is_empty() || credits_name(album, keys)
}

/// Whether `album` names the artist of `keys` among its credits: an
/// album without credits does not.
fn credits_name(album: &StreamAlbum, keys: &[String]) -> bool {
    album.artists.iter().any(|a| credit_matches_keys(&a.name, keys))
}

fn shared_album(albums: &[StreamAlbum], ours: &[String], keys: &[String]) -> bool {
    albums.iter().any(|a| ours.contains(&album_key(&a.title)) && credits_name(a, keys))
}

impl Found {
    fn empty(service: Service, albums: Result<Vec<StreamAlbum>, StreamError>) -> Self {
        Self {
            service,
            artist: None,
            matched_now: false,
            image: None,
            albums,
            top_tracks: Vec::new(),
            artist_top_needed: false,
            ambiguous: false,
        }
    }

    /// Ask for popular tracks only after selecting the artist. A failed
    /// top list never costs the artist their discography.
    async fn for_artist(svc: &dyn StreamService, full: StreamArtist, known: bool, shared: bool) -> Self {
        let top_tracks = svc.artist_top(&full.id.id).await.unwrap_or_default();
        let artist_top_needed = top_tracks.is_empty();
        Self {
            service: svc.service(),
            artist: (known || shared).then_some(full.id),
            matched_now: shared && !known,
            image: full.image_url.filter(|_| shared),
            albums: Ok(full.albums),
            top_tracks,
            artist_top_needed,
            ambiguous: false,
        }
    }
}

/// Finds the artist in one service and reads its albums. `keys`: the
/// artist's names ([`crate::artist_names::credit_keys`]); only an album
/// credited to one of them with one of `ours`' titles proves the artist.
///
/// An unverified `hint` (when `known.is_none()`) returns early ONLY if a
/// shared, credited album proves it; otherwise we fall through to the
/// `CANDIDATES` disambiguation loop and keep the hint solely as an
/// unambiguous fallback so homonyms cannot hijack the artist page.
async fn lookup(
    svc: Arc<dyn StreamService>,
    name: &str,
    ours: &[String],
    known: Option<String>,
    hint: Option<String>,
    keys: &[String],
) -> Found {
    let service = svc.service();
    if let Some(id) = known.as_ref() {
        // A service's own cache would answer with what it gave last time.
        svc.forget(EntityKind::Artist, id);
        match svc.artist(id).await {
            Ok(full) => {
                let shared = shared_album(&full.albums, ours, keys);
                return Found::for_artist(svc.as_ref(), full, true, shared).await;
            }
            Err(e) => return Found::empty(service, Err(e)),
        }
    }
    let mut hint_artist: Option<StreamArtist> = None;
    if let Some(id) = hint.as_ref() {
        svc.forget(EntityKind::Artist, id);
        if let Ok(full) = svc.artist(id).await {
            if shared_album(&full.albums, ours, keys) {
                return Found::for_artist(svc.as_ref(), full, false, true).await;
            }
            hint_artist = Some(full);
        }
    }
    // Artists only: one request in the service's background lane.
    let hits = match svc.search_kind(name, SearchKind::Artists).await {
        Ok(s) => s.artists,
        Err(e) => {
            if let Some(full) = hint_artist {
                return Found::for_artist(svc.as_ref(), full, false, false).await;
            }
            return Found::empty(service, Err(e));
        }
    };
    let key = artist_key(name);
    let exact: Vec<_> = hits
        .into_iter()
        .filter(|a| {
            let k = artist_key(&a.name);
            k == key || keys.contains(&k)
        })
        .take(CANDIDATES)
        .collect();
    let ambiguous = exact.len() > 1;
    for c in exact {
        if hint_artist.as_ref().is_some_and(|h| h.id == c.id) {
            if !ambiguous {
                let full = hint_artist.take().unwrap();
                return Found::for_artist(svc.as_ref(), full, false, false).await;
            }
            continue;
        }
        let full = match svc.artist(&c.id.id).await {
            Ok(full) => full,
            Err(_) if ambiguous => continue,
            Err(e) => return Found::empty(service, Err(e)),
        };
        let shared = shared_album(&full.albums, ours, keys);
        if shared || !ambiguous {
            return Found::for_artist(svc.as_ref(), full, false, shared).await;
        }
    }
    if !ambiguous
        && let Some(full) = hint_artist
    {
        return Found::for_artist(svc.as_ref(), full, false, false).await;
    }
    Found { ambiguous, ..Found::empty(service, Ok(Vec::new())) }
}

/// Lightweight top-tracks fallback (e.g. Deezer when primary services yield no
/// top tracks due to error, unsupported endpoint, or empty regional response).
/// Avoids fetching full album lists whenever `known` is present or search is
/// unambiguous, and returns any newly verified `RemoteId` so callers persist it.
async fn lookup_top_only(
    svc: Arc<dyn StreamService>,
    name: &str,
    ours: &[String],
    known: Option<String>,
    hint: Option<String>,
    keys: &[String],
) -> (Vec<StreamTrack>, Option<RemoteId>) {
    if let Some(id) = known {
        let tracks = svc.artist_top(&id).await.unwrap_or_default();
        return (tracks, None);
    }
    let hits = match svc.search_kind(name, SearchKind::Artists).await {
        Ok(s) => s.artists,
        Err(_) => {
            if let Some(id) = hint {
                let tracks = svc.artist_top(&id).await.unwrap_or_default();
                return (tracks, None);
            }
            return (Vec::new(), None);
        }
    };
    let key = artist_key(name);
    let exact: Vec<_> = hits
        .into_iter()
        .filter(|a| {
            let k = artist_key(&a.name);
            k == key || keys.contains(&k)
        })
        .take(CANDIDATES)
        .collect();
    if exact.len() == 1 {
        let tracks = svc.artist_top(&exact[0].id.id).await.unwrap_or_default();
        return (tracks, None);
    }
    if exact.is_empty() {
        if let Some(id) = hint {
            let tracks = svc.artist_top(&id).await.unwrap_or_default();
            return (tracks, None);
        }
        return (Vec::new(), None);
    }
    if ours.is_empty() {
        return (Vec::new(), None);
    }
    let mut tried_hint = None;
    if let Some(id) = hint
        && let Ok(full) = svc.artist(&id).await
    {
        if shared_album(&full.albums, ours, keys) {
            let tracks = svc.artist_top(&full.id.id).await.unwrap_or_default();
            return (tracks, Some(full.id));
        }
        tried_hint = Some(full.id);
    }
    for c in exact {
        if tried_hint.as_ref() == Some(&c.id) {
            continue;
        }
        let Ok(full) = svc.artist(&c.id.id).await else { continue };
        if shared_album(&full.albums, ours, keys) {
            let tracks = svc.artist_top(&full.id.id).await.unwrap_or_default();
            return (tracks, Some(full.id));
        }
    }
    (Vec::new(), None)
}

/// The discography of `artist` the library keeps from the last lookup
/// ([`Worker::load_discography`]), as the artist's page shows it: what is
/// missing from the library, credited to the artist, grouped and newest
/// first.
#[derive(Clone, Debug)]
pub struct KeptDiscography {
    /// When it was looked up (unix ms).
    pub at: UnixMs,
    /// Younger than [`REFRESH_MS`]: shown without asking again.
    pub fresh: bool,
    /// Why the services gave nothing, when they did not.
    pub error: Option<String>,
    pub missing: Vec<StreamAlbum>,
}

/// Stable play-count ranking of an artist's library tracks (usable from
/// background threads such as Mesh detail refresh without locking `Worker`).
pub(crate) fn ranked_artist_tracks_in(lib: &nikgob_library::Library, artist: ArtistId) -> Vec<TrackRow> {
    let mut tracks = lib.tracks_of_artist(artist, 0, 500).unwrap_or_default();
    let ids: Vec<_> = tracks.iter().map(|t| t.id).collect();
    let stats = lib.track_stats_many(&ids).unwrap_or_default();
    tracks.sort_by_key(|t| std::cmp::Reverse(stats.get(&t.id).map_or(0, |s| s.plays)));
    tracks
}

/// [`KeptDiscography`] of `artist`, if one was ever looked up.
pub fn kept_discography(lib: &nikgob_library::Library, artist: ArtistId) -> Option<KeptDiscography> {
    let (at, json) = lib.cache_get(&cache_key(artist)).ok().flatten()?;
    let c: Cached = serde_json::from_str(&json).ok()?;
    if !c.usable() {
        return None;
    }
    let now = nikgob_library::now_ms();
    let fresh = now - at < REFRESH_MS;
    let name = lib.get_artist(artist).ok().flatten().map(|a| a.name).unwrap_or_default();
    let keys = crate::artist_names::credit_keys(lib, artist, &name);
    let albums: Vec<StreamAlbum> = c.albums.iter().filter(|a| credited(a, &keys)).cloned().collect();
    let releases = lib.releases_of_artist(artist).unwrap_or_default();
    let ours: Vec<Have> = releases.iter().map(|r| (album_key(&r.release.title), r.release.year, r.release.release_type)).collect();
    let ids: HashSet<_> = releases.iter().map(|r| r.release.id).collect();
    let linked = |remote: &RemoteId| lib.release_by_remote(remote).ok().flatten().is_some_and(|r| ids.contains(&r));
    let missing = missing(&albums, &ours, linked).into_iter().cloned().collect();
    Some(KeptDiscography { at, fresh, error: c.error, missing })
}

impl Worker {
    /// Fills [`v::ArtistDetail::discography`] for the open artist: from the
    /// cache when it is younger than [`REFRESH_MS`] (and not `retry`), else
    /// asked of the services while the kept list (or the spinner) stays on
    /// the page.
    pub(crate) fn load_discography(&mut self, artist: ArtistId, retry: bool) {
        let spotify = self
            .service(Service::Spotify)
            .filter(|s| s.account().is_logged_in());
        let fallback = spotify.as_ref().and_then(|_| self.service(Service::Deezer));
        let first = spotify.or_else(|| self.service(Service::Deezer));
        let services: Vec<Arc<dyn StreamService>> =
            first.into_iter().chain(self.service(Service::Youtube)).collect();
        if services.is_empty() {
            self.publish_discography(artist, None, false);
            return;
        }
        let now = nikgob_library::now_ms();
        let cached = self.kept_cache(artist)
            .filter(|(at, c)| now - at < if c.partial { PARTIAL_TTL_MS } else { TTL_MS });
        // Opening an artist is an explicit request, even with background
        // enrichment disabled. Keep the last list visible during refresh.
        let cache_only = self.effective_offline();
        let fresh = cached.as_ref().is_some_and(|(at, _)| now - at < REFRESH_MS);
        let start = !cache_only && (retry || !fresh) && self.streaming.disco.loading.insert(artist);
        self.publish_discography(artist, cached.as_ref().map(|(_, c)| c), false);
        if !start {
            return;
        }
        let Some(a) = self.lib.get_artist(artist).ok().flatten() else {
            self.streaming.disco.loading.remove(&artist);
            self.publish_discography(artist, None, false);
            return;
        };
        let known = self.lib.external_ids(EntityKind::Artist, *artist.as_uuid()).unwrap_or_default();
        let hints = self.streaming.disco.hints.get(&artist).cloned().unwrap_or_default();
        let ours: Vec<String> = self
            .lib
            .releases_of_artist(artist)
            .unwrap_or_default()
            .iter()
            .map(|r| album_key(&r.release.title))
            .collect();
        let keys = crate::artist_names::credit_keys(&self.lib, artist, &a.name);
        let name = a.name;
        self.streaming.spawn_guarded(
            async move {
                let ids = |service| {
                    let mine = known.iter().find(|r| r.service == service).map(|r| r.id.clone());
                    let hint = hints.get(&service).map(|r| r.id.clone());
                    (mine, hint)
                };
                let mut found = Vec::new();
                for svc in services {
                    let (mine, hint) = ids(svc.service());
                    found.push(lookup(svc, &name, &ours, mine, hint, &keys).await);
                }
                let (fallback_top, fallback_matched) = if let Some(svc) = fallback
                    && found.iter().all(|f| f.top_tracks.is_empty())
                    && found.iter().any(|f| f.artist_top_needed)
                {
                    let (mine, hint) = ids(svc.service());
                    lookup_top_only(svc, &name, &ours, mine, hint, &keys).await
                } else {
                    (Vec::new(), None)
                };
                Msg::Disco(DiscoMsg {
                    artist,
                    found,
                    fallback_top,
                    fallback_matched,
                    aborted: false,
                })
            },
            move || {
                Msg::Disco(DiscoMsg {
                    artist,
                    found: Vec::new(),
                    fallback_top: Vec::new(),
                    fallback_matched: None,
                    aborted: true,
                })
            },
        );
    }

    pub(crate) fn disco_msg(&mut self, m: DiscoMsg) {
        let artist = m.artist;
        self.streaming.disco.loading.remove(&artist);
        if m.aborted {
            let cached = self.kept_cache(artist).map(|(_, c)| c);
            self.publish_discography(artist, cached.as_ref(), false);
            return;
        }
        let guest = self.is_guest();
        let mut albums = Vec::new();
        let mut top_tracks = Vec::new();
        let mut errors = Vec::new();
        let mut ok = false;
        let mut ambiguous = false;
        let mut image_changed = false;
        for f in m.found {
            if !guest
                && f.matched_now
                && let Some(remote) = &f.artist
            {
                log::info!("artist {artist} is {remote}");
                let _ = self.lib.set_external_id(EntityKind::Artist, remote, *artist.as_uuid());
            }
            if !guest && let Some(url) = &f.image {
                image_changed |= self.lib.set_stream_artist_image(artist, url).unwrap_or(false);
            }
            ambiguous |= f.ambiguous;
            top_tracks.extend(f.top_tracks);
            match f.albums {
                Ok(a) => {
                    ok = true;
                    albums.extend(a);
                }
                Err(e) => {
                    log::warn!("{}: discography of {artist}: {e}", f.service);
                    errors.push(format!("{}: {}", f.service.display_name(), error_text_in(&e, self.locale())));
                }
            }
        }
        if !guest && let Some(remote) = &m.fallback_matched {
            log::info!("artist {artist} is {remote}");
            let _ = self.lib.set_external_id(EntityKind::Artist, remote, *artist.as_uuid());
        }
        top_tracks.extend(m.fallback_top);
        let error = (!ok && !errors.is_empty()).then(|| errors.join("; "));
        let partial = ambiguous || !errors.is_empty();
        let mut cached = Cached { albums, top_tracks, error, partial };
        if !ok
            && partial
            && let Some((_, kept)) = self.kept_cache(artist).filter(|(_, k)| k.error.is_none())
        {
            // A refresh that failed keeps the list the page has (asked
            // again in an hour), not an error over it.
            cached = Cached { partial: true, ..kept };
        }
        if !guest {
            if !cached.usable() {
                let _ = self.lib.cache_drop(&cache_key(artist));
            } else if let Ok(json) = serde_json::to_string(&cached) {
                // A failure is kept too (no hammering), but `retry` skips it.
                let _ = self.lib.cache_put(&cache_key(artist), nikgob_library::now_ms(), &json);
            }
        }
        if !cached.top_tracks.is_empty() {
            self.streaming.disco.last_top = Some((artist, cached.top_tracks.clone()));
        }
        self.publish_discography(artist, Some(&cached), image_changed);
    }

    /// The last answer the library kept for `artist`, whatever its age.
    fn kept_cache(&self, artist: ArtistId) -> Option<(UnixMs, Cached)> {
        let (at, json) = self.lib.cache_get(&cache_key(artist)).ok().flatten()?;
        let cached: Cached = serde_json::from_str(&json).ok()?;
        cached.usable().then_some((at, cached))
    }

    /// Stable order for ties, shared with the initial library-only page.
    pub(crate) fn ranked_artist_tracks(&self, artist: ArtistId) -> Vec<TrackRow> {
        ranked_artist_tracks_in(&self.lib, artist)
    }

    /// Rebuilds unified `popular_tracks` (local favourites + cached service top
    /// tracks) for `artist` if service top tracks are available in memory or cache.
    pub(crate) fn rebuild_artist_popular_tracks(&mut self, artist: ArtistId) -> Option<Vec<v::SearchTrack>> {
        let top_tracks = self
            .streaming
            .disco
            .last_top
            .as_ref()
            .filter(|(id, tracks)| *id == artist && !tracks.is_empty())
            .map(|(_, tracks)| tracks.clone())
            .or_else(|| {
                self.kept_cache(artist)
                    .map(|(_, c)| c.top_tracks)
                    .filter(|t| !t.is_empty())
            })?;
        self.streaming.learn(&top_tracks);
        let ranked = self.ranked_artist_tracks(artist);
        Some(self.artist_popular_tracks(&ranked, &top_tracks))
    }

    /// Start with the listener's favourites, then follow the services'
    /// order. A song elsewhere in this artist's library still plays from
    /// the library, even when the service spells its credit differently.
    pub(crate) fn artist_popular_tracks(&mut self, ranked: &[TrackRow], top_tracks: &[StreamTrack]) -> Vec<v::SearchTrack> {
        let loc = self.locale();
        let mut rows = Vec::new();
        let mut shown = HashSet::new();
        for t in ranked {
            if shown.insert(t.id) {
                shown.extend(self.lib.recording_twins(t.id).unwrap_or_default());
                rows.push(v::SearchTrack::Library(self.res.track_in(t, loc)));
                if rows.len() == LOCAL_TOP {
                    break;
                }
            }
        }
        if top_tracks.is_empty() {
            return rows;
        }

        let by_id: HashMap<TrackId, _> = ranked.iter().map(|r| (r.id, r)).collect();
        let ranked_keys: Vec<(TitleKey, &TrackRow)> = ranked
            .iter()
            .filter_map(|t| {
                let k = title_key(&t.title);
                (!k.base.is_empty()).then_some((k, t))
            })
            .collect();
        let stream_slack = u64::from(nikgob_library::DURATION_SLACK_MS);
        let local_slack = u64::from(nikgob_library::SAME_RELEASE_DURATION_SLACK_MS);
        let mut remotes = HashSet::new();
        let mut isrcs = HashSet::new();
        let mut titles: Vec<(TitleKey, &str, Option<u64>)> = Vec::new();
        for t in top_tracks {
            let key = title_key(&t.title);
            if !remotes.insert(&t.id)
                || nikgob_library::normal_isrc(t.isrc.as_deref()).is_some_and(|id| !isrcs.insert(id))
                || (!key.base.is_empty()
                    && titles.iter().any(|(k, prev, ms)| {
                        same_popular_title(prev, k, &t.title, &key) && close_lengths(*ms, t.duration_ms, stream_slack)
                    }))
            {
                continue;
            }
            let (row, matched_rec) = self.stream_row_auto_matched(t);
            let linked = row.track;
            let mut twins = linked.and_then(|id| self.lib.recording_twins(id).ok()).unwrap_or_default();
            if let Some(mid) = matched_rec {
                if !twins.contains(&mid) {
                    twins.push(mid);
                }
                for tw in self.lib.recording_twins(mid).unwrap_or_default() {
                    if !twins.contains(&tw) {
                        twins.push(tw);
                    }
                }
            }
            // A direct link can point outside the page's first 500 rows.
            let extra = linked
                .filter(|id| row.in_library && !by_id.contains_key(id))
                .and_then(|id| self.lib.get_track_row(id).ok().flatten());
            let local = linked
                .iter()
                .chain(&twins)
                .find_map(|id| by_id.get(id).copied())
                .or(extra.as_ref())
                .or_else(|| {
                    ranked_keys.iter().find_map(|(local_key, local)| {
                        (same_popular_title(&local.title, local_key, &t.title, &key)
                            && close_lengths(local.duration_ms.map(u64::from), t.duration_ms, local_slack))
                        .then_some(*local)
                    })
                });
            titles.push((key, t.title.as_str(), t.duration_ms));
            if linked.is_some_and(|id| shown.contains(&id))
                || matched_rec.is_some_and(|id| shown.contains(&id))
                || local.is_some_and(|r| shown.contains(&r.id))
                || twins.iter().any(|id| shown.contains(id))
            {
                continue;
            }
            shown.extend(linked);
            shown.extend(matched_rec);
            shown.extend(twins);
            if let Some(local) = local {
                shown.insert(local.id);
                if linked != Some(local.id) {
                    shown.extend(self.lib.recording_twins(local.id).unwrap_or_default());
                }
                rows.push(v::SearchTrack::Library(self.res.track_in(local, loc)));
            } else {
                rows.push(v::SearchTrack::Stream(row));
            }
            if rows.len() == POPULAR {
                break;
            }
        }
        rows
    }

    fn discography_view(&self, artist: ArtistId, cached: &Cached) -> (v::DiscographyView, bool) {
        let guest = self.is_guest();
        let name = self.lib.get_artist(artist).ok().flatten().map(|a| a.name).unwrap_or_default();
        let keys = crate::artist_names::credit_keys(&self.lib, artist, &name);
        let albums: Vec<_> = cached.albums.iter().filter(|a| credited(a, &keys)).cloned().collect();
        let releases = self.lib.releases_of_artist(artist).unwrap_or_default();
        let ours: Vec<Have> = releases
            .iter()
            .map(|r| (album_key(&r.release.title), r.release.year, r.release.release_type))
            .collect();
        // A release hidden from the missing list can still give its
        // library card a cover. Prefer an explicit link over a title match.
        let ids: HashSet<_> = releases.iter().map(|r| r.release.id).collect();
        let mut linked = HashSet::new();
        let mut covered = HashSet::new();
        let mut changed = false;
        for a in &albums {
            let known = self.lib.release_by_remote(&a.id).ok().flatten().filter(|id| ids.contains(id));
            if known.is_some() {
                linked.insert(&a.id);
            }
            let Some(url) = a.cover_url.as_deref().filter(|url| nikgob_library::is_web_ref(url)) else { continue };
            let local = known.or_else(|| {
                let key = album_key(&a.title);
                ours.iter()
                    .position(|(k, y, t)| *k == key && stands_for(*t, *y, a))
                    .map(|i| releases[i].release.id)
            });
            // Keep the first service's web fallback, even when the
            // desktop has its own file for this release (skip in Guest mode).
            if !guest && let Some(id) = local.filter(|id| covered.insert(*id)) {
                changed |= self.lib.remember_release_web_cover(id, url).unwrap_or(false);
            }
        }
        let albums = missing(&albums, &ours, |id| linked.contains(id))
            .into_iter()
            .map(|a| self.album_card(a))
            .collect();
        (v::DiscographyView { loading: false, error: cached.error.clone(), albums }, changed)
    }

    fn publish_discography(&mut self, artist: ArtistId, cached: Option<&Cached>, image_changed: bool) {
        let (mut view, covers_changed) = cached.map(|c| self.discography_view(artist, c)).unwrap_or_default();
        if let Some(c) = cached {
            self.streaming.learn(&c.top_tracks);
            if !c.top_tracks.is_empty() {
                self.streaming.disco.last_top = Some((artist, c.top_tracks.clone()));
            }
        }
        if covers_changed || image_changed {
            self.res.invalidate();
        }
        if image_changed {
            self.res.invalidate_photos();
        }
        if self.state.read().artist.as_ref().is_none_or(|a| a.card.id != artist) {
            return;
        }
        view.loading = self.streaming.disco.loading.contains(&artist);
        let mut detail = None;
        let popular = cached.map(|c| {
            let ranked = self.ranked_artist_tracks(artist);
            if (covers_changed || image_changed)
                && let Some(a) = self.lib.get_artist(artist).ok().flatten()
            {
                let releases = self.lib.releases_of_artist(artist).unwrap_or_default();
                let top = &ranked[..ranked.len().min(LOCAL_TOP)];
                let liked = self.lib.is_liked(artist).unwrap_or(false);
                let loc = self.locale();
                detail = Some(self.res.artist_detail_in(&a, top, &releases, liked, loc));
            }
            self.artist_popular_tracks(&ranked, &c.top_tracks)
        });
        self.publish(|s| {
            if let Some(a) = s.artist.as_mut().filter(|a| a.card.id == artist) {
                if let Some(updated) = detail {
                    a.card.image = updated.card.image;
                    a.albums = updated.albums;
                    a.singles_eps = updated.singles_eps;
                    a.top_tracks = updated.top_tracks;
                }
                if let Some(rows) = popular {
                    a.popular_tracks = rows;
                }
                a.discography = view;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nikgob_core::model::{Artist, ArtistCredit, Release, Track};
    use nikgob_core::streaming::{ArtistRef, FakeService};

    fn test_worker() -> (Worker, tempfile::TempDir, crossbeam_channel::Receiver<crate::import::Internal>) {
        let dir = tempfile::tempdir().unwrap();
        let config = crate::RuntimeConfig {
            library: nikgob_library::Library::open_in_memory().unwrap(),
            library_dir: dir.path().to_path_buf(),
            prefs: v::Prefs::default(),
            prefs_path: None,
            settings_path: None,
            import: None,
            streams: Vec::new(),
        };
        let (tx, rx) = crossbeam_channel::unbounded();
        let worker = Worker::new(
            config,
            Box::new(crate::NullPlayback),
            Arc::new(parking_lot::RwLock::new(v::ViewState::default())),
            Arc::new(|| {}),
            tx,
        );
        (worker, dir, rx)
    }

    fn album(title: &str, year: i32, t: ReleaseType, n: u32) -> StreamAlbum {
        StreamAlbum {
            id: RemoteId::new(Service::Spotify, format!("a{n}")),
            title: title.into(),
            artists: Vec::new(),
            year: Some(year),
            release_date: None,
            release_type: t,
            cover_url: None,
            total_tracks: None,
            tracks: Vec::new(),
        }
    }

    #[test]
    fn missing_albums_are_deduplicated_grouped_and_newest_first() {
        let albums = vec![
            album("Single A", 2020, ReleaseType::Single, 1),
            album("Old", 1990, ReleaseType::Album, 2),
            album("New", 2015, ReleaseType::Album, 3),
            album("Owned", 2001, ReleaseType::Album, 4),
            album("Owned", 2010, ReleaseType::Album, 5), // a later re-release
            album("Best of", 2005, ReleaseType::Compilation, 6),
            album("new", 2016, ReleaseType::Album, 7), // the same on another service
            album("Linked", 1999, ReleaseType::Album, 8),
        ];
        let ours = vec![(album_key("Owned"), Some(2002), ReleaseType::Album)];
        let got: Vec<u32> = missing(&albums, &ours, |r| r.id == "a8")
            .iter()
            .map(|a| a.id.id[1..].parse().unwrap())
            .collect();
        assert_eq!(got, vec![3, 5, 2, 1, 6]);
    }

    /// A channel that merged two artists: only the albums credited to this
    /// one are offered. Its name in another script still matches, and so
    /// does an album with a guest beside it, or one without credits.
    #[test]
    fn only_albums_credited_to_the_artist_are_offered() {
        let credit = |title: &str, n: u32, names: &[&str]| StreamAlbum {
            artists: names.iter().map(|x| nikgob_core::streaming::ArtistRef::new(None, (*x).to_owned())).collect(),
            ..album(title, 2020, ReleaseType::Single, n)
        };
        let keys = vec![artist_key("gotlibgotlibgotlib")];
        assert!(credited(&credit("Own", 1, &["gotlibgotlibgotlib"]), &keys));
        assert!(!credited(&credit("Pop", 2, &["Готлиб"]), &keys));
        assert!(credited(&credit("Feat", 3, &["gotlibgotlibgotlib", "Guest"]), &keys));
        assert!(credited(&credit("Bare", 4, &[]), &keys));
        let kino = vec![artist_key("Кино")];
        assert!(credited(&credit("Группа крови", 5, &["Kino"]), &kino));
        assert!(!credited(&credit("Other", 6, &["Аквариум"]), &kino));

        // The names come from the library: its own, its Latin name.
        let lib = nikgob_library::Library::open_in_memory().unwrap();
        let a = lib.upsert_artist(&nikgob_core::model::Artist::new("藤澤慶昌")).unwrap();
        let latin = nikgob_library::LatinFound {
            name: Some("Yoshiaki Fujisawa".into()),
            source: "musicbrainz".into(),
            complete: true,
            ..nikgob_library::LatinFound::default()
        };
        lib.set_artist_latin(a.id, &latin).unwrap();
        let keys = crate::artist_names::credit_keys(&lib, a.id, &a.name);
        assert!(credited(&credit("OST", 7, &["Yoshiaki Fujisawa"]), &keys));
        assert!(credited(&credit("OST 2", 8, &["藤澤慶昌"]), &keys));
        assert!(!credited(&credit("Other", 9, &["Someone Else"]), &keys));
    }

    #[test]
    fn shared_collaboration_matches_combined_and_separate_credits() {
        let ours = [album_key("Heavy Metal 2")];
        let mut heavy = album("HEAVY METAL 2", 2024, ReleaseType::Album, 1);
        for names in [&["9mice, Kai Angel"][..], &["9mice & Kai Angel"], &["9mice", "Kai Angel"]] {
            heavy.artists = names.iter().map(|name| ArtistRef::new(None, *name)).collect();
            for artist in ["9mice", "Kai Angel"] {
                let keys = [artist_key(artist)];
                assert!(credited(&heavy, &keys));
                assert!(shared_album(std::slice::from_ref(&heavy), &ours, &keys));
            }
        }
        for sep in [" × ", " x ", " / ", "; ", "、", "，", " feat. ", " feat ", " ft. ", " Featuring "] {
            assert!(credit_matches_keys(&format!("9mice{sep}Kai Angel"), &[artist_key("Kai Angel")]));
        }
        assert!(!credit_matches_keys("9mice & Готлиб", &[artist_key("gotlibgotlibgotlib")]));
        assert!(!credit_matches_keys("9mice & Kai Angel", &[artist_key("Kai")]));
    }

    #[tokio::test]
    async fn lookup_selects_the_candidate_with_a_shared_release_before_asking_for_tracks() {
        let svc = Arc::new(FakeService::youtube()
            .with_new_release("kino", "heavy", "Heavy Metal 2", 30)
            .with_artist("other", "Кино"));
        let f = lookup(svc.clone(), "Кино", &[album_key("Heavy Metal 2")], None, None, &[artist_key("Kino")]).await;
        assert!(f.matched_now && f.image.is_some());
        assert_eq!(f.artist, Some(RemoteId::new(Service::Youtube, "yt-art-kino")));
        assert!(!f.top_tracks.is_empty());
        assert_eq!(svc.calls("artist_top"), 1);
    }

    #[tokio::test]
    async fn search_hint_skips_search_when_verified_and_checks_homonyms_when_unverified() {
        let svc = Arc::new(FakeService::youtube());
        let mut state = DiscoState::default();
        let artist = Artist::new("Кино").id;
        let remote = RemoteId::new(Service::Youtube, "yt-art-kino");
        state.record_hint(artist, remote.clone());
        let hint = state.hints[&artist][&Service::Youtube].id.clone();
        let keys = [artist_key("Кино")];
        let ours = [album_key("Группа крови")];
        // Verified by a shared release: skips search_kind and links.
        let f = lookup(svc.clone(), "Кино", &ours, None, Some(hint.clone()), &keys).await;
        assert!(f.matched_now && f.image.is_some());
        assert_eq!(f.artist, Some(remote));
        assert_eq!(svc.calls("search_kind"), 0);
        // Stale hint falls back to search_kind.
        let f = lookup(svc.clone(), "Кино", &ours, None, Some("stale".into()), &keys).await;
        assert!(f.matched_now);
        assert_eq!(svc.calls("search_kind"), 1);
        // Unverified hint (no shared album): falls through to search_kind to check
        // for homonyms, then keeps the hint as unambiguous fallback without linking.
        let f = lookup(svc.clone(), "Кино", &[], None, Some(hint), &keys).await;
        assert!(!f.matched_now && f.image.is_none() && f.artist.is_none());
        assert!(f.albums.is_ok_and(|v| !v.is_empty()) && !f.top_tracks.is_empty());
        assert_eq!(svc.calls("search_kind"), 2);
    }

    #[tokio::test]
    async fn unverified_search_hint_for_wrong_homonym_falls_through_to_candidates() {
        let svc = Arc::new(
            FakeService::youtube()
                .with_new_release("kino", "heavy", "Heavy Metal 2", 30)
                .with_artist("wrong", "Кино"),
        );
        let keys = [artist_key("Кино")];
        let ours = [album_key("Heavy Metal 2")];
        // Hint points to the wrong homonym ("yt-art-wrong", which lacks "Heavy Metal 2").
        let f = lookup(svc.clone(), "Кино", &ours, None, Some("yt-art-wrong".into()), &keys).await;
        assert!(f.matched_now, "must disambiguate to the real artist instead of trusting unverified hint");
        assert_eq!(f.artist, Some(RemoteId::new(Service::Youtube, "yt-art-kino")));
        assert_eq!(svc.calls("search_kind"), 1);
    }

    #[test]
    fn hints_cache_is_bounded_to_max_entries() {
        let mut state = DiscoState::default();
        let first = Artist::new("Artist 0").id;
        state.record_hint(first, RemoteId::new(Service::Youtube, "yt-0"));
        for i in 1..=(HINTS_MAX + 50) {
            let a = Artist::new(format!("Artist {i}")).id;
            state.record_hint(a, RemoteId::new(Service::Youtube, format!("yt-{i}")));
        }
        assert_eq!(state.hints.len(), HINTS_MAX);
        assert!(!state.hints.contains_key(&first), "oldest hint evicted");
    }

    #[test]
    fn ambiguous_names_do_not_leave_an_empty_success_in_the_cache() {
        let (mut worker, _dir, _) = test_worker();
        let artist = worker.lib.upsert_artist(&Artist::new("Кино")).unwrap().id;
        let svc = Arc::new(FakeService::youtube().with_artist("other", "Кино"));
        let f = worker.streaming.rt.block_on(lookup(svc.clone(), "Кино", &[], None, None, &[artist_key("Кино")]));
        assert!(f.ambiguous && f.albums.as_ref().is_ok_and(Vec::is_empty));
        assert_eq!(svc.calls("artist_top"), 0);
        let old = r#"{"albums":[],"error":null,"partial":false}"#;
        worker.lib.cache_put(&cache_key(artist), nikgob_library::now_ms(), old).unwrap();
        assert!(worker.kept_cache(artist).is_none());
        worker.disco_msg(DiscoMsg {
            artist,
            found: vec![f],
            fallback_top: Vec::new(),
            fallback_matched: None,
            aborted: false,
        });
        assert!(worker.lib.cache_get(&cache_key(artist)).unwrap().is_none());
    }

    #[test]
    fn artist_page_uses_deezer_only_when_the_primary_services_have_no_supported_top() {
        let (mut worker, _dir, rx) = test_worker();
        worker.state.write().prefs.net_bg_enrichment = false;
        let artist = worker.lib.upsert_artist(&Artist::new("Кино")).unwrap().id;
        let spotify = Arc::new(FakeService::spotify());
        let deezer = Arc::new(FakeService::deezer());
        worker.streams = vec![spotify.clone(), deezer.clone()];
        let receive = || {
            let msg = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
            let crate::import::Internal::Stream(Msg::Disco(d)) = msg else { panic!("expected discography") };
            d
        };
        worker.load_discography(artist, false);
        let msg = receive();
        assert_eq!(msg.found.len(), 1);
        assert!(!msg.fallback_top.is_empty());
        assert_eq!(deezer.calls("artist_top"), 1);
        worker.disco_msg(msg);
        let (_, cached) = worker.kept_cache(artist).unwrap();
        assert!(cached.albums.iter().all(|a| a.id.service == Service::Spotify));
        assert!(cached.top_tracks.iter().all(|t| t.id.service == Service::Deezer));

        worker.streams.push(Arc::new(FakeService::youtube()));
        worker.load_discography(artist, true);
        let msg = receive();
        assert!(msg.fallback_top.is_empty());
        assert!(msg.found.iter().any(|f| !f.top_tracks.is_empty()));
        assert_eq!(deezer.calls("artist_top"), 1);
    }

    #[test]
    fn popular_tracks_prefer_the_library_and_fold_recording_twins_and_stream_copies() {
        let (mut worker, _dir, _) = test_worker();
        let artist = worker.lib.upsert_artist(&Artist::new("Kai Angel")).unwrap();
        let credit = ArtistCredit::single(&artist.name, Some(artist.id));
        let mut ids = Vec::new();
        for title in ["First", "Second", "Third", "Fourth", "Fifth", "Sixth", "Twin"] {
            let mut t = Track::new(title, credit.clone());
            t.duration_ms = Some(180_000);
            ids.push(worker.lib.upsert_track(&t).unwrap().id);
        }
        worker.lib.link_recording(ids[0], ids[6], "manual").unwrap();
        let ranked = worker.ranked_artist_tracks(artist.id);
        let song = |id: &str, title: &str, secs: u64| {
            let mut t = StreamTrack::new(RemoteId::new(Service::Youtube, id), title);
            t.artists = vec![ArtistRef::new(None, "9mice & Kai Angel")];
            t.duration_ms = Some(secs * 1_000);
            t
        };
        let twin = song("twin", "Renamed", 180);
        worker.lib.set_external_id(EntityKind::Track, &twin.id, *ids[6].as_uuid()).unwrap();
        let mut new = song("new", "New", 180);
        new.isrc = Some("ZZFAK8800001".into());
        let mut other = song("other", "Other title", 210);
        other.id.service = Service::Deezer;
        other.isrc = Some("zz-fak-88-00001".into());
        let top = [
            song("first", "First", 185),
            twin,
            song("sixth", "Sixth", 185),
            new,
            song("new", "Different title", 240),
            other,
            song("again", "New (Remastered)", 183),
            song("live", "New (Live)", 180),
            song("long", "New", 186),
            song("last", "Last", 200),
            song("overflow", "Overflow", 210),
        ];
        let rows = worker.artist_popular_tracks(&ranked, &top);
        assert_eq!(rows.len(), 10);
        for (row, id) in rows.iter().zip(&ids[..6]) {
            assert!(matches!(row, v::SearchTrack::Library(r) if r.id == *id));
        }
        for (row, id) in rows[6..].iter().zip(["new", "live", "long", "last"]) {
            assert!(matches!(row, v::SearchTrack::Stream(r) if r.remote.id == id));
        }
    }

    #[test]
    fn cached_collaboration_fills_library_art_and_registers_tracks_for_playback() {
        let (mut worker, _dir, _) = test_worker();
        worker.streams.push(Arc::new(FakeService::deezer()));
        let artist = worker.lib.upsert_artist(&Artist::new("Kai Angel")).unwrap();
        let credit = ArtistCredit::single(&artist.name, Some(artist.id));
        let release = worker.lib.upsert_release(&Release::new("Heavy Metal 2", credit.clone())).unwrap();
        let mut t = Track::new("Local", credit);
        t.release_id = Some(release.id);
        worker.lib.upsert_track(&t).unwrap();
        let tracks = worker.ranked_artist_tracks(artist.id);
        let releases = worker.lib.releases_of_artist(artist.id).unwrap();
        let loc = worker.locale();
        let page = worker.res.artist_detail_in(&artist, &tracks, &releases, false, loc);
        assert!(page.albums[0].cover.is_none());
        worker.state.write().artist = Some(page);
        let mut heavy = album("HEAVY METAL 2", 2024, ReleaseType::Album, 1);
        heavy.artists = vec![ArtistRef::new(None, "9mice & Kai Angel")];
        let url = "https://fake.invalid/cover.jpg";
        heavy.cover_url = Some(url.into());
        let remote = RemoteId::new(Service::Deezer, "hit");
        let mut hit = StreamTrack::new(remote.clone(), "Remote");
        hit.artists = heavy.artists.clone();
        let cached = Cached { albums: vec![heavy], top_tracks: vec![hit], error: None, partial: false };
        worker.lib.cache_put(&cache_key(artist.id), nikgob_library::now_ms(), &serde_json::to_string(&cached).unwrap()).unwrap();
        worker.load_discography(artist.id, false);
        assert!(worker.streaming.known.contains_key(&remote));
        let state = worker.state.read();
        let page = state.artist.as_ref().unwrap();
        assert!(page.discography.albums.is_empty());
        assert_eq!(page.albums[0].cover, Some(v::Cover::web(url)));
        assert_eq!(page.top_tracks[0].cover, Some(v::Cover::web(url)));
        assert!(matches!(&page.popular_tracks[0], v::SearchTrack::Library(t) if t.cover == Some(v::Cover::web(url))));
        assert!(matches!(&page.popular_tracks[1], v::SearchTrack::Stream(t) if t.remote == remote));
    }

    /// An artist of the name with one of our releases among its albums is
    /// linked with its image; the only one of the name without one is shown,
    /// not linked, no image. A known id gives no image without one either.
    #[tokio::test]
    async fn an_artist_image_needs_a_shared_album() {
        let svc: Arc<dyn StreamService> = Arc::new(FakeService::spotify());
        let ours = vec![album_key("Группа крови")];
        let kino = vec![artist_key("Кино")];
        let f = lookup(svc.clone(), "Кино", &ours, None, None, &kino).await;
        assert!(f.matched_now && f.image.is_some());
        assert!(f.artist_top_needed && f.top_tracks.is_empty());
        let id = f.artist.expect("linked").id;
        let f = lookup(svc.clone(), "Кино", &ours, Some(id.clone()), None, &kino).await;
        assert!(f.image.is_some());

        let none = vec![album_key("Совсем другой альбом")];
        let f = lookup(svc.clone(), "Кино", &none, None, None, &kino).await;
        assert!(!f.matched_now && f.artist.is_none(), "not linked on the name alone");
        assert_eq!(f.image, None);
        assert!(f.albums.as_ref().is_ok_and(|a| !a.is_empty()), "its albums are shown");
        let f = lookup(svc.clone(), "Кино", &none, Some(id.clone()), None, &kino).await;
        assert_eq!(f.image, None, "a link proves nothing by itself");
        assert!(f.albums.is_ok_and(|a| !a.is_empty()));

        // A merged channel: the title it shares with ours is credited to
        // someone else, so it proves neither the link nor the image.
        let gotlib = vec![artist_key("gotlibgotlibgotlib")];
        let f = lookup(svc.clone(), "Кино", &ours, None, None, &gotlib).await;
        assert!(!f.matched_now && f.artist.is_none(), "not linked on someone else's album");
        assert_eq!(f.image, None);
        let f = lookup(svc, "Кино", &ours, Some(id), None, &gotlib).await;
        assert_eq!(f.image, None);
    }

    fn ids(got: Vec<&StreamAlbum>) -> Vec<u32> {
        got.iter().map(|a| a.id.id[1..].parse().unwrap()).collect()
    }

    /// The library has the single «Рисунки» that came out before the album
    /// «Рисунки»: the album is still missing from the page, and the single
    /// of a service is the library's. A single and an album of one title
    /// are two releases; a single and an EP of it, one (services file it
    /// either way).
    #[test]
    fn a_single_in_the_library_does_not_hide_the_album_of_its_title() {
        let albums = vec![
            album("Рисунки", 2023, ReleaseType::Single, 1),
            album("Рисунки", 2023, ReleaseType::Album, 2),
            album("Рисунки", 2023, ReleaseType::Ep, 3),
        ];
        let single = vec![(album_key("Рисунки"), Some(2023), ReleaseType::Single)];
        assert_eq!(ids(missing(&albums, &single, |_| false)), vec![2]);
        let whole = vec![(album_key("Рисунки"), Some(2023), ReleaseType::Album)];
        assert_eq!(ids(missing(&albums, &whole, |_| false)), vec![1]);
        assert_eq!(ids(missing(&albums, &[], |_| false)), vec![2, 1]);
        // The same single on another service is one.
        let twice = vec![album("Рисунки", 2023, ReleaseType::Single, 1), album("рисунки", 2023, ReleaseType::Single, 4)];
        assert_eq!(ids(missing(&twice, &[], |_| false)), vec![1]);
    }

    /// A year missing makes two releases of one title the same only when
    /// they are of one kind.
    #[test]
    fn a_missing_year_joins_only_releases_of_one_kind() {
        let mut undated = album("Рисунки", 2023, ReleaseType::Single, 1);
        undated.year = None;
        let albums = vec![undated, album("Рисунки", 2024, ReleaseType::Album, 2), album("Other", 2010, ReleaseType::Album, 3)];
        let ours = vec![(album_key("Other"), None, ReleaseType::Album), (album_key("Рисунки"), None, ReleaseType::Album)];
        // The undated album of the library is the service's album, not
        // its undated single.
        assert_eq!(ids(missing(&albums, &ours, |_| false)), vec![1]);
    }

    /// Within a year the newest comes first by the day it came out; one
    /// without a day stands after those of its year that have one.
    #[test]
    fn releases_of_a_year_stand_by_their_day() {
        let dated = |title: &str, n: u32, day: Option<&str>| {
            let mut a = album(title, 2026, ReleaseType::Single, n);
            a.release_date = day.map(str::to_owned);
            a
        };
        let albums = vec![
            dated("Завоз", 1, Some("2026-01-10")),
            dated("Opus", 2, Some("2026-09-02")),
            dated("VPN", 3, None),
            dated("CLAY", 4, Some("2026-05-20")),
            album("Репит", 2025, ReleaseType::Single, 5),
        ];
        assert_eq!(ids(missing(&albums, &[], |_| false)), vec![2, 4, 1, 3, 5]);
    }

    #[test]
    fn guest_discography_stays_strictly_read_only_while_populating_popular_tracks() {
        let (mut worker, _dir, rx) = test_worker();
        let artist = worker.lib.upsert_artist(&Artist::new("Кино")).unwrap();
        let credit = ArtistCredit::single(&artist.name, Some(artist.id));
        let release = worker.lib.upsert_release(&Release::new("Группа крови", credit.clone())).unwrap();
        let mut t = Track::new("Группа крови", credit);
        t.release_id = Some(release.id);
        t.duration_ms = Some(285_000);
        worker.lib.upsert_track(&t).unwrap();

        let ranked = worker.ranked_artist_tracks(artist.id);
        let releases = worker.lib.releases_of_artist(artist.id).unwrap();
        let loc = worker.locale();
        worker.state.write().artist = Some(worker.res.artist_detail_in(&artist, &ranked, &releases, false, loc));
        worker.state.write().mesh.this.scope = v::MeshScope::Guest;
        worker.streams.push(Arc::new(FakeService::youtube()));

        worker.load_discography(artist.id, false);
        let msg = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        let crate::import::Internal::Stream(Msg::Disco(d)) = msg else { panic!("expected discography") };
        worker.disco_msg(d);

        // Zero SQLite mutations occurred in Guest mode.
        assert_eq!(
            worker.lib.artist_by_remote(&RemoteId::new(Service::Youtube, "yt-art-kino")).unwrap(),
            None,
            "guest mode must not write external_id"
        );
        assert!(
            worker.lib.get_artist(artist.id).unwrap().unwrap().images.is_empty(),
            "guest mode must not write artist images"
        );
        assert!(
            worker.lib.cache_get(&cache_key(artist.id)).unwrap().is_none(),
            "guest mode must not write discography cache"
        );
        assert_eq!(
            worker.lib.meta_value(&format!("cache.release_web_cover.{}", release.id)).unwrap(),
            None,
            "guest mode must not write release web cover cache"
        );

        // UI still receives popular tracks and `rebuild_artist_popular_tracks`
        // reconstructs them from in-memory `last_top` even without a SQLite cache.
        let count_before = worker.state.read().artist.as_ref().unwrap().popular_tracks.len();
        assert!(count_before > 1, "guest view should still show streaming popular tracks");
        let rebuilt = worker.rebuild_artist_popular_tracks(artist.id).unwrap();
        assert_eq!(rebuilt.len(), count_before);
    }

    #[test]
    fn popular_tracks_fold_translit_and_dual_titles_but_keep_editions_and_unknown_durations() {
        use nikgob_core::model::{Codec, Source, SourceKind};
        let (mut worker, _dir, _) = test_worker();
        let artist = worker.lib.upsert_artist(&Artist::new("Кино")).unwrap();
        let credit = ArtistCredit::single(&artist.name, Some(artist.id));

        let mut local_ru = Track::new("Группа крови", credit.clone());
        local_ru.duration_ms = Some(285_000);
        let id_ru = worker.lib.upsert_track(&local_ru).unwrap().id;
        worker.lib.add_source(&Source::new(id_ru, SourceKind::LocalFile, "kino.flac", Codec::Flac)).unwrap();

        let mut local_jp = Track::new("夏子", credit.clone());
        local_jp.duration_ms = Some(212_800);
        let id_jp = worker.lib.upsert_track(&local_jp).unwrap().id;
        worker.lib.add_source(&Source::new(id_jp, SourceKind::LocalFile, "natsuko.flac", Codec::Flac)).unwrap();

        let mut local_exp = Track::new("Track (Explicit)", credit.clone());
        local_exp.duration_ms = Some(180_000);
        let id_exp = worker.lib.upsert_track(&local_exp).unwrap().id;

        let mut local_unk = Track::new("Unknown Len", credit);
        local_unk.duration_ms = Some(200_000);
        let _id_unk = worker.lib.upsert_track(&local_unk).unwrap().id;

        let ranked = worker.ranked_artist_tracks(artist.id);
        let song = |id: &str, title: &str, ms: Option<u64>| {
            let mut t = StreamTrack::new(RemoteId::new(Service::Youtube, id), title);
            t.artists = vec![ArtistRef::new(None, "Кино")];
            t.duration_ms = ms;
            t
        };
        let top = [
            // Folds against local "Группа крови" via translit.
            song("s-translit", "Gruppa krovi", Some(286_000)),
            // Folds against local "夏子" via dual title.
            song("s-dual", "夏子 - Natsuko", Some(213_000)),
            // Distinct edition qualifier: must NOT collapse into "Track (Explicit)".
            song("s-clean", "Track (Clean)", Some(180_000)),
            // Distinct language versions: both stay separate.
            song("s-ja", "Theme (Japanese Version)", Some(190_000)),
            song("s-en", "Theme (English Version)", Some(190_000)),
            // None duration must NOT wildcard-match known duration local track.
            song("s-none", "Unknown Len", None),
        ];
        let rows = worker.artist_popular_tracks(&ranked, &top);
        let stream_ids: Vec<&str> = rows
            .iter()
            .filter_map(|r| match r {
                v::SearchTrack::Stream(s) => Some(s.remote.id.as_str()),
                v::SearchTrack::Library(_) => None,
            })
            .collect();
        assert_eq!(stream_ids, vec!["s-clean", "s-ja", "s-en", "s-none"]);
        assert!(rows.iter().any(|r| matches!(r, v::SearchTrack::Library(t) if t.id == id_exp)));
    }

    #[test]
    fn deezer_fallback_triggers_on_primary_top_error_without_fetching_albums() {
        let (mut worker, _dir, rx) = test_worker();
        worker.state.write().prefs.net_bg_enrichment = false;
        let artist = worker.lib.upsert_artist(&Artist::new("Кино")).unwrap().id;
        let spotify = Arc::new(FakeService::spotify());
        let yt = Arc::new(FakeService::youtube());
        yt.fail_next("artist_top", 1);
        let deezer = Arc::new(FakeService::deezer());
        worker.streams = vec![spotify, yt, deezer.clone()];

        worker.load_discography(artist, false);
        let msg = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        let crate::import::Internal::Stream(Msg::Disco(d)) = msg else { panic!("expected discography") };
        assert!(!d.fallback_top.is_empty(), "deezer fallback must supply top tracks when primary fails");
        assert_eq!(deezer.calls("artist_top"), 1);
        assert_eq!(deezer.calls("artist"), 0, "unambiguous single Deezer hit skips full album fetch");
    }
}
