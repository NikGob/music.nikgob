//! Playback resolution beyond phase 1's source order: a track that only has
//! sources nobody can play right now (Spotify without its sound for this
//! account, a file that is gone) is looked up on YouTube Music in the
//! background — ISRC first, then "artist title" with the official song
//! preferred over a clip over an upload, a length within 3 s and the best
//! title match — and the hit is attached to the same track id as one more
//! source. A hit must be the same song of the same artist (any spelling
//! of its name): never a cover, a karaoke, a remix or another performer's
//! version; no
//! such hit is an honest «не нашёл» with «Найти песню…», not a cover. Misses are not asked again for days (kept in the library's
//! cache, so a restart does not ask either). The lookups ask one category
//! at a time: songs, videos only when no song fits (2 requests instead of
//! up to 11). The next one or two tracks of the queue are looked up ahead,
//! one after the other, so a Spotify-only track starts without waiting.
//!
//! A Deezer track (the catalogue has no sound) goes the same way. Deezer
//! lists album tracks without their ISRC, so a track that has none yet is
//! first asked of Deezer alone (`/track/{id}`, one request): the ISRC it
//! brings is kept on the track and makes the YouTube lookup exact.
//!
//! While YouTube Music is off (or gives no sound) and Spotify plays, the
//! track being played and the ones ahead are looked up on Spotify the same
//! way instead (ISRC, then "artist title", songs only), and the hit is
//! attached as a Spotify source. While Spotify plays, a track about to
//! start from YouTube Music (or to be looked up there) waits a moment for
//! its Spotify copy first (see [`super::prefer`]); one that starts from
//! YouTube Music all the same is looked up on Spotify in the background:
//! the play goes on, the next one is from Spotify. A Spotify lookup that
//! failed (the network, the login) is no miss: the track is asked again a
//! moment later. The stream analysis and saving from YouTube Music only
//! ever ask YouTube Music.
//!
//! A rate limit is not a miss: nothing is recorded, the lookups ahead wait
//! for the pause to end, and a track that waits for its lookup (Buffering)
//! is looked up again by itself when a pause of up to a minute ends («YouTube
//! Music просит подождать — продолжу сам»), at most three times. A longer
//! pause the service keeps is waited out as [`super::held`] says; one it
//! does not keep stops playback, and the toast says when to try again.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use nikgob_core::model::{SourceKind, TrackId};
use nikgob_core::streaming::{SearchKind, Service, StreamTrack, TrackKind};
use nikgob_metadata::text::{artist_key, search_artist, search_title, similarity};

use super::Msg;
use crate::Worker;
use crate::queue::Entry;

/// Lengths this far apart (ms) are another recording.
const SLACK_MS: u64 = 3_000;
/// A hit needs at least this title similarity (0..=1).
const MIN_TITLE: f64 = 0.7;
/// A hit needs this artist similarity (0..=1).
const MIN_ARTIST: f64 = 0.8;

/// What is looked up on YouTube Music for a track.
#[derive(Clone, Debug)]
pub(crate) struct ResolveQuery {
    pub(crate) title: String,
    pub(crate) artist: String,
    pub(crate) duration_ms: Option<u64>,
    pub(crate) isrc: Option<String>,
    /// Videos that did not play (age gate, region block): another
    /// candidate is picked instead.
    pub(crate) exclude: Vec<String>,
    /// Other names of the artist (its aliases, the credit's other names).
    pub(crate) aliases: Vec<String>,
    /// The title of its album, when known: a live or acoustic album tells
    /// the version its songs are, as a word in the title does.
    pub(crate) album: Option<String>,
}

impl ResolveQuery {
    /// The search text: "artist title" without release noise.
    pub(crate) fn text(&self) -> String {
        format!("{} {}", search_artist(&self.artist), search_title(&self.title))
    }
}

fn kind_rank(k: TrackKind) -> u8 {
    match k {
        TrackKind::Song => 0,
        TrackKind::Video => 1,
        TrackKind::Upload => 2,
    }
}

/// Title similarity of a hit to the wished title, over the forms each goes
/// by (a title in two scripts, "火星人 - Martian", matches either); a clip
/// titled "Artist - Title (…)" is also compared without its "Artist - ".
fn title_score(hit: &StreamTrack, want: &[String]) -> f64 {
    let mut got = nikgob_sources::text::title_keys(&hit.title);
    if let Some((_, rest)) = hit.title.split_once(" - ") {
        got.extend(nikgob_sources::text::title_keys(rest));
    }
    got.iter()
        .flat_map(|g| want.iter().map(move |w| similarity(g, w)))
        .fold(0.0, f64::max)
}

/// How much a hit is by the wished artist (0..=1): a credited artist alike
/// any of its names, or a clip titled "Artist - Title" by an uploader.
fn artist_score(hit: &StreamTrack, q: &ResolveQuery) -> f64 {
    let names: Vec<&str> = std::iter::once(q.artist.as_str())
        .chain(q.artist.split([',', '&']).map(str::trim))
        .chain(q.aliases.iter().map(String::as_str))
        .filter(|n| !n.is_empty())
        .collect();
    let keys: Vec<String> = names.iter().map(|n| artist_key(n)).filter(|k| !k.is_empty()).collect();
    let alike = |name: &str| -> f64 {
        if names.iter().any(|n| nikgob_core::names::same_name(n, name)) {
            return 1.0;
        }
        let k = artist_key(name);
        keys.iter().map(|w| similarity(&k, w)).fold(0.0, f64::max)
    };
    let credited = hit.artists.iter().map(|a| alike(&a.name)).fold(0.0, f64::max);
    let in_title = hit.title.split_once(" - ").map_or(0.0, |(head, _)| alike(head.trim()));
    credited.max(in_title)
}

/// Words of another recording of a song: a live take, a remix, an
/// acoustic or sped-up version, a karaoke, a cover. A remaster, a radio
/// edit or a featured artist is the same recording: not on the list.
const VERSION_WORDS: &[&str] = &[
    "live", "remix", "acoustic", "unplugged", "karaoke", "instrumental", "sped up", "speed up", "slowed",
    "nightcore", "cover", "piano version", "lofi", "lo-fi", "8-bit", "кавер", "караоке", "минус", "акустика",
    "カバー",
];

/// Words after a version word that make it a qualifier: «Live at
/// Wembley», «Acoustic Version», «Official Live Video», «Cover by …»,
/// «Club Remix feat. …».
/// A year, a sign or another version word after it does too («Live
/// 1985», «Slowed + Reverb», «Acoustic Live»).
const QUALIFIER_NEXT: &[&str] = &[
    "at", "in", "from", "version", "ver", "ver.", "mix", "remix", "edit", "session", "sessions", "recording",
    "performance", "video", "by", "на", "в", "feat", "feat.", "ft", "ft.", "featuring",
];

/// `part` (lowercase, trimmed: a bracket, a dash part) names the version
/// word `w` as a qualifier: the word closing it («(Live)», «(Club
/// Remix)», «(Guitar Cover)») or followed by «at», «version»… («(Live at
/// Wembley)», «(Karaoke Version)»); not a name the word is part of
/// («(Cover Me)», «Live Forever»).
fn qualifier(part: &str, w: &str) -> bool {
    part.match_indices(w).any(|(i, _)| {
        let rest = &part[i + w.len()..];
        if part[..i].chars().next_back().is_some_and(char::is_alphanumeric)
            || rest.starts_with(|c: char| c.is_alphanumeric() || c == '\'' || c == '’')
        {
            return false;
        }
        let rest = rest.trim_start();
        rest.is_empty()
            || rest.split_whitespace().next().is_some_and(|next| {
                next.starts_with(|c: char| !c.is_alphabetic()) || QUALIFIER_NEXT.contains(&next) || VERSION_WORDS.contains(&next)
            })
    })
}

/// A title ends with «`w` version» or «`w` ver.» outside brackets: «Song
/// karaoke version», «Song Live Ver.».
fn version_suffix(title: &str, w: &str) -> bool {
    let ends = |tail: &str| title == tail || title.ends_with(&format!(" {tail}"));
    if w.ends_with("version") {
        return ends(w);
    }
    ["version", "ver.", "ver"].iter().any(|v| ends(&format!("{w} {v}")))
}

/// The version words `text` names as a qualifier of its recording: in its
/// brackets as a qualifier phrase («(Live)», «[Remix]», «(Sped Up)»,
/// «(Karaoke Version)», «(Guitar Cover)»), in a dash part the same way
/// («- Live at Wembley», «- Acoustic Version»), or as a «… version» ending
/// («Song karaoke version»). `album`: the whole title may be one too
/// («Live at Leeds», «Live in Moscow»). A word inside an ordinary name is
/// none («Live Through This», «(Cover Me)», «Live Forever»). In the order
/// of [`VERSION_WORDS`].
pub(crate) fn version_marks(text: &str, album: bool) -> Vec<&'static str> {
    let mut marks: Vec<&'static str> = version_quals(text, album).into_iter().map(|(w, _)| w).collect();
    marks.dedup();
    marks
}

/// Words of a qualifier that name nothing of the recording.
const QUALIFIER_FILLER: &[&str] = &["version", "ver", "official", "video", "audio", "music", "the"];

/// A qualifier folded for comparing: its lowercase words, signs, brackets
/// and dash forms left out, a featured artist's part and the words that
/// name nothing («version», «official»…) too.
fn folded(phrase: &str) -> Vec<String> {
    let mut out = Vec::new();
    for w in phrase.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()) {
        if matches!(w, "feat" | "ft" | "featuring") {
            break;
        }
        if !QUALIFIER_FILLER.contains(&w) {
            out.push(w.to_owned());
        }
    }
    out
}

/// Each version word `text` names (see [`version_marks`]) with what its
/// qualifier names beyond the word, folded («(Live at Wembley)»: «live at
/// wembley»); `None` for a bare one («(Live)», «Karaoke Version»).
fn version_quals(text: &str, album: bool) -> Vec<(&'static str, Option<Vec<String>>)> {
    let lower = text.to_lowercase();
    let mut rest = String::with_capacity(lower.len());
    let mut brackets: Vec<String> = Vec::new();
    let mut body = String::new();
    let mut close: Option<char> = None;
    for c in lower.chars() {
        match close {
            Some(end) if c == end => {
                brackets.push(std::mem::take(&mut body));
                close = None;
                rest.push(' ');
            }
            Some(_) => body.push(c),
            None => match c {
                '(' => close = Some(')'),
                '[' => close = Some(']'),
                '【' => close = Some('】'),
                _ => rest.push(c),
            },
        }
    }
    if close.is_some() {
        brackets.push(body);
    }
    let rest = rest.replace(" – ", " - ").replace(" — ", " - ");
    let mut pieces = rest.split(" - ").map(str::trim);
    let first = pieces.next().unwrap_or("");
    let parts: Vec<&str> = pieces.chain(album.then_some(first)).collect();
    let mut out = Vec::new();
    for &w in VERSION_WORDS {
        let bare = folded(w);
        for phrase in brackets.iter().map(|b| b.trim()).chain(parts.iter().copied()).filter(|p| qualifier(p, w)) {
            let named = folded(phrase);
            out.push((w, (named != bare).then_some(named)));
        }
        if version_suffix(first, w) {
            out.push((w, None));
        }
    }
    out
}

/// The version words of a recording (its title's and its album's), each
/// with the qualifiers that name more than the word (empty when only bare
/// ones do).
fn quals_of(title: &str, album: Option<&str>) -> std::collections::BTreeMap<&'static str, Vec<Vec<String>>> {
    let mut quals: std::collections::BTreeMap<&'static str, Vec<Vec<String>>> = std::collections::BTreeMap::new();
    let all = version_quals(title, false).into_iter().chain(album.map(|a| version_quals(a, true)).unwrap_or_default());
    for (w, named) in all {
        let names = quals.entry(w).or_default();
        names.extend(named);
    }
    quals
}

/// A hit is another recording of the song than the wish (a live take, a
/// remix, a karaoke, an acoustic or sped-up version, a cover): the two do
/// not name the same version words in their titles and albums, either
/// way (a live wish is never its studio song, nor the studio song a live
/// one). Where both name what the version is, that must agree too, in any
/// spelling («Live at Wembley» is not «Live at Leeds», «Club Remix» not
/// «Dub Remix»; one may say more than the other: «Live at Wembley 1986»).
/// A bare one against a named one («(Live)», «(Live at Leeds)») is the
/// same only when both lengths are known and fit.
fn other_version(hit: &StreamTrack, q: &ResolveQuery) -> bool {
    let a = quals_of(&hit.title, hit.album.as_ref().map(|a| a.title.as_str()));
    let b = quals_of(&q.title, q.album.as_deref());
    if !a.keys().eq(b.keys()) {
        return true;
    }
    let within = |n: &Vec<String>, m: &Vec<String>| n.iter().all(|w| m.contains(w));
    let lengths_fit = matches!((hit.duration_ms, q.duration_ms), (Some(x), Some(y)) if x.abs_diff(y) <= SLACK_MS);
    a.values().zip(b.values()).any(|(x, y)| match (x.is_empty(), y.is_empty()) {
        (true, true) => false,
        (false, false) => !x.iter().any(|n| y.iter().any(|m| within(n, m) || within(m, n))),
        _ => !lengths_fit,
    })
}

/// The best YouTube hit for `q`, if any is the song: playable, not refused,
/// the length within 3 s, the title alike, by the artist, not another
/// version.
pub(crate) fn pick_youtube(hits: &[StreamTrack], q: &ResolveQuery) -> Option<StreamTrack> {
    let want = nikgob_sources::text::title_keys(&q.title);
    let mut ranked: Vec<(u8, f64, &StreamTrack)> = hits
        .iter()
        .filter(|h| h.playable && !q.exclude.contains(&h.id.id))
        .filter(|h| match (h.duration_ms, q.duration_ms) {
            (Some(a), Some(b)) => a.abs_diff(b) <= SLACK_MS,
            _ => true,
        })
        .filter(|h| !other_version(h, q))
        .filter_map(|h| {
            let title = title_score(h, &want);
            if title < MIN_TITLE {
                return None;
            }
            let artist = artist_score(h, q);
            if artist < MIN_ARTIST {
                return None;
            }
            Some((kind_rank(h.kind), title + 0.3 * artist, h))
        })
        .collect();
    ranked.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.total_cmp(&a.1)));
    ranked.first().map(|(.., h)| (*h).clone())
}

/// The hit of an ISRC lookup: the recording itself, whoever YouTube
/// credits it to (an artist in another script), if its length fits and it
/// is not another version.
fn pick_isrc(hit: &StreamTrack, q: &ResolveQuery) -> bool {
    hit.playable
        && !q.exclude.contains(&hit.id.id)
        // The ISRC is the recording: only a version word the hit adds
        // (a remix filed under the song) is refused.
        && version_marks(&hit.title, false).iter().all(|w| version_marks(&q.title, false).contains(w))
        && match (hit.duration_ms, q.duration_ms) {
            (Some(a), Some(b)) => a.abs_diff(b) <= SLACK_MS,
            _ => title_score(hit, &nikgob_sources::text::title_keys(&q.title)) >= MIN_TITLE,
        }
}

/// Tracks to look up ahead in the queue.
const AHEAD: usize = 2;
/// Library cache key of a lookup on `via` that found nothing.
pub(super) fn miss_key(track: TrackId, via: Service) -> String {
    match via {
        Service::Spotify => format!("sp_miss.{track}"),
        _ => format!("yt_miss.{track}"),
    }
}

/// Re-lookups of a waiting track after rate limits.
const LIMIT_RETRIES: u32 = 3;
/// The pause assumed when YouTube Music does not say how long it is.
const UNKNOWN_PAUSE: Duration = Duration::from_secs(30);
/// How long a miss keeps a track the user plays from being looked up again.
pub(super) const PLAYED_MISS_TTL: Duration = Duration::from_secs(10 * 60);

/// A lookup's answer: the hit (or none), or `Err(retry_after)` when the
/// service rate-limited it.
pub(crate) type Lookup = Result<Option<StreamTrack>, Option<Duration>>;

/// Rate-limit state and per-service in-flight tracking of lookups.
#[derive(Default)]
pub(crate) struct ResolveLimit {
    /// No lookup ahead starts before this.
    until: Option<Instant>,
    /// Re-lookups of the waiting track so far, per service.
    retries: HashMap<(TrackId, Service), u32>,
    /// Active lookups in flight, keyed by `(TrackId, Service)` so concurrent
    /// lookups on different services (e.g. Spotify and YouTube) never block
    /// or suppress each other.
    in_flight: HashSet<(TrackId, Service)>,
    /// Scheduled rate-limit retry timers currently pending, per `(TrackId, Service)`.
    retrying: HashSet<(TrackId, Service)>,
}

/// Songs, then videos only when no song fits (YouTube Music: Spotify
/// has songs only); a rate limit stops it. Another failure of a search
/// (the network, the login) sets `failed`: nothing found then is no
/// answer of the catalogue.
async fn songs_then_videos(
    yt: &dyn nikgob_core::streaming::StreamService,
    text: &str,
    keep: &(dyn Fn(&StreamTrack) -> bool + Sync),
    q: &ResolveQuery,
    failed: &mut bool,
) -> Lookup {
    let who = yt.service().display_name();
    let kinds: &[SearchKind] = if yt.service() == Service::Youtube {
        &[SearchKind::Songs, SearchKind::Videos]
    } else {
        &[SearchKind::Songs]
    };
    for &kind in kinds {
        match yt.search_kind(text, kind).await {
            Ok(r) => {
                let hits: Vec<StreamTrack> = r.tracks.into_iter().filter(|t| keep(t)).collect();
                if let Some(hit) = pick_youtube(&hits, q) {
                    return Ok(Some(hit));
                }
            }
            Err(e @ nikgob_core::streaming::StreamError::RateLimited { retry_after }) => {
                log::warn!("{who} lookup of {text}: {e}");
                return Err(retry_after);
            }
            Err(e) => {
                log::warn!("{who} lookup of {text}: {e}");
                *failed = true;
            }
        }
    }
    Ok(None)
}

/// "artist title" first; when that finds nothing, the title alone (the
/// artist is checked on every hit). A rate limit is `None` too.
pub(crate) async fn search_youtube(
    yt: &dyn nikgob_core::streaming::StreamService,
    q: &ResolveQuery,
) -> Option<StreamTrack> {
    lookup_youtube(yt, q).await.ok().flatten()
}

/// The Deezer catalogue and the id of a track there.
pub(super) type IsrcSource = (std::sync::Arc<dyn nikgob_core::streaming::StreamService>, String);

/// What a lookup came to.
#[derive(Clone, Debug)]
pub(crate) enum Found {
    /// The song.
    Hit(StreamTrack),
    /// Every request answered and none was the song: the catalogue has it
    /// not (kept for days).
    Miss,
    /// A rate limit (and the pause the service asked for).
    Limited(Option<Duration>),
    /// A request failed otherwise (the network, the login): nothing is
    /// known, it is asked again soon.
    Failed,
}

/// Looks `q` up on `svc`: a Deezer track without its ISRC asks Deezer
/// for it first (the full track comes back too), then the ISRC, then
/// "artist title". A request that failed (other than a rate limit or a
/// Deezer track that is gone) makes nothing found [`Found::Failed`].
pub(super) async fn look_up(
    svc: std::sync::Arc<dyn nikgob_core::streaming::StreamService>,
    mut q: ResolveQuery,
    deezer: Option<IsrcSource>,
) -> (Found, Option<Box<StreamTrack>>) {
    let mut filled = None;
    let mut failed = false;
    if let Some((dz, id)) = deezer {
        match dz.track(&id).await {
            Ok(full) => {
                q.isrc = full.isrc.clone();
                filled = Some(Box::new(full));
            }
            Err(e) => {
                log::info!("deezer: no ISRC for {id}: {e}");
                failed |= !matches!(e, nikgob_core::streaming::StreamError::Unavailable);
            }
        }
    }
    if let Some(isrc) = &q.isrc {
        match svc.find_isrc(isrc).await {
            Ok(Some(hit)) if pick_isrc(&hit, &q) => return (Found::Hit(hit), filled),
            Ok(_) => {}
            Err(nikgob_core::streaming::StreamError::RateLimited { retry_after }) => {
                return (Found::Limited(retry_after), filled);
            }
            Err(e) => {
                log::warn!("{} ISRC lookup of {isrc}: {e}", svc.service().display_name());
                failed = true;
            }
        }
    }
    let found = match lookup_noting(svc.as_ref(), &q, &mut failed).await {
        Ok(Some(hit)) => Found::Hit(hit),
        Err(retry_after) => Found::Limited(retry_after),
        Ok(None) if failed => Found::Failed,
        Ok(None) => Found::Miss,
    };
    (found, filled)
}

/// [`search_youtube`] telling a rate limit apart.
async fn lookup_youtube(yt: &dyn nikgob_core::streaming::StreamService, q: &ResolveQuery) -> Lookup {
    lookup_noting(yt, q, &mut false).await
}

/// [`lookup_youtube`] noting a failed request in `failed`.
async fn lookup_noting(yt: &dyn nikgob_core::streaming::StreamService, q: &ResolveQuery, failed: &mut bool) -> Lookup {
    if let Some(hit) = songs_then_videos(yt, &q.text(), &|_| true, q, failed).await? {
        return Ok(Some(hit));
    }
    songs_then_videos(yt, &search_title(&q.title), &|_| true, q, failed).await
}

/// Machine-readable Spotify error prefixes matching `nikgob_spotify::audio::TAG_*`.
const SPOTIFY_TAG_PREMIUM_REQUIRED: &str = "[spotify:premium_required]";
const SPOTIFY_TAG_NOT_LOGGED_IN: &str = "[spotify:not_logged_in]";
const SPOTIFY_TAG_UNAVAILABLE: &str = "[spotify:unavailable]";

/// Why a stream did not play, from the engine's error text, as the user
/// reads it ("ARISTOCRAT: <this>"), and the settings row that helps, if
/// one does (the toast's "Sign in" / «Войти»), localized explicitly for `loc`.
pub(crate) fn failure_text_in(
    message: &str,
    youtube_signed_in: bool,
    service: Option<Service>,
    loc: nikgob_core::i18n::Locale,
) -> (String, Option<nikgob_view::SettingLink>) {
    use nikgob_core::i18n::activity::{fmt_no_connection_in, fmt_rate_limited_in};
    use nikgob_core::i18n::{activity_in, errors_in};
    use nikgob_view::SettingLink;
    let err = errors_in(loc);
    let s = activity_in(loc);
    let m = message.to_lowercase();
    if message.contains(SPOTIFY_TAG_PREMIUM_REQUIRED) {
        (err.spotify_need_premium.into(), None)
    } else if service == Some(Service::Spotify) && message.contains(SPOTIFY_TAG_NOT_LOGGED_IN) {
        // Spotify's sound needs its playback login.
        (err.spotify_enable_playback.into(), Some(SettingLink::SpotifyPlayback))
    } else if message.contains(SPOTIFY_TAG_UNAVAILABLE) {
        (err.spotify_unavailable.into(), None)
    } else if m.contains("age-restricted") {
        if youtube_signed_in {
            (s.yt_age_signed_in.into(), None)
        } else {
            (s.yt_age_sign_in.into(), Some(SettingLink::Youtube))
        }
    } else if m.contains("drm") {
        (s.sc_drm.into(), None)
    } else if m.contains("blocked in this region") {
        (s.region_blocked.into(), None)
    } else if m.contains("premium") {
        (err.spotify_need_premium.into(), None)
    } else if m.contains("rate limited") {
        // Playback goes on with the next track; this one waits for the user.
        let who = service.map_or(s.the_service, Service::display_name);
        (fmt_rate_limited_in(loc, who), None)
    } else if m.contains("not available") || m.contains("недоступ") {
        (err.spotify_unavailable.into(), None)
    } else if service == Some(Service::Youtube) && (m.contains("refused") || m.contains("http 403")) {
        // Every client of the player was asked (see nikgob_youtube::player):
        // YouTube's, not the video's.
        (s.yt_refusing_audio.into(), None)
    } else if let Some(svc) = service
        && (m.contains("network") || m.contains("stalled") || m.contains("timed out"))
    {
        // Any service's outage says so (a SoundCloud read that waited too
        // long, Spotify's fetch).
        let who = if svc == Service::Youtube { "YouTube" } else { svc.display_name() };
        (fmt_no_connection_in(loc, who), None)
    } else if service == Some(Service::Spotify) && (m.contains("включи воспроизведение") || m.contains("not logged in")) {
        // Spotify's sound needs its playback login.
        (err.spotify_enable_playback.into(), Some(SettingLink::SpotifyPlayback))
    } else {
        (s.could_not_play.into(), None)
    }
}

/// Whether a stream's error text says the video itself does not play
/// (another copy of the song may).
pub(crate) fn video_refused(message: &str) -> bool {
    let m = message.to_lowercase();
    ["age-restricted", "blocked in this region", "not available"]
        .iter()
        .any(|k| m.contains(k))
}

impl Worker {
    /// Videos refused lately (see [`Self::stream_failed`]).
    pub(crate) fn refused_videos(&mut self) -> Vec<String> {
        self.streaming
            .refused
            .retain(|_, at| at.elapsed() < super::REFUSED_TTL);
        self.streaming.refused.keys().cloned().collect()
    }

    /// The playing source of `track` did not open: a YouTube video that
    /// is refused (age gate, region block, gone) is set aside, so the next
    /// lookup picks another copy of the song; the reason is kept for the
    /// toast if none plays. Whether the failure was the video's: anything
    /// else of YouTube (stream URLs refused by every client of the player,
    /// no connection) fails the other copies the same way, so they are not
    /// tried.
    pub(crate) fn stream_failed(&mut self, track: TrackId, source: nikgob_core::model::SourceId, message: &str) -> bool {
        let Some(src) = self.lib.get_source(source).ok().flatten() else { return true };
        let signed_in = self
            .service(Service::Youtube)
            .is_some_and(|y| y.account().is_logged_in());
        let why = failure_text_in(message, signed_in, src.kind.service(), self.locale());
        log::info!("{track}: {} source {} failed: {message}", src.kind.as_str(), src.locator);
        self.streaming.failures.insert(track, why);
        if src.kind == SourceKind::Youtube && !video_refused(message) {
            return false;
        }
        if src.kind == SourceKind::Youtube {
            self.streaming.refused.insert(src.locator.clone(), Instant::now());
            if let Err(e) = self.lib.set_source_available(source, false) {
                log::warn!("setting aside the YouTube copy of {track}: {e}");
            }
        }
        true
    }

    /// The track can be looked up on YouTube Music: YouTube is on, the
    /// track has no YouTube source yet, and it did not miss recently.
    pub(crate) fn can_resolve(&mut self, track: TrackId) -> bool {
        let ttl = self.streaming.schedule.miss_ttl;
        self.can_resolve_within(track, ttl)
    }

    /// [`Self::can_resolve`] with a miss older than `ttl` forgotten.
    fn can_resolve_within(&mut self, track: TrackId, ttl: Duration) -> bool {
        self.can_resolve_on(track, ttl, Service::Youtube)
    }

    /// A track the user plays can be looked up now (on YouTube Music, or
    /// on Spotify while YouTube Music is off), or is being looked up.
    pub(crate) fn can_look_up(&mut self, track: TrackId) -> bool {
        self.play_lookup(track, PLAYED_MISS_TTL).is_some()
    }

    /// Whether a lookup for `track` on `via` is currently in flight.
    pub(super) fn is_resolving_on(&self, track: TrackId, via: Service) -> bool {
        self.streaming.resolve_limit.in_flight.contains(&(track, via))
    }

    /// Whether a rate-limit retry timer for `track` on `via` is currently pending.
    pub(super) fn is_retrying_on(&self, track: TrackId, via: Service) -> bool {
        self.streaming.resolve_limit.retrying.contains(&(track, via))
    }

    fn active_resolve_service(&self, track: TrackId) -> Option<Service> {
        if self.is_resolving_on(track, Service::Youtube) {
            Some(Service::Youtube)
        } else if self.is_resolving_on(track, Service::Spotify) {
            Some(Service::Spotify)
        } else {
            self.streaming
                .resolve_limit
                .in_flight
                .iter()
                .find(|(t, _)| *t == track)
                .map(|(_, s)| *s)
        }
    }

    /// Where a track that plays from nothing now is looked up: YouTube
    /// Music, or Spotify while YouTube Music is off or silent (see the
    /// module docs). `None` when neither can be asked.
    pub(super) fn play_lookup(&mut self, track: TrackId, ttl: Duration) -> Option<Service> {
        if self.service(Service::Youtube).is_some() && self.has_audio(Service::Youtube) {
            return self.can_resolve_on(track, ttl, Service::Youtube).then_some(Service::Youtube);
        }
        self.can_resolve_on(track, ttl, Service::Spotify).then_some(Service::Spotify)
    }

    /// The track can be looked up on `via`: it is on and plays, the track
    /// has no copy there yet, and it did not miss there within `ttl`.
    pub(super) fn can_resolve_on(&mut self, track: TrackId, ttl: Duration, via: Service) -> bool {
        if self.effective_offline() {
            return false;
        }
        if self.service(via).is_none() || !self.has_audio(via) {
            return false;
        }
        if self.is_resolving_on(track, via) {
            return true;
        }
        let ttl = ttl.as_millis() as i64;
        let now = nikgob_library::now_ms();
        let missed = match self.streaming.misses.get(&(track, via)) {
            Some(at) => Some(*at),
            None => self
                .lib
                .cache_get(&miss_key(track, via))
                .ok()
                .flatten()
                .map(|(at, _)| at),
        };
        if let Some(at) = missed {
            if now - at < ttl {
                self.streaming.misses.insert((track, via), at);
                return false;
            }
            self.streaming.misses.remove(&(track, via));
        }
        let kind = if via == Service::Spotify { SourceKind::Spotify } else { SourceKind::Youtube };
        let has_copy = self.lib.sources_of_track(track).unwrap_or_default().iter().any(|s| {
            s.kind == kind && s.available && s.trashed_at.is_none()
        });
        !has_copy && self.lib.get_track(track).ok().flatten().is_some()
    }

    /// Every name of the track's artists the library knows: the credited
    /// names, the artists' own names and their aliases.
    pub(crate) fn artist_names(&self, t: &nikgob_core::model::Track) -> Vec<String> {
        let ids: Vec<nikgob_core::model::ArtistId> = t.artist_credit.0.iter().filter_map(|p| p.artist_id).collect();
        let mut out: Vec<String> = t.artist_credit.0.iter().map(|p| p.name.clone()).collect();
        for id in &ids {
            if let Some(a) = self.lib.get_artist(*id).ok().flatten() {
                out.push(a.name);
            }
        }
        // Only the credited artists' aliases (it runs on the player's loop).
        out.extend(self.lib.aliases_of(&ids).unwrap_or_default());
        out.sort();
        out.dedup();
        out
    }

    /// The Deezer id of a track that has no ISRC yet, and the catalogue to
    /// ask it of (see the module docs).
    pub(crate) fn isrc_source(&self, track: TrackId) -> Option<(std::sync::Arc<dyn nikgob_core::streaming::StreamService>, String)> {
        let dz = self.service(Service::Deezer)?;
        let id = self
            .lib
            .external_ids(nikgob_core::streaming::EntityKind::Track, *track.as_uuid())
            .unwrap_or_default()
            .into_iter()
            .find(|r| r.service == Service::Deezer)?
            .id;
        Some((dz, id))
    }

    /// Starts the YouTube lookup of `track` (once). Returns `true` when a
    /// YouTube lookup is now in flight (either already running or freshly spawned).
    pub(crate) fn begin_resolve(&mut self, track: TrackId) -> bool {
        self.begin_resolve_on(track, Service::Youtube)
    }

    /// What `track` is looked up by, and the Deezer track to ask its ISRC
    /// of when it has none.
    pub(super) fn lookup_of(&mut self, track: TrackId) -> Option<(ResolveQuery, Option<IsrcSource>)> {
        let t = self.lib.get_track(track).ok().flatten()?;
        let q = ResolveQuery {
            title: t.title.clone(),
            artist: t.artist_credit.display(),
            duration_ms: t.duration_ms.map(u64::from),
            isrc: t.isrc.clone(),
            exclude: self.refused_videos(),
            aliases: self.artist_names(&t),
            album: t.release_id.and_then(|r| self.lib.get_release(r).ok().flatten()).map(|r| r.title),
        };
        let deezer = if q.isrc.is_none() { self.isrc_source(track) } else { None };
        Some((q, deezer))
    }

    /// Starts the lookup of `track` on `via` (once per `(track, via)`).
    /// Returns `true` when a lookup on `via` is in flight, or `false` if it
    /// could not be started (offline, service disabled, or track missing).
    fn begin_resolve_on(&mut self, track: TrackId, via: Service) -> bool {
        if self.is_resolving_on(track, via) {
            return true;
        }
        if self.effective_offline() {
            return false;
        }
        let Some(yt) = self.service(via) else { return false };
        let Some((q, deezer)) = self.lookup_of(track) else {
            if via == Service::Youtube
                && let Some(item) = self.streaming.save_after_resolve.remove(&track)
            {
                self.fail_youtube_save_resolve(item, None, false);
            }
            return false;
        };
        self.streaming.resolve_limit.in_flight.insert((track, via));
        self.streaming.resolving.insert(track);
        self.streaming.resolve_via.insert(track, via);
        log::info!("looking up {} on {}", q.text(), via.display_name());
        self.streaming.spawn(async move {
            let (found, filled) = look_up(yt, q, deezer).await;
            Msg::Resolved { track, via, found, filled }
        });
        true
    }

    /// The full Deezer track of a library track came (with its ISRC): the
    /// ISRC fills the track's empty one.
    pub(crate) fn isrc_filled(&mut self, track: TrackId, full: &StreamTrack) {
        if full.isrc.is_none() {
            return;
        }
        self.streaming.learn(std::slice::from_ref(full));
        if let Err(e) = self.lib.attach_stream_source(track, full) {
            log::warn!("keeping the ISRC of {track}: {e}");
        }
    }

    /// `e` has nothing playable now but can be looked up: it waits
    /// (Buffering) for the lookup instead of being skipped.
    pub(crate) fn wait_for_youtube(&mut self, e: Entry) -> bool {
        if self.effective_offline() {
            return false;
        }
        // A track being played is looked up again unless it was missed just
        // now: a miss of a lookup ahead (or of a search that failed) must
        // not keep it silent for days.
        let Some(via) = self.play_lookup(e.track, PLAYED_MISS_TTL) else {
            return false;
        };
        self.begin_resolve_on(e.track, via);
        self.playback.stop();
        self.playing = Some(e);
        self.playing_source = None;
        self.restarted = None;
        self.status = nikgob_view::Status::Buffering;
        // A copy that failed mid-track: the one found goes on from there.
        self.position = self.failover.filter(|(id, _)| *id == e.id).map_or(std::time::Duration::ZERO, |(_, at)| at);
        self.position_at = Instant::now();
        self.rate = 1.0;
        self.publish_now_playing();
        true
    }

    /// [`nikgob_view::Command::PlayFromYoutube`]: the playing track goes on
    /// from where it is on its YouTube Music copy, its other sources set
    /// aside for this play. Without a copy one is looked up (and attached,
    /// so the next time it is there at once); meanwhile it waits as a
    /// stream does. Nothing changes when YouTube Music cannot play now or
    /// missed the song a moment ago.
    pub(crate) fn play_from_youtube(&mut self) {
        if self.effective_offline() {
            self.toast_err(nikgob_core::i18n::mobile_in(self.locale()).offline_cannot_play_toast, None);
            return;
        }
        let Some(e) = self.playing else { return };
        if self.playing_source.is_some_and(|(_, kind)| kind == SourceKind::Youtube) {
            return;
        }
        let sources = self.lib.sources_of_track(e.track).unwrap_or_default();
        let copy = self.has_audio(Service::Youtube)
            && sources.iter().any(|s| s.kind == SourceKind::Youtube && s.available && s.trashed_at.is_none());
        if !copy && !self.can_resolve_on(e.track, PLAYED_MISS_TTL, Service::Youtube) {
            log::info!("{}: no YouTube Music copy to play now", e.track);
            self.toast_err(nikgob_core::i18n::errors_in(self.locale()).not_on_youtube, None);
            return;
        }
        log::info!("{}: from YouTube Music at {} s", e.track, self.position_now().as_secs());
        self.failover = Some((e.id, self.position_now()));
        self.tried.extend(sources.iter().filter(|s| s.kind != SourceKind::Youtube).map(|s| s.id));
        self.try_next_source(e);
    }

    pub(crate) fn resolved(&mut self, track: TrackId, via: Service, found: Found, filled: Option<Box<StreamTrack>>) {
        self.streaming.resolve_limit.in_flight.remove(&(track, via));
        self.streaming.resolve_limit.retrying.remove(&(track, via));
        if let Some(other) = self.active_resolve_service(track) {
            self.streaming.resolve_via.insert(track, other);
        } else {
            self.streaming.resolving.remove(&track);
            self.streaming.resolve_via.remove(&track);
        }
        if via == Service::Youtube {
            self.analysis_resolved(track, &found);
        }
        if let Some(full) = &filled {
            self.isrc_filled(track, full);
        }
        if let Found::Limited(retry_after) = found {
            return self.resolve_limited(track, via, retry_after);
        }
        self.streaming.resolve_limit.retries.remove(&(track, via));
        match &found {
            Found::Hit(hit) => {
                log::info!("{track} plays from {} as {}", via.display_name(), hit.id.id);
                self.streaming.learn(std::slice::from_ref(hit));
                if let Err(e) = self.lib.attach_stream_source(track, hit) {
                    log::warn!("attaching the {} copy of {track}: {e}", via.display_name());
                }
            }
            // Network/transport failures must never poison the multi-day miss cache
            // (for Spotify, YouTube Music, or any other service).
            Found::Failed => {
                log::info!("{track}: the {} lookup failed: asked again later", via.display_name());
                if via == Service::Spotify {
                    let retry = self.streaming.schedule.prefer_retry;
                    self.streaming.prefer.hold(retry);
                }
            }
            _ => {
                log::info!("{track}: no copy on {}", via.display_name());
                let now = nikgob_library::now_ms();
                self.streaming.misses.insert((track, via), now);
                let _ = self.lib.cache_put(&miss_key(track, via), now, "");
            }
        }
        let why = self.streaming.failures.remove(&track);
        if via == Service::Youtube
            && let Some(item) = self.streaming.save_after_resolve.remove(&track)
        {
            self.wish_save_from_youtube(item);
        }
        let waiting = self
            .playing
            .filter(|e| e.track == track && self.playing_source.is_none());
        if let Some(e) = waiting {
            let paused = self.status == nikgob_view::Status::Paused;
            // Not the sources that failed a moment ago (Spotify refusing
            // sound): straight to the copy just found.
            let skip = self.tried.clone();
            match self.request_skipping(e, &skip) {
                Some((req, source, kind)) => {
                    // (A place it is to go on from: `start_with` seeks there.)
                    self.start_with(e, req, source, kind);
                    if paused {
                        self.playback.pause();
                        self.status = nikgob_view::Status::Paused;
                        self.publish_player();
                    }
                }
                None => {
                    let title = self.lib.get_track(track).ok().flatten().map(|t| t.title).unwrap_or_default();
                    let loc = self.locale();
                    let err = nikgob_core::i18n::errors_in(loc);
                    // Better an honest «не нашёл» than someone else's
                    // version: the song can be picked by hand.
                    let find = Some((err.find_song.to_owned(), nikgob_view::Command::FindSong { track, query: None }));
                    match why {
                        // The only copies did not play: say why.
                        Some((why, Some(link))) => {
                            self.toast_open(nikgob_view::ToastKind::Error, format!("{title}: {why}"), err.sign_in, nikgob_view::Link::Setting(link));
                        }
                        Some((why, None)) => self.toast_err(format!("{title}: {why}"), find),
                        None => self.toast_err(
                            nikgob_core::i18n::ErrorStrings::song_not_found_on_in(loc, &title, via.display_name()),
                            find,
                        ),
                    }
                    match self.queue.skip_forward() {
                        // Paused while it waited: the next one starts paused too.
                        Some(n) if n.id != e.id && paused => self.start_kept_paused(n),
                        Some(n) if n.id != e.id => self.start(n),
                        _ => self.stop(),
                    }
                }
            }
        } else if self.queue.peek_auto_next().is_some_and(|n| n.track == track) {
            self.preload_next();
        }
        self.resolve_ahead();
    }

    /// YouTube Music rate-limited the lookup of `track` (see the module
    /// docs): not a miss. A waiting playback track or pending YouTube save is
    /// looked up again when a short pause ends; after a long pause (or once
    /// retries are exhausted) pending save waiters are cleared cleanly and
    /// playback stops and says until when.
    fn resolve_limited(&mut self, track: TrackId, via: Service, retry_after: Option<Duration>) {
        let who = via.display_name();
        let pause = retry_after.or_else(|| self.pause_left(via));
        let wait = pause.unwrap_or(UNKNOWN_PAUSE);
        self.streaming.resolve_limit.until = Some(Instant::now() + wait);
        self.streaming.failures.remove(&track);
        let waiting = self
            .playing
            .filter(|e| e.track == track && self.playing_source.is_none());
        let waiting_save = via == Service::Youtube && self.streaming.save_after_resolve.contains_key(&track);
        if waiting.is_none() && !waiting_save {
            // A lookup ahead: done again when the pause is over.
            log::info!("{track}: {who} lookup rate limited, later");
            return;
        }
        let n = self.streaming.resolve_limit.retries.entry((track, via)).or_default();
        *n += 1;
        let n = *n;
        if wait <= super::search::SHORT_WAIT && n <= LIMIT_RETRIES {
            log::info!("{track}: {who} lookup rate limited, again in {} s ({n} of {LIMIT_RETRIES})", wait.as_secs());
            if n == 1 {
                self.pause_toast(via, wait);
            }
            self.streaming.resolve_limit.retrying.insert((track, via));
            let after = wait + super::schedule::wake_jitter();
            self.streaming.spawn(async move {
                tokio::time::sleep(after).await;
                Msg::ResolveRetry(track)
            });
            return;
        }
        self.streaming.resolve_limit.retries.remove(&(track, via));
        let title = self.lib.get_track(track).ok().flatten().map(|t| t.title).unwrap_or_default();
        let hm = pause
            .filter(|p| *p > super::search::SHORT_WAIT)
            .and_then(super::accounts::hm_after);
        let msg = nikgob_core::i18n::ErrorStrings::resolve_rate_limited_in(
            self.locale(),
            &title,
            who,
            hm.as_deref(),
        );
        if waiting_save
            && let Some(item) = self.streaming.save_after_resolve.remove(&track)
        {
            log::info!("{track}: {who} save lookup still rate limited, clearing waiter");
            self.fail_youtube_save_resolve(item, Some(msg.clone()), waiting.is_none());
        }
        let Some(e) = waiting else {
            return;
        };
        // A pause the service keeps: what plays now goes first, or the
        // player waits it out (see `held`).
        if self.hold_for_pause(e) {
            return;
        }
        log::info!("{track}: {who} lookup still rate limited: stopping");
        // Not skipped: the next tracks would hit the same pause.
        self.toast_err(msg, None);
        self.stop();
    }

    /// The pause of a waiting track's lookup ended: it is looked up again
    /// if playback or a pending YouTube save still waits for it.
    pub(crate) fn resolve_retry(&mut self, track: TrackId) {
        self.streaming.resolve_limit.retrying.retain(|(t, _)| *t != track);
        let waiting_play = self
            .playing
            .is_some_and(|e| e.track == track && self.playing_source.is_none());
        let waiting_save = self.streaming.save_after_resolve.get(&track).copied();
        if !waiting_play && waiting_save.is_none() {
            self.streaming.resolve_limit.retries.retain(|(t, _), _| *t != track);
            return;
        }
        if let Some(item) = waiting_save {
            let has_yt = self
                .lib
                .sources_of_track(track)
                .unwrap_or_default()
                .iter()
                .any(|s| s.kind == SourceKind::Youtube && s.available && s.trashed_at.is_none());
            if has_yt {
                self.streaming.save_after_resolve.remove(&track);
                self.streaming.resolve_limit.retries.remove(&(track, Service::Youtube));
                self.wish_save_from_youtube(item);
            } else if !(self.can_resolve_on(track, Duration::ZERO, Service::Youtube)
                && self.begin_resolve_on(track, Service::Youtube))
            {
                self.streaming.save_after_resolve.remove(&track);
                self.streaming.resolve_limit.retries.remove(&(track, Service::Youtube));
                self.fail_youtube_save_resolve(item, None, !waiting_play);
            }
        }
        if waiting_play
            && let Some(via) = self.play_lookup(track, Duration::ZERO)
        {
            self.begin_resolve_on(track, via);
        }
    }

    /// A track started from YouTube Music while Spotify plays: when it has
    /// no Spotify copy yet (and did not miss there lately), Spotify is
    /// asked in the background (ISRC first), and the hit joins the same
    /// track. This play goes on; the next one is from Spotify.
    pub(crate) fn spotify_copy_for(&mut self, e: Entry, kind: SourceKind) {
        if !self.background_enrichment() {
            return;
        }
        // Asked already for this play, or a Spotify lookup failed just now
        // (see `prefer`).
        if kind != SourceKind::Youtube || self.prefer_asking(e.track) || self.streaming.prefer.held() {
            return;
        }
        let ttl = self.streaming.schedule.miss_ttl;
        if self.can_resolve_on(e.track, ttl, Service::Spotify) {
            self.begin_resolve_on(e.track, Service::Spotify);
        }
    }

    /// Looks up the next [`AHEAD`] tracks of the queue that only YouTube
    /// Music may have, one at a time (the next starts when this one
    /// answered), whatever the gapless setting; none while YouTube Music
    /// asked to wait.
    pub(crate) fn resolve_ahead(&mut self) {
        if !self.background_sync() {
            return;
        }
        // Clips the app queued: their songs first (see `clips::QueueClips`).
        self.clips_ahead();
        // The next track's copy on the service the user prefers (`prefer`).
        self.prefer_ahead();
        if !self.streaming.resolving.is_empty() {
            return; // one lookup at a time; the playing track's goes first
        }
        if self.streaming.resolve_limit.until.is_some_and(|t| Instant::now() < t) {
            return;
        }
        // With repeat one, the ones «Дальше» goes to.
        let next = self.queue.ahead(AHEAD);
        let current = self.queue.current().map(|c| c.track);
        for e in next {
            if Some(e.track) == current {
                continue;
            }
            // Playable as it is (its source only: no file is read here).
            if self.pick_source(e, &[]).is_some() {
                continue;
            }
            let ttl = self.streaming.schedule.miss_ttl;
            if let Some(via) = self.play_lookup(e.track, ttl) {
                // Spotify failed just now: nothing ahead is asked of it.
                if via == Service::Spotify && self.streaming.prefer.held() {
                    return;
                }
                self.begin_resolve_on(e.track, via);
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nikgob_core::streaming::{ArtistRef, RemoteId};

    fn hit(id: &str, title: &str, secs: u64, kind: TrackKind) -> StreamTrack {
        let mut t = StreamTrack::new(RemoteId::new(Service::Youtube, id), title);
        t.artists = vec![ArtistRef::new(None, "Кино")];
        t.duration_ms = Some(secs * 1000);
        t.kind = kind;
        t
    }

    #[test]
    fn songs_first_then_clips_with_the_same_length() {
        let q = ResolveQuery {
            title: "Группа крови".into(),
            artist: "Кино".into(),
            duration_ms: Some(285_000),
            isrc: None,
            exclude: Vec::new(),
            aliases: Vec::new(),
            album: None,
        };
        assert_eq!(q.text(), "Кино Группа крови");
        let clip = hit("clip", "Кино - Группа крови (клип)", 286, TrackKind::Video);
        let song = hit("song", "Группа крови", 284, TrackKind::Song);
        let long = hit("long", "Группа крови", 300, TrackKind::Song);
        let other = hit("other", "Звезда по имени Солнце", 285, TrackKind::Song);
        let upload = hit("up", "Группа крови", 285, TrackKind::Upload);
        let all = [clip.clone(), long.clone(), other.clone(), upload, song.clone()];
        assert_eq!(pick_youtube(&all, &q).unwrap().id.id, "song");
        assert_eq!(pick_youtube(&[clip.clone(), long, other], &q).unwrap().id.id, "clip");
        assert!(pick_youtube(&[hit("x", "Война", 285, TrackKind::Song)], &q).is_none());
        let mut gone = song;
        gone.playable = false;
        assert!(pick_youtube(&[gone], &q).is_none());
        // A video that did not play: the next candidate.
        let q = ResolveQuery {
            exclude: vec!["song".into()],
            ..q
        };
        assert_eq!(pick_youtube(&all, &q).unwrap().id.id, "clip");
    }

    #[test]
    fn covers_and_other_performers_are_never_picked() {
        // The live log: after a 403 the lookup played guitar covers and
        // another singer's version of a ZUTOMAYO song.
        let q = ResolveQuery {
            title: "勘冴えて悔しいわ - Kan Saete Kuyashiiwa".into(),
            artist: "ZUTOMAYO".into(),
            duration_ms: Some(228_000),
            isrc: None,
            exclude: Vec::new(),
            aliases: vec!["ずっと真夜中でいいのに。".into()],
            album: None,
        };
        let by = |id: &str, title: &str, artist: &str, secs: u64, kind: TrackKind| {
            let mut t = StreamTrack::new(RemoteId::new(Service::Youtube, id), title);
            t.artists = vec![ArtistRef::new(None, artist)];
            t.duration_ms = Some(secs * 1000);
            t.kind = kind;
            t
        };
        let guitar = by("g", "勘冴えて悔しいわ - Kan Saete Kuyashiiwa (Guitar Cover)", "Some Guitarist", 228, TrackKind::Video);
        let singer = by("s", "勘冴えて悔しいわ - Kan Saete Kuyashiiwa", "Another Singer", 228, TrackKind::Video);
        let karaoke = by("k", "勘冴えて悔しいわ (Karaoke)", "ZUTOMAYO", 228, TrackKind::Video);
        let mine = by("z", "勘冴えて悔しいわ", "ずっと真夜中でいいのに。", 229, TrackKind::Song);
        assert!(pick_youtube(&[guitar.clone(), singer.clone(), karaoke.clone()], &q).is_none(), "an honest miss");
        assert_eq!(pick_youtube(&[guitar, singer, karaoke, mine], &q).unwrap().id.id, "z", "the artist under its other name");
        // An uploader's clip titled "Artist - Title" is the artist's.
        let clip = by("c", "ZUTOMAYO - Kan Saete Kuyashiiwa", "ZUTOMAYO Topic Fan", 228, TrackKind::Video);
        assert_eq!(pick_youtube(&[clip], &q).unwrap().id.id, "c");
        // The ISRC's hit is the recording, credited in any script.
        let isrc = by("i", "Kan Saete Kuyashiiwa", "ZTMY", 228, TrackKind::Song);
        assert!(pick_isrc(&isrc, &q));
        assert!(!pick_isrc(&by("i2", "Kan Saete Kuyashiiwa (Remix)", "ZTMY", 228, TrackKind::Song), &q));
    }

    /// A live, remix, karaoke, acoustic or sped-up recording is never its
    /// studio song, and the studio song is never one of them, whichever is
    /// wished; a remaster, a radio edit or a featured artist is the song.
    #[test]
    fn a_version_is_never_taken_for_the_studio_song_either_way() {
        let q = |title: &str| ResolveQuery {
            title: title.into(),
            artist: "Кино".into(),
            duration_ms: Some(285_000),
            isrc: None,
            exclude: Vec::new(),
            aliases: Vec::new(),
            album: None,
        };
        let one = |h: &StreamTrack, q: &ResolveQuery| pick_youtube(std::slice::from_ref(h), q).map(|t| t.id.id);
        let studio = hit("studio", "Группа крови", 285, TrackKind::Song);
        for (id, title) in [
            ("live", "Группа крови (Live)"),
            ("dash-live", "Группа крови - Live at Wembley"),
            ("remix", "Группа крови [Remix]"),
            ("club", "Группа крови - Club Remix"),
            ("karaoke", "Группа крови (Karaoke Version)"),
            ("acoustic", "Группа крови (Acoustic)"),
            ("sped", "Группа крови (Sped Up)"),
            ("inst", "Группа крови (Instrumental)"),
        ] {
            let version = hit(id, title, 285, TrackKind::Song);
            assert_eq!(one(&version, &q("Группа крови")), None, "{title} is not the studio song");
            assert_eq!(one(&studio, &q(title)), None, "the studio song is not {title}");
            assert_eq!(one(&version, &q(title)).as_deref(), Some(id), "{title} is itself");
        }
        assert_eq!(one(&hit("dash", "Группа крови - Live", 285, TrackKind::Song), &q("Группа крови (Live)")).as_deref(), Some("dash"));
        // The same recording.
        for (id, title) in [
            ("rm", "Группа крови (Remastered 2011)"),
            ("rm-dash", "Группа крови - Remastered 2011"),
            ("edit", "Группа крови (Radio Edit)"),
            ("feat", "Группа крови (feat. Someone)"),
        ] {
            assert_eq!(one(&hit(id, title, 285, TrackKind::Song), &q("Группа крови")).as_deref(), Some(id), "{title}");
        }
        // A version word inside a name is no version.
        assert_eq!(one(&hit("lf", "Live Forever", 285, TrackKind::Song), &q("Live Forever")).as_deref(), Some("lf"));
        assert_eq!(one(&hit("cm", "Cover Me", 285, TrackKind::Song), &q("Cover Me")).as_deref(), Some("cm"));
    }

    /// The album tells the version when the title does not: a song of a
    /// live album is not the studio one, either way. A version word inside
    /// an ordinary album name tells nothing.
    #[test]
    fn a_live_album_tells_the_version_and_an_ordinary_album_name_does_not() {
        let q = |album: Option<&str>| ResolveQuery {
            title: "Doll Parts".into(),
            artist: "Кино".into(),
            duration_ms: Some(285_000),
            isrc: None,
            exclude: Vec::new(),
            aliases: Vec::new(),
            album: album.map(str::to_owned),
        };
        let on = |id: &str, album: &str| {
            let mut t = hit(id, "Doll Parts", 285, TrackKind::Song);
            t.album = Some(nikgob_core::streaming::AlbumRef::new(None, album));
            t
        };
        let one = |h: &StreamTrack, q: &ResolveQuery| pick_youtube(std::slice::from_ref(h), q).map(|t| t.id.id);
        let compilation = on("best", "Greatest Hits");
        for live in ["Live at Leeds", "Live in Moscow", "Unplugged", "Doll Parts (Live)", "Tour 1995 - Live"] {
            assert_eq!(one(&compilation, &q(Some(live))), None, "a song of «{live}» is not the studio one");
            assert_eq!(one(&on("live", live), &q(Some("Greatest Hits"))), None, "nor the other way: «{live}»");
            assert_eq!(one(&on("live", live), &q(Some(live))).as_deref(), Some("live"));
        }
        for name in ["Live Through This", "Guitar Hero", "Cover Me", "Alive 2007", "Greatest Hits (Remastered)"] {
            assert_eq!(one(&compilation, &q(Some(name))).as_deref(), Some("best"), "«{name}» is an ordinary name");
            assert_eq!(one(&on("named", name), &q(Some("Greatest Hits"))).as_deref(), Some("named"), "«{name}»");
        }
        assert_eq!(one(&compilation, &q(None)).as_deref(), Some("best"));
    }

    /// A «… version» ending outside brackets is a version too, and an
    /// ordinary bracketed name is none.
    #[test]
    fn a_version_ending_counts_and_a_bracketed_name_does_not() {
        let q = |title: &str| ResolveQuery {
            title: title.into(),
            artist: "Кино".into(),
            duration_ms: Some(285_000),
            isrc: None,
            exclude: Vec::new(),
            aliases: Vec::new(),
            album: None,
        };
        let one = |h: &StreamTrack, q: &ResolveQuery| pick_youtube(std::slice::from_ref(h), q).map(|t| t.id.id);
        let studio = hit("studio", "Группа крови", 285, TrackKind::Song);
        for (id, title) in [("kv", "Группа крови karaoke version"), ("lv", "Группа крови Live Version"), ("lver", "Группа крови live ver.")] {
            let version = hit(id, title, 285, TrackKind::Song);
            assert_eq!(one(&studio, &q(title)), None, "the studio song is not {title}");
            assert_eq!(one(&version, &q("Группа крови")), None, "{title} is not the studio song");
            assert_eq!(one(&version, &q(title)).as_deref(), Some(id), "{title} is itself");
        }
        let named = hit("named", "Группа крови (Cover Me)", 285, TrackKind::Song);
        assert_eq!(one(&named, &q("Группа крови (Cover Me)")).as_deref(), Some("named"), "a bracketed name");
        assert_eq!(one(&hit("cover", "Группа крови (Cover)", 285, TrackKind::Song), &q("Группа крови (Cover Me)")), None);
    }

    /// Two versions of one kind are told apart by what their qualifiers
    /// name, in any spelling; a bare one against a named one takes known
    /// lengths that fit.
    #[test]
    fn versions_of_one_kind_are_told_apart_by_their_names() {
        let q = |title: &str, secs: Option<u64>| ResolveQuery {
            title: title.into(),
            artist: "Кино".into(),
            duration_ms: secs.map(|s| s * 1000),
            isrc: None,
            exclude: Vec::new(),
            aliases: Vec::new(),
            album: None,
        };
        let one = |title: &str, q: &ResolveQuery| {
            pick_youtube(std::slice::from_ref(&hit("v", title, 285, TrackKind::Song)), q).is_some()
        };
        for (wish, other) in [
            ("Группа крови (Live at Wembley)", "Группа крови - Live at Leeds"),
            ("Группа крови (Club Remix)", "Группа крови (Dub Remix)"),
            ("Группа крови (Live in Moscow)", "Группа крови (Live at Wembley)"),
        ] {
            assert!(!one(other, &q(wish, Some(285))), "{wish} is not {other}");
            assert!(!one(wish, &q(other, Some(285))), "{other} is not {wish}");
        }
        for (wish, same) in [
            ("Группа крови (Live at Wembley)", "Группа крови - Live At Wembley"),
            ("Группа крови [Club Remix]", "Группа крови (Club Remix)"),
            ("Группа крови (Club Remix feat. Someone)", "Группа крови (Club Remix)"),
            ("Группа крови (Live at Wembley)", "Группа крови (Live at Wembley 1986)"),
        ] {
            assert!(one(same, &q(wish, Some(285))), "{wish} is {same}");
            assert!(one(wish, &q(same, Some(285))), "{same} is {wish}");
        }
        assert!(one("Группа крови (Live)", &q("Группа крови (Live at Leeds)", Some(284))), "a bare one, lengths fit");
        assert!(!one("Группа крови (Live)", &q("Группа крови (Live at Leeds)", None)), "a bare one, a length unknown");
        assert!(!one("Группа крови (Live at Leeds)", &q("Группа крови (Live)", None)));
        let mut unknown = hit("v", "Группа крови (Live)", 285, TrackKind::Song);
        unknown.duration_ms = None;
        assert!(pick_youtube(&[unknown], &q("Группа крови (Live at Leeds)", Some(285))).is_none());
    }

    #[test]
    fn version_words_count_only_as_qualifiers() {
        for (title, marks) in [
            ("Song (Live)", "live"),
            ("Song (Live at Wembley)", "live"),
            ("Song (Club Remix)", "remix"),
            ("Song (Acoustic)", "acoustic"),
            ("Song (Karaoke Version)", "karaoke"),
            ("Song (Cover)", "cover"),
            ("Song (Guitar Cover)", "cover"),
            ("Song (Official Live Video)", "live"),
            ("Song (Live 1985)", "live"),
            ("Song (Live, Remastered)", "live"),
            ("Song (Slowed + Reverb)", "slowed"),
            ("Song (Club Remix feat. Someone)", "remix"),
            ("Song (Acoustic Live)", "live,acoustic"),
            ("Song karaoke version", "karaoke"),
            ("Song Live Ver.", "live"),
            ("Song (Cover Me)", ""),
            ("Song (I Can't Live Without You)", ""),
            ("Song (Radio Edit)", ""),
            ("Song (feat. Someone)", ""),
        ] {
            assert_eq!(version_marks(title, false).join(","), marks, "{title}");
        }
        assert_eq!(version_marks("Song (Live at Wembley 1986)", false), ["live"]);
        assert_eq!(version_marks("Song - Acoustic Version", false), ["acoustic"]);
        assert!(version_marks("Live Forever", false).is_empty());
        assert!(version_marks("Oasis - Live Forever", false).is_empty());
        assert!(version_marks("Live Through This", true).is_empty());
        assert_eq!(version_marks("Live at Leeds", true), ["live"]);
        assert!(version_marks("Song (Remastered 2011) - Radio Edit", false).is_empty());
    }

    #[test]
    fn youtube_failures_say_whose_they_are() {
        use nikgob_core::i18n::Locale;
        let yt = Some(Service::Youtube);
        let refused = "i/o error: stream URL keeps being refused (HTTP 403)";
        assert!(!video_refused(refused));
        assert_eq!(failure_text_in(refused, false, yt, Locale::Ru).0, "YouTube сейчас не отдаёт звук — попробуй чуть позже");
        assert_eq!(failure_text_in(refused, false, yt, Locale::En).0, "YouTube audio is unavailable right now — try again later");
        let offline = "network error: error sending request: dns error";
        assert!(!video_refused(offline));
        assert_eq!(failure_text_in(offline, false, yt, Locale::Ru).0, "нет связи с YouTube — проверь интернет");
        assert_eq!(failure_text_in(offline, false, yt, Locale::En).0, "cannot reach YouTube — check your internet");
        let age = "i/o error: age-restricted";
        assert!(video_refused(age));
        assert_eq!(failure_text_in(age, false, yt, Locale::Ru).1, Some(nikgob_view::SettingLink::Youtube));
        assert!(video_refused("not available") && video_refused("blocked in this region"));
        assert_eq!(failure_text_in("whatever", false, None, Locale::Ru).0, "не получилось воспроизвести");
        assert_eq!(failure_text_in("whatever", false, None, Locale::En).0, "could not play");
    }

    /// Every service's outage says so, with its name; Spotify without its
    /// playback login points at the setting that turns it on.
    #[test]
    fn spotify_and_soundcloud_failures_say_what_happened() {
        use nikgob_core::i18n::Locale;
        let sp = Some(Service::Spotify);
        let sc = Some(Service::Soundcloud);
        assert_eq!(failure_text_in("Spotify: network error: connection reset", false, sp, Locale::Ru).0, "нет связи с Spotify — проверь интернет");
        assert_eq!(failure_text_in("i/o error: SoundCloud: the stream stalled", false, sc, Locale::Ru).0, "нет связи с SoundCloud — проверь интернет");
        assert_eq!(failure_text_in("i/o error: network error: dns error", false, sc, Locale::Ru).1, None);
        let login = failure_text_in("Spotify: включи воспроизведение в настройках", false, sp, Locale::Ru);
        assert_eq!(login.0, "для звука из Spotify включи воспроизведение в настройках");
        assert_eq!(login.1, Some(nikgob_view::SettingLink::SpotifyPlayback));
        assert_eq!(failure_text_in("Spotify: not logged in", false, sp, Locale::Ru).1, Some(nikgob_view::SettingLink::SpotifyPlayback));
        // Not for another service's login.
        assert_eq!(failure_text_in("SoundCloud: not logged in", false, sc, Locale::Ru).0, "не получилось воспроизвести");
        assert_eq!(failure_text_in("Spotify: для звука нужен Premium", false, sp, Locale::Ru).0, "для звука из Spotify нужен Premium");

        // Machine-readable tags from `nikgob_spotify::audio::describe` localize cleanly.
        assert_eq!(
            failure_text_in("[spotify:premium_required] Spotify: Premium required", false, sp, Locale::Ru).0,
            "для звука из Spotify нужен Premium"
        );
        assert_eq!(
            failure_text_in("[spotify:premium_required] Spotify: Premium required", false, sp, Locale::En).0,
            "Spotify Premium is required for audio"
        );
        assert_eq!(
            failure_text_in("[spotify:not_logged_in] Spotify: not logged in", false, sp, Locale::Ru),
            ("для звука из Spotify включи воспроизведение в настройках".into(), Some(nikgob_view::SettingLink::SpotifyPlayback))
        );
        assert_eq!(
            failure_text_in("[spotify:not_logged_in] Spotify: not logged in", false, sp, Locale::En),
            ("enable Spotify playback in settings".into(), Some(nikgob_view::SettingLink::SpotifyPlayback))
        );
        assert_eq!(
            failure_text_in("[spotify:unavailable] Spotify: unavailable", false, sp, Locale::Ru).0,
            "трек недоступен"
        );
        assert_eq!(
            failure_text_in("[spotify:unavailable] Spotify: unavailable", false, sp, Locale::En).0,
            "track unavailable"
        );
    }
}
