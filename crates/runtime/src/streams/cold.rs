//! Cold start: the history, likes
//! and playlists of a service brought in from its API
//! ([`Command::ImportFromService`](nikgob_view::Command::ImportFromService))
//! or from its export files (`ImportExportFiles`, formats in
//! [`super::export`]). Each import is a job in "Загрузки" with a progress
//! line and ends with a summary toast.
//!
//! An import never touches the wishlist: nothing it brings is downloaded
//! unless the user asks.
//!
//! * History → events only (`start`, then `complete` or `skip` where the
//!   source tells, or the gap to the next entry of a watch history), of
//!   origin [`EventOrigin::Import`]: the recommendations learn the long
//!   taste from them and nothing of this app's sessions. Of a watch history
//!   only the music ([`export::is_music_play`]). A play of a song the
//!   library has lands on the library's track ([`super::songs`]); the others on
//!   stream tracks that stay outside the library ("seen"), so the history
//!   adds no track and no album to what the library shows. Never likes.
//! * Likes → library likes. From the API they go through the like pull
//!   ([`Worker::apply_remote_likes`]), so the first pull and the import
//!   never both take them. A like the user took back is not liked again.
//! * Songs saved in a service's library (YouTube Music's «music library
//!   songs», read unless [`Prefs::import_saved_songs`] is off) → marks that
//!   teach the taste ([`Library::mark_saved`]): no likes, nothing in the
//!   library that was not there.
//! * Playlists → local playlists of the songs the export's videos are: the
//!   library's own track, else the song YouTube Music or Deezer lists with
//!   its title, artists, album and cover, the upload itself only when no
//!   song agrees ([`super::songs`]; the services are asked once per video, the
//!   answer kept in the library's cache). A YouTube playlist is imported when
//!   enough of it is music ([`music_playlist`]); of one that is, a video
//!   that is no music stays out ([`no_music_video`]). A song the library
//!   has under a title in another script gets that title as an alias
//!   ([`super::songs::Shelf::other_title`]); the streams of a playlist that
//!   follows an album's order are the album's files at their places
//!   ([`Library::fold_playlist_gaps`]). From the API they are linked to
//!   the service (`playlist_remote`, mode [`Prefs::playlist_sync_default`]);
//!   a playlist from a file is a snapshot ("разово"), linked when the file
//!   names its id, otherwise remembered by an import key.
//!
//! Running an import again adds nothing twice: events are deduplicated by
//! `(ts, track, type)`, tracks are found by their ids in the services or
//! the import key of the video they were found for, playlists by their link
//! or import key.
//!
//! Parsing and the history (the bulk: tens of thousands of plays) run on a
//! blocking task that writes the library itself; likes and playlists need
//! the wishlist and the view, so the worker takes them in small steps, one
//! message per step, to stay responsive. Tracks an export file made without
//! their length are completed later from the service, a few at a time
//! ([`Worker::enrich_tick`]): Spotify's quota is shared by every user of
//! the public app.
//!
//! [`Prefs::playlist_sync_default`]: nikgob_view::Prefs::playlist_sync_default
//! [`Prefs::import_saved_songs`]: nikgob_view::Prefs::import_saved_songs
//! [`Library::mark_saved`]: nikgob_library::Library::mark_saved
//! [`Library::fold_playlist_gaps`]: nikgob_library::Library::fold_playlist_gaps

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossbeam_channel::Sender;
use nikgob_core::i18n::activity::{fmt_import_counts_in, fmt_import_skipped_in, group_in};
use nikgob_core::i18n::status::{self, ColdFailure, ColdProblem, ColdProblemKind, StoredLine};
use nikgob_core::i18n::{Locale, activity_in};
use nikgob_core::model::{
    DeviceId, Event, EventContext, EventOrigin, EventType, LikeTarget, PlaylistId, TrackId, UnixMs, Uuid,
};
use nikgob_core::streaming::{
    AlbumRef, ArtistRef, EntityKind, Played, PlaylistSyncMode, RemoteId, SearchKind, Service, StreamError,
    StreamPlaylist, StreamService, StreamTrack, TrackKind,
};
use nikgob_library::{Library, PlaylistRemote, event_id, sort_key};
use nikgob_view as v;

use super::export::{self, ExportData, Item, Outcome, Play};
use super::songs::{Probe, Shelf};
use super::{Msg, service_error_words};
use crate::Worker;
use crate::import::{IMPORT_ID, Internal};

/// Bit of the ids of cold-start jobs (inside the import id space, so the
/// torrent list leaves them alone).
pub(crate) const STREAM_JOB: u64 = 1 << 46;
/// Device of imported events.
pub(crate) const IMPORT_DEVICE: &str = "import";
/// Likes handled per worker step.
const LIKES_PER_STEP: usize = 200;
/// Plays written per transaction.
const HISTORY_BATCH: usize = 1_000;
/// Video ids looked up on YouTube Music for an export without titles, one
/// per [`YT_LOOKUP_EVERY`] (stopping at a rate limit).
const YT_LOOKUPS: usize = 3_000;
const YT_LOOKUP_EVERY: Duration = Duration::from_secs(1);
/// Those look-ups stop after this many failures in a row that are not «no
/// such video» (the network, answers RustyPipe cannot read): the rest are
/// completed later ([`Worker::enrich_tick`]).
const YT_LOOKUP_FAILS: usize = 10;
/// Tracks completed from a service per batch (one request for Spotify:
/// `tracks(ids)`; YouTube asks one by one), and the pause between batches
/// (Spotify's quota is shared).
const ENRICH_BATCH_SPOTIFY: u32 = 50;
const ENRICH_BATCH_YOUTUBE: u32 = 10;
/// Nothing to complete: look again after this.
const ENRICH_IDLE: Duration = Duration::from_secs(10 * 60);
/// A track a service could not complete (gone, no details of it, or
/// details without a length) is asked again after this, not at each start.
const ENRICH_MISS_MS: i64 = 30 * 24 * 60 * 60 * 1000;
/// How far down the list of tracks to complete a batch looks past the
/// ones tried or set aside, at most.
const ENRICH_WINDOW_MAX: u32 = 5_000;
/// Library cache key of a track a service could not complete.
fn enrich_miss_key(service: Service, id: &str) -> String {
    format!("enrich.miss.{}:{id}", service.as_str())
}
/// A play the app recorded itself within this of a play the API reports
/// (plus the track's length) is the same play.
const SAME_PLAY_MS: i64 = 120_000;
/// Finished jobs kept in the view.
const HISTORY_KEEP: usize = 20;
/// A YouTube playlist of an export is imported when at least this share
/// (%) of its videos are music (see [`music_playlist`]).
const MUSIC_SHARE: usize = 30;
/// Songs looked up in the services' catalogues for the videos of an
/// export's playlists and likes, one request per [`YT_LOOKUP_EVERY`].
const SONG_LOOKUPS: usize = 2_000;
/// A video no service had a song for is asked again after this.
const SONG_MISS_MS: i64 = 30 * 24 * 60 * 60 * 1000;
/// Library cache key of the song found for a video (`-`: none).
fn song_key(remote: &RemoteId) -> String {
    format!("import.song.{}:{}", remote.service.as_str(), remote.id)
}
/// Import key of the track a video of an export turned out to be.
fn video_key(remote: &RemoteId) -> String {
    format!("{}:{}", remote.service.as_str(), remote.id)
}

/// Background results of the cold-start imports.
pub(crate) enum ColdMsg {
    Progress {
        job: u64,
        step: Step,
        progress: Option<f32>,
    },
    /// An export is read and its history stored.
    Parsed {
        job: u64,
        result: Result<Box<Parsed>, ColdFailure>,
    },
    /// What the API gave.
    Fetched {
        job: u64,
        service: Service,
        fetched: Box<Fetched>,
    },
    /// Do the next step of a job.
    Step(u64),
    Enriched {
        service: Service,
        results: Vec<(TrackId, String, Result<StreamTrack, StreamError>)>,
    },
}

/// What a running cold import says it does now, as data: the words are
/// made when the job is published, in the language of that moment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    Preparing,
    Likes,
    Playlists,
    RecentPlays,
    /// «Узнаю названия в YouTube Music: 1 200».
    YtTitles { count: usize },
    /// «Плейлисты: 2 из 5».
    PlaylistsOf { done: usize, all: usize },
    /// «Ищу песни плейлистов: 10 из 1 200».
    PlaylistSongs { done: usize, all: usize },
    /// «История: 1 200 из 3 400».
    History { done: usize, all: usize },
    /// «Импорт: 3 прослушивания, 1 лайк».
    Imported { counts: Counts },
}

impl Step {
    /// Its words in `loc`.
    pub(crate) fn words_in(&self, loc: Locale) -> String {
        let s = activity_in(loc);
        match self {
            Self::Preparing => s.preparing.to_owned(),
            Self::Likes => s.likes_progress.to_owned(),
            Self::Playlists => s.playlists_progress.to_owned(),
            Self::RecentPlays => s.recent_plays.to_owned(),
            Self::YtTitles { count } => format!("{}: {}", s.yt_titles, group_in(loc, *count)),
            Self::PlaylistsOf { done, all } => format!("{}: {done} {} {all}", s.playlists, s.of),
            Self::PlaylistSongs { done, all } => {
                format!("{}: {} {} {}", s.playlist_songs, group_in(loc, *done), s.of, group_in(loc, *all))
            }
            Self::History { done, all } => {
                format!("{}: {} {} {}", s.history, group_in(loc, *done), s.of, group_in(loc, *all))
            }
            Self::Imported { counts } => format!(
                "{}: {}",
                s.import,
                fmt_import_counts_in(loc, counts.plays, counts.likes, counts.saved, counts.playlists)
            ),
        }
    }
}

/// A track an import wants in the library.
#[derive(Clone, Debug)]
pub(crate) enum Wanted {
    /// A track the library has: the same song.
    Known(TrackId),
    Stream(Box<StreamTrack>),
    /// No id in the file: only a known track of that name will do.
    Named { artist: String, title: String },
}

/// A playlist waiting to be created or synced.
pub(crate) struct PendingPlaylist {
    service: Service,
    name: String,
    remote: Option<RemoteId>,
    tracks: Vec<Wanted>,
    /// The playlist as the API sent it.
    fetched: Option<StreamPlaylist>,
}

pub(crate) struct Parsed {
    plays: usize,
    new_plays: usize,
    /// Songs saved in the service's library, and how many were not marked yet.
    saved: usize,
    new_saved: usize,
    /// The services' songs found for the export's videos.
    found: Vec<StreamTrack>,
    likes: Vec<Wanted>,
    playlists: Vec<PendingPlaylist>,
    /// YouTube playlists left out as not music.
    skipped_playlists: usize,
    files: usize,
    /// What the export's reader complained of (its own words).
    problems: Vec<String>,
}

pub(crate) struct Fetched {
    liked: Result<Vec<StreamTrack>, StreamError>,
    playlists: Vec<StreamPlaylist>,
    /// Failure fetching the playlist listing itself (`my_playlists`).
    playlists_err: Option<StreamError>,
    /// Playlists that could not be fetched.
    missed: usize,
    recent: Result<Vec<Played>, StreamError>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub(crate) plays: usize,
    pub(crate) new_plays: usize,
    pub(crate) likes: usize,
    pub(crate) new_likes: usize,
    /// Songs saved in a service's library (taste only).
    pub(crate) saved: usize,
    pub(crate) new_saved: usize,
    pub(crate) playlists: usize,
    pub(crate) new_playlists: usize,
    /// Playlists of an export left out as not music.
    pub(crate) skipped_playlists: usize,
}

impl Counts {
    /// What the export had: plays, likes, saved songs and playlists.
    fn found(self) -> [usize; 4] {
        [self.plays, self.likes, self.saved, self.playlists]
    }

    /// What was new of it.
    fn found_new(self) -> [usize; 4] {
        [self.new_plays, self.new_likes, self.new_saved, self.new_playlists]
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Origin {
    Service(Service),
    Files(PathBuf),
}

struct ColdJob {
    origin: Origin,
    title: String,
    step: Step,
    progress: Option<f32>,
    counts: Counts,
    likes: VecDeque<Wanted>,
    playlists: VecDeque<PendingPlaylist>,
    /// Steps in total, for the progress bar of the worker part.
    steps: usize,
    problems: Vec<ColdProblem>,
    /// Enqueue imported likes without a local file into «Хочу скачать».
    queue_wishlist: bool,
}

#[derive(Default)]
struct Enrich {
    busy: bool,
    next_at: Option<Instant>,
    tried: HashSet<TrackId>,
}

#[derive(Default)]
pub(crate) struct ColdState {
    jobs: BTreeMap<u64, ColdJob>,
    history: VecDeque<v::Job>,
    next: u64,
    enrich: HashMap<Service, Enrich>,
}

/// Russian plural: 1 лайк, 2 лайка, 5 лайков.
#[cfg(test)]
pub(crate) fn plural(n: usize, one: &'static str, few: &'static str, many: &'static str) -> &'static str {
    let (d, h) = (n % 10, n % 100);
    if d == 1 && h != 11 {
        one
    } else if (2..=4).contains(&d) && !(12..=14).contains(&h) {
        few
    } else {
        many
    }
}

/// The final toast: what is new ("Импорт: 1 240 прослушиваний, 312 лайков,
/// 9 плейлистов"), or that nothing was; and the playlists left out as not
/// music.
pub(crate) fn summary_in(loc: Locale, c: &Counts) -> String {
    let s = activity_in(loc);
    let mut text = if c.new_plays + c.new_likes + c.new_saved + c.new_playlists == 0 {
        if c.plays + c.likes + c.saved + c.playlists == 0 {
            s.import_nothing_found.to_owned()
        } else {
            s.import_nothing_new.to_owned()
        }
    } else {
        let mut text = format!(
            "{}: {}",
            s.import,
            fmt_import_counts_in(loc, c.new_plays, c.new_likes, c.new_saved, c.new_playlists)
        );
        // The likes came with the login already (its first pull).
        if c.new_likes == 0 && c.likes > 0 {
            text.push_str(&format!(" · {} ({})", s.import_likes_here, group_in(loc, c.likes)));
        }
        text
    };
    text.push_str(&fmt_import_skipped_in(loc, c.skipped_playlists));
    text
}

/// Whether a YouTube video of an export is music. Signs in the export
/// itself come first: played in YouTube Music or liked → music; else
/// watched on plain YouTube → a plain video. Else what YouTube Music said
/// when it was looked up for its title: a song or a clip is music (RustyPipe
/// does not tell an official clip from an upload), a podcast episode is
/// not. `None`: nothing is known.
fn is_music(
    id: &str,
    music: &HashSet<String>,
    plain: &HashSet<String>,
    full: &HashMap<String, StreamTrack>,
) -> Option<bool> {
    if music.contains(id) {
        return Some(true);
    }
    if plain.contains(id) {
        return Some(false);
    }
    full.get(id).map(|t| t.kind != TrackKind::Upload)
}

/// A video of a music playlist that stays out: nothing says it is music —
/// watched on plain YouTube and no music by [`is_music`], no song of the
/// library or the services found for it (`song`), and its title, when
/// known, says nothing of music ([`export::music_video_title`]). A video
/// of unknown kind or title stays in.
fn no_music_video(kind: Option<bool>, song: bool, title: &str) -> bool {
    kind == Some(false)
        && !song
        && !title.trim().is_empty()
        && (export::non_music_title(title) || !export::music_video_title(title))
}

/// Whether a YouTube playlist of an export is music: at least
/// [`MUSIC_SHARE`] % of its videos whose kind is known are music (with
/// none known, it is kept). `optimistic` counts the unknown ones as music:
/// a playlist that fails even so is dropped before its videos are looked
/// up.
fn music_playlist(items: &[Item], is: impl Fn(&str) -> Option<bool>, optimistic: bool) -> bool {
    let (mut music, mut known) = (0, 0);
    for id in items.iter().filter_map(|i| i.id.as_deref()) {
        if let Some(m) = is(id).or(optimistic.then_some(true)) {
            known += 1;
            music += usize::from(m);
        }
    }
    known == 0 || music * 100 >= known * MUSIC_SHARE
}

/// A stream track from what an export file says.
fn stream_of(i: &Item, id: &str) -> StreamTrack {
    let title = if i.title.is_empty() { id } else { &i.title };
    let mut t = StreamTrack::new(RemoteId::new(i.service, id), title);
    if !i.artist.is_empty() {
        t.artists = std::iter::once(&i.artist)
            .chain(&i.featured)
            .map(|a| ArtistRef::new(None, a.clone()))
            .collect();
    }
    // The album is the main artist's: «Ado's Best Adobum» is one album,
    // not one per credit of its songs.
    t.album = i.album.as_ref().map(|a| {
        let mut album = AlbumRef::new(None, a.clone());
        album.artists = t.artists.iter().take(1).cloned().collect();
        album
    });
    t
}

fn wanted(i: &Item, full: &HashMap<String, StreamTrack>) -> Wanted {
    match &i.id {
        Some(id) => Wanted::Stream(Box::new(full.get(id).cloned().unwrap_or_else(|| stream_of(i, id)))),
        None => Wanted::Named {
            artist: i.artist.clone(),
            title: i.title.clone(),
        },
    }
}

/// Looks up YouTube video ids an export lists without a title: one a
/// second, stopping at a rate limit or after [`YT_LOOKUP_FAILS`] failures
/// in a row (the rest keep the id as their title and are completed later,
/// a few at a time). Uses [`StreamService::tracks`] so plain uploads that
/// YouTube Music has no song details for fall back to the video page instead
/// of failing the batch.
async fn youtube_lookups(svc: Arc<dyn StreamService>, ids: Vec<String>) -> HashMap<String, StreamTrack> {
    youtube_lookups_spaced(svc, ids, YT_LOOKUP_EVERY).await
}

async fn youtube_lookups_spaced(
    svc: Arc<dyn StreamService>,
    ids: Vec<String>,
    every: Duration,
) -> HashMap<String, StreamTrack> {
    let mut out = HashMap::new();
    let total = ids.len();
    let (mut failed, mut gone) = (0, 0);
    for (i, id) in ids.into_iter().enumerate() {
        if i > 0 && !every.is_zero() {
            tokio::time::sleep(every).await;
        }
        match svc.tracks(std::slice::from_ref(&id)).await {
            Ok(mut list) => {
                failed = 0;
                match list.pop().flatten() {
                    Some(t) => {
                        out.insert(id, t);
                    }
                    None => {
                        gone += 1;
                    }
                }
            }
            Err(e @ StreamError::RateLimited { .. }) => {
                log::warn!("youtube: export look-ups stopped after {i} of {total}: {e}");
                break;
            }
            Err(StreamError::Unavailable) => {
                failed = 0;
                gone += 1;
            }
            Err(e) => {
                failed += 1;
                log::debug!("youtube: export look-up of {id}: {e}");
                if failed >= YT_LOOKUP_FAILS {
                    log::warn!("youtube: export look-ups stopped after {i} of {total}, {failed} failed in a row: {e}");
                    break;
                }
            }
        }
    }
    log::info!("youtube: export look-ups: {} of {total} found, {gone} without details", out.len());
    out
}

/// What a video of an export is said to be: the service's own answer when
/// it was looked up, else what the export says (`credited`: its artist is
/// the song's, see [`Probe::of`]).
fn probe_of(i: &Item, full: &HashMap<String, StreamTrack>, credited: bool) -> Probe {
    match i.id.as_ref().and_then(|id| full.get(id)) {
        Some(t) => Probe::of_track(t),
        None => Probe::of(i, None, credited),
    }
}

/// The library's track of a video of an export, if it has one: the
/// library track of its id, the track an earlier import found for it, else
/// the library's track of its song ([`Shelf::find`]; `true`: found now, to
/// be remembered by the video's import key).
fn known_song(lib: &Library, shelf: &Shelf, remote: &RemoteId, probe: &Probe) -> Option<(TrackId, bool)> {
    if let Some(t) = lib.track_by_remote(remote).ok().flatten()
        && shelf.contains(t)
    {
        return Some((t, false));
    }
    if let Some(u) = lib.import_key(EntityKind::Track, &video_key(remote)).ok().flatten() {
        let t = TrackId::from_uuid(u);
        if lib.track_in_library(t).ok().flatten().is_some() {
            return Some((t, false));
        }
    }
    let t = shelf.find(probe)?;
    alias(lib, shelf, probe, t);
    Some((t, true))
}

/// The probe's title as an alias of the library's track `t` it is, when
/// that goes by a title in another script ([`Shelf::other_title`]).
fn alias(lib: &Library, shelf: &Shelf, probe: &Probe, t: TrackId) {
    if let Some(title) = shelf.other_title(probe, t)
        && let Err(e) = lib.add_track_alias(t, title, "import")
    {
        log::warn!("export: an alias of {t}: {e}");
    }
}

/// Stores the plays of an export as events; returns how many were new. A
/// video's plays land on the library's track of its song ([`known_song`]),
/// else on a stream track of the video outside the library.
fn store_history(
    lib: &Library,
    plays: &[Play],
    full: &HashMap<String, StreamTrack>,
    shelf: &Shelf,
    progress: &dyn Fn(usize),
) -> Result<usize, nikgob_library::LibraryError> {
    let device = DeviceId::from(IMPORT_DEVICE);
    let mut tracks: HashMap<RemoteId, TrackId> = HashMap::new();
    let mut raw: Vec<(RemoteId, StreamTrack)> = Vec::new();
    let mut keys: Vec<(String, Uuid)> = Vec::new();
    let mut seen = HashSet::new();
    for p in plays {
        let Some(id) = &p.item.id else { continue };
        let remote = RemoteId::new(p.item.service, id.clone());
        if !seen.insert(remote.clone()) {
            continue;
        }
        // A «- Topic» channel is the artist; another one may be anyone.
        let credited = p.watched.is_none_or(|w| w.topic);
        match known_song(lib, shelf, &remote, &probe_of(&p.item, full, credited)) {
            Some((t, fresh)) => {
                if fresh {
                    keys.push((video_key(&remote), *t.as_uuid()));
                }
                tracks.insert(remote, t);
            }
            None => raw.push((remote, full.get(id).cloned().unwrap_or_else(|| stream_of(&p.item, id)))),
        }
    }
    lib.set_import_keys(EntityKind::Track, &keys)?;
    for chunk in raw.chunks(HISTORY_BATCH) {
        let streams: Vec<StreamTrack> = chunk.iter().map(|(_, t)| t.clone()).collect();
        for ((remote, _), t) in chunk.iter().zip(lib.ensure_stream_tracks(&streams)?) {
            tracks.insert(remote.clone(), t);
        }
    }
    const DAY_MS: i64 = 86_400_000;
    const YT_LOCAL_OVERLAP_MS: i64 = 5 * 60_000;
    const YT_BATCH_EXTEND_CAP: usize = HISTORY_BATCH * 4;
    let mut named: HashMap<(Service, String, String), TrackId> = HashMap::new();
    let mut claimed_local: HashMap<String, i64> = HashMap::new();
    let mut new = 0;
    let mut order: Vec<usize> = (0..plays.len()).collect();
    order.sort_by_key(|&i| (plays[i].start_ms, i));
    let mut cursor = 0usize;
    while cursor < order.len() {
        let mut end = (cursor + HISTORY_BATCH).min(order.len());
        // Keep YouTube Takeout plays on the same UTC day (and within the ±5 min
        // overlap band across UTC midnight) inside one transaction where feasible,
        // while `claimed_local` carries matched local IDs across any batch split.
        if end < order.len() && plays[order[end - 1]].item.service == Service::Youtube {
            let max_end = (cursor + YT_BATCH_EXTEND_CAP).min(order.len());
            let day = plays[order[end - 1]].start_ms.div_euclid(DAY_MS);
            while end < max_end && plays[order[end]].item.service == Service::Youtube {
                let prev_ts = plays[order[end - 1]].start_ms;
                let next_ts = plays[order[end]].start_ms;
                let same_day = next_ts.div_euclid(DAY_MS) == day;
                let in_overlap_band = next_ts.saturating_sub(prev_ts) <= 2 * YT_LOCAL_OVERLAP_MS;
                if same_day || in_overlap_band {
                    end += 1;
                } else {
                    break;
                }
            }
        }
        let mut spotify_pairs: Vec<(Event, Option<Event>, bool)> = Vec::new();
        let mut youtube_pairs: Vec<(Event, Option<Event>)> = Vec::new();
        let mut other_events = Vec::new();
        for &idx in &order[cursor..end] {
            let p = &plays[idx];
            let track = match &p.item.id {
                Some(id) => match tracks.get(&RemoteId::new(p.item.service, id.clone())) {
                    Some(&t) => t,
                    None => continue,
                },
                None => {
                    let key = (p.item.service, sort_key(&p.item.artist), sort_key(&p.item.title));
                    match named.get(&key) {
                        Some(t) => *t,
                        None => {
                            let album = p.item.album.as_deref();
                            let t = lib.seen_track_by_name(p.item.service, &p.item.artist, &p.item.title, album)?;
                            named.insert(key, t);
                            t
                        }
                    }
                }
            };
            let kind = Some(p.item.service.source_kind());
            let position = p.ms_played.map(|ms| u32::try_from(ms).unwrap_or(u32::MAX));
            let minute_precision = p.precision == export::PlayPrecision::Minute;
            let context_id = Some(if p.item.service == Service::Spotify && minute_precision {
                "import:spotify_history_account".to_owned()
            } else {
                format!("import:{}_history", p.item.service.as_str())
            });
            let make = |ts: UnixMs, t: EventType| Event {
                id: event_id(ts, track, t),
                ts,
                track_id: track,
                source_kind: kind,
                event_type: t,
                position_ms: if t == EventType::Start { Some(0) } else { position },
                context: EventContext::Other,
                device: device.clone(),
                origin: Some(EventOrigin::Import),
                context_id: context_id.clone(),
                end_reason: None,
                attention: None,
                volume: None,
                actor: None,
            };
            let start_ev = make(p.start_ms, EventType::Start);
            let end = p
                .start_ms
                .saturating_add(i64::try_from(p.ms_played.unwrap_or(0)).unwrap_or(0));
            let end_ev = match p.outcome {
                Outcome::Complete => Some(make(end, EventType::Complete)),
                Outcome::Skip => Some(make(end, EventType::Skip)),
                Outcome::Unknown => None,
            };
            if p.item.service == Service::Spotify {
                spotify_pairs.push((start_ev, end_ev, minute_precision));
            } else if p.item.service == Service::Youtube {
                youtube_pairs.push((start_ev, end_ev));
            } else {
                other_events.push(start_ev);
                if let Some(end_ev) = end_ev {
                    other_events.push(end_ev);
                }
            }
        }
        if !spotify_pairs.is_empty() {
            new += lib.import_spotify_plays(&spotify_pairs)?;
        }
        if !youtube_pairs.is_empty() {
            let min_ts = youtube_pairs
                .iter()
                .map(|(s, _)| s.ts)
                .min()
                .unwrap_or(i64::MIN);
            let keep_from = min_ts.saturating_sub(YT_LOCAL_OVERLAP_MS);
            claimed_local.retain(|_, ts| *ts >= keep_from);
            new += lib.import_youtube_takeout_plays_with_claimed(&youtube_pairs, &mut claimed_local)?;
        }
        if !other_events.is_empty() {
            // A play is new when its start is.
            let (starts, ends): (Vec<Event>, Vec<Event>) =
                other_events.into_iter().partition(|e| e.event_type == EventType::Start);
            new += lib.import_events(&starts)?;
            lib.import_events(&ends)?;
        }
        cursor = end;
        progress(cursor);
    }
    Ok(new)
}

/// Marks the songs saved in the service's library (taste only, see the
/// module docs): on the library's track of the song, else on a stream
/// track outside the library. Returns how many tracks were not marked yet.
fn store_saved(
    lib: &Library,
    saved: &[Item],
    songs: &HashMap<RemoteId, TrackId>,
    shelf: &Shelf,
) -> Result<usize, nikgob_library::LibraryError> {
    let before = lib.saved_tracks()?.len();
    let mut marks: HashMap<Service, Vec<(String, TrackId)>> = HashMap::new();
    let mut raw: Vec<(RemoteId, StreamTrack)> = Vec::new();
    let mut keys: Vec<(String, Uuid)> = Vec::new();
    for i in saved {
        let Some(id) = &i.id else { continue };
        let remote = RemoteId::new(i.service, id.clone());
        let known = songs.get(&remote).map(|t| (*t, false)).or_else(|| known_song(lib, shelf, &remote, &Probe::of(i, None, true)));
        match known {
            Some((t, fresh)) => {
                if fresh {
                    keys.push((video_key(&remote), *t.as_uuid()));
                }
                marks.entry(i.service).or_default().push((id.clone(), t));
            }
            None => raw.push((remote, stream_of(i, id))),
        }
    }
    lib.set_import_keys(EntityKind::Track, &keys)?;
    let streams: Vec<StreamTrack> = raw.iter().map(|(_, t)| t.clone()).collect();
    for ((remote, _), t) in raw.iter().zip(lib.ensure_stream_tracks(&streams)?) {
        marks.entry(remote.service).or_default().push((remote.id.clone(), t));
    }
    for (service, list) in &marks {
        lib.mark_saved(*service, list)?;
    }
    Ok(lib.saved_tracks()?.len().saturating_sub(before))
}

/// The songs of the videos `ask` (a probe each) that the services list:
/// YouTube Music first, then Deezer; one request at a time, every answer
/// (a miss too) kept in the library's cache, and a service that asks to
/// wait is not asked again this time.
async fn catalogue_songs(
    job: u64,
    lib: &Library,
    services: &[Arc<dyn StreamService>],
    ask: &[(RemoteId, Probe)],
    tx: &Sender<Internal>,
) -> Vec<(RemoteId, StreamTrack)> {
    let mut out = Vec::new();
    let mut waiting = vec![false; services.len()];
    let mut asked = 0;
    let now = nikgob_library::now_ms();
    for (k, (remote, probe)) in ask.iter().enumerate() {
        let cached = lib.cache_get(&song_key(remote)).ok().flatten();
        let mut hit: Option<StreamTrack> = None;
        let known = match &cached {
            Some((_, v)) if v != "-" => {
                hit = serde_json::from_str(v).ok();
                hit.is_some()
            }
            Some((at, _)) => now - at < SONG_MISS_MS,
            None => false,
        };
        if !known && asked < SONG_LOOKUPS && waiting.iter().any(|w| !w) {
            if k % 10 == 0 {
                send(tx, ColdMsg::Progress {
                    job,
                    step: Step::PlaylistSongs { done: k + 1, all: ask.len() },
                    progress: Some(k as f32 / ask.len().max(1) as f32),
                });
            }
            let mut whole = true;
            for (s, svc) in services.iter().enumerate() {
                if waiting[s] {
                    whole = false;
                    continue;
                }
                if asked > 0 {
                    tokio::time::sleep(YT_LOOKUP_EVERY).await;
                }
                asked += 1;
                match svc.search_kind(&probe.query, SearchKind::Songs).await {
                    Ok(found) => {
                        hit = probe.pick(&found.tracks);
                        if hit.is_some() {
                            break;
                        }
                    }
                    Err(e @ StreamError::RateLimited { .. }) => {
                        log::warn!("{}: song look-ups for an export stopped: {e}", svc.service());
                        waiting[s] = true;
                        whole = false;
                    }
                    Err(e) => {
                        log::debug!("{}: «{}»: {e}", svc.service(), probe.query);
                        whole = false;
                    }
                }
            }
            let value = match &hit {
                Some(t) => serde_json::to_string(t).ok(),
                None => whole.then(|| "-".to_owned()),
            };
            if let Some(v) = value {
                let _ = lib.cache_put(&song_key(remote), now, &v);
            }
        }
        if let Some(t) = hit {
            out.push((remote.clone(), t));
        }
    }
    out
}

fn send(tx: &Sender<Internal>, m: ColdMsg) {
    let _ = tx.send(Internal::Stream(Msg::Cold(m)));
}

/// Whether an individual item inside a kept YouTube playlist has independent
/// musical validation allowing its video id into `known` (confirmed music ids).
/// Keeps playlist candidates separate from confirmed music ids so non-music
/// videos inside a >=30% mixed playlist never leak into listening history.
fn is_validated_playlist_music_item(
    item: &Item,
    explicit_music_playlist: bool,
    known: &HashSet<String>,
    music: &HashSet<String>,
    plain: &HashSet<String>,
    full: &HashMap<String, StreamTrack>,
    songs: &HashMap<RemoteId, TrackId>,
) -> bool {
    if item.service != Service::Youtube {
        return false;
    }
    let Some(id) = item.id.as_deref() else {
        return false;
    };
    if known.contains(id) {
        return true;
    }
    let title = full.get(id).map_or(item.title.as_str(), |t| t.title.as_str());
    if export::non_music_title(title) || nikgob_import::non_music_channel(&item.artist) {
        return false;
    }
    if songs.contains_key(&RemoteId::new(Service::Youtube, id.to_owned())) {
        return true;
    }
    if full.get(id).is_some_and(|t| t.kind == TrackKind::Song) {
        return true;
    }
    if music.contains(id) {
        return true;
    }
    if explicit_music_playlist && !plain.contains(id) {
        return true;
    }
    !title.trim().is_empty() && export::music_video_title(title)
}

/// Whether an entry from regular YouTube «Liked videos» (`LL`) has independent
/// musical evidence (unlike YouTube Music's `LM` liked music, ordinary YouTube
/// likes include non-music videos and are never promoted unconditionally).
fn is_validated_liked_video(
    item: &Item,
    known: &HashSet<String>,
    music: &HashSet<String>,
    plain: &HashSet<String>,
    full: &HashMap<String, StreamTrack>,
    songs: &HashMap<RemoteId, TrackId>,
    shelf: &Shelf,
) -> bool {
    if item.service != Service::Youtube {
        return false;
    }
    let Some(id) = item.id.as_deref() else {
        return false;
    };
    if known.contains(id) {
        return true;
    }
    let title = full.get(id).map_or(item.title.as_str(), |t| t.title.as_str());
    if export::non_music_title(title) || nikgob_import::non_music_channel(&item.artist) {
        return false;
    }
    if songs.contains_key(&RemoteId::new(Service::Youtube, id.to_owned())) {
        return true;
    }
    if music.contains(id) {
        return true;
    }
    if !plain.contains(id) && full.get(id).is_some_and(|t| t.kind == TrackKind::Song) {
        return true;
    }
    !title.trim().is_empty() && shelf.find(&Probe::of(item, None, false)).is_some()
}

/// Fast local classification shared by preview and commit so both agree on
/// detected music playlists and music plays without hitting the network.
struct ExportClassification {
    known: HashSet<String>,
    artists: HashSet<String>,
    music: HashSet<String>,
    plain: HashSet<String>,
    shelf: Shelf,
    confirmed_ll_likes: usize,
    skipped_playlists: usize,
    music_plays: usize,
}

fn classify_export(lib: &Library, data: &mut ExportData) -> ExportClassification {
    export::canonicalize_youtube_plays(&mut data.plays);
    export::infer_outcomes(&mut data.plays, |_| None);
    let mut known: HashSet<String> = data
        .likes
        .iter()
        .chain(&data.saved)
        .filter(|i| i.service == Service::Youtube)
        .filter_map(|i| i.id.clone())
        .collect();
    known.extend(
        lib.track_remote_ids()
            .unwrap_or_default()
            .into_iter()
            .filter(|r| r.service == Service::Youtube)
            .map(|r| r.id),
    );
    let match_rows = lib.match_rows().unwrap_or_default();
    let mut artists: HashSet<String> = lib
        .artist_names()
        .unwrap_or_default()
        .iter()
        .map(|(_, n)| export::artist_key(n))
        .collect();
    artists.extend(
        match_rows
            .iter()
            .flat_map(|r| r.artists.iter())
            .map(|a| export::artist_key(a)),
    );
    artists.extend(
        data.likes
            .iter()
            .chain(&data.saved)
            .flat_map(|i| std::iter::once(&i.artist).chain(&i.featured))
            .map(|a| export::artist_key(a)),
    );
    artists.extend(
        data.plays
            .iter()
            .filter(|p| p.watched.is_some_and(|w| w.topic))
            .map(|p| export::artist_key(&p.item.artist)),
    );
    artists.retain(|a| a.chars().count() >= 3);

    // Ordinary YouTube videos from a known artist channel do not pass solely
    // on channel match, but if a video matches a known track in the user's
    // library by title + artist it is confirmed music.
    let shelf = Shelf::new(match_rows);
    for p in &data.plays {
        let Some(w) = p.watched else { continue };
        if w.removed || w.topic || w.vevo || w.music_app || w.music_url {
            continue;
        }
        let Some(id) = p.item.id.as_deref() else { continue };
        if known.contains(id)
            || export::non_music_title(&p.item.title)
            || nikgob_import::non_music_channel(&p.item.artist)
        {
            continue;
        }
        let artist_k = export::artist_key(&p.item.artist);
        if artist_k.chars().count() >= 3
            && artists.contains(&artist_k)
            && shelf.find(&Probe::of(&p.item, None, true)).is_some()
        {
            known.insert(id.to_owned());
        }
    }

    let music: HashSet<String> = data
        .plays
        .iter()
        .filter(|p| {
            !p.watched.is_some_and(|w| w.removed)
                && (export::is_music_play(p, &known, &artists)
                    || (!export::non_music_title(&p.item.title)
                        && !nikgob_import::non_music_channel(&p.item.artist)
                        && export::music_video_title(&p.item.title)))
        })
        .map(|p| &p.item)
        .chain(&data.likes)
        .chain(&data.saved)
        .filter(|i| i.service == Service::Youtube)
        .filter_map(|i| i.id.clone())
        .collect();
    let plain = std::mem::take(&mut data.plain_watched);
    let mut skipped_playlists = 0;
    data.playlists.retain(|p| {
        let ok = p.explicit_music
            || p.service != Service::Youtube
            || music_playlist(&p.items, |id| is_music(id, &music, &plain, &HashMap::new()), true);
        if !ok {
            log::info!("export: playlist «{}» left out: not music", p.name);
            skipped_playlists += 1;
        }
        ok
    });
    let empty_full = HashMap::new();
    let empty_songs = HashMap::new();
    let mut preview_known = known.clone();
    let mut confirmed_ll_likes = 0usize;
    for item in &data.liked_video_candidates {
        if is_validated_liked_video(item, &known, &music, &plain, &empty_full, &empty_songs, &shelf) {
            confirmed_ll_likes += 1;
            if let Some(id) = &item.id {
                preview_known.insert(id.clone());
            }
        }
    }
    for p in &data.playlists {
        if p.service != Service::Youtube {
            continue;
        }
        for item in &p.items {
            if is_validated_playlist_music_item(
                item,
                p.explicit_music,
                &known,
                &music,
                &plain,
                &empty_full,
                &empty_songs,
            ) && let Some(id) = &item.id
            {
                preview_known.insert(id.clone());
            }
        }
    }
    let music_plays = data
        .plays
        .iter()
        .filter(|p| export::is_music_play(p, &preview_known, &artists))
        .count();
    ExportClassification {
        known,
        artists,
        music,
        plain,
        shelf,
        confirmed_ll_likes,
        skipped_playlists,
        music_plays,
    }
}

/// Applies user-selected import options after classification so preview indices
/// match `data.playlists` 1-to-1 and playlist classification stays accurate.
fn apply_import_options(data: &mut ExportData, options: &v::ExportImportOptions) {
    if let Some(selected) = &options.selected_playlists {
        let keep: HashSet<usize> = selected.iter().copied().collect();
        let mut idx = 0usize;
        data.playlists.retain(|_| {
            let ok = keep.contains(&idx);
            idx += 1;
            ok
        });
    }
    if !options.import_likes {
        data.likes.clear();
        data.liked_video_candidates.clear();
        data.albums.clear();
        data.artists.clear();
    }
    if !options.import_saved {
        data.saved.clear();
    }
    if !options.import_history {
        data.plays.clear();
    }
}

fn build_export_preview(path: PathBuf, lib: &Library, loc: Locale) -> v::ExportPreviewView {
    let source_name = path
        .file_name()
        .map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
    let mut data = match export::read_export(&path, true, loc) {
        Ok(d) => d,
        Err(e) => {
            return v::ExportPreviewView {
                path,
                source_name,
                loading: false,
                error: Some(e),
                services: Vec::new(),
                files: 0,
                total_plays: 0,
                music_plays: 0,
                likes: 0,
                saved: 0,
                playlists: Vec::new(),
                skipped_playlists: 0,
                problems: Vec::new(),
            };
        }
    };
    let cls = classify_export(lib, &mut data);
    let mut services = Vec::new();
    for svc in [Service::Spotify, Service::Youtube, Service::Soundcloud, Service::Deezer] {
        let present = data.plays.iter().any(|p| p.item.service == svc)
            || data.likes.iter().any(|i| i.service == svc)
            || (svc == Service::Youtube && cls.confirmed_ll_likes > 0)
            || (svc == Service::Spotify && (!data.albums.is_empty() || !data.artists.is_empty()))
            || data.saved.iter().any(|i| i.service == svc)
            || data.playlists.iter().any(|p| p.service == svc || p.items.iter().any(|i| i.service == svc));
        if present {
            services.push(svc);
        }
    }
    let playlists: Vec<v::ExportPreviewPlaylist> = data
        .playlists
        .iter()
        .enumerate()
        .map(|(index, p)| v::ExportPreviewPlaylist {
            index,
            name: p.name.clone(),
            service: p.service,
            tracks: p.items.len(),
        })
        .collect();
    let total_plays = data.plays.len() + data.takeout_stats.dropped_before_plays();
    let filtered_non_music = total_plays.saturating_sub(cls.music_plays);
    if filtered_non_music > 0 {
        log::info!(
            "export preview: {} of {total_plays} history entries are music ({filtered_non_music} filtered: {} ads, {} shorts, {} removed)",
            cls.music_plays,
            data.takeout_stats.filtered_ads,
            data.takeout_stats.filtered_shorts,
            data.takeout_stats.filtered_removed(),
        );
    }
    let total_likes = data.likes.len() + cls.confirmed_ll_likes;
    let empty = cls.music_plays == 0
        && total_likes == 0
        && data.albums.is_empty()
        && data.artists.is_empty()
        && data.saved.is_empty()
        && playlists.is_empty();
    let error = empty.then(|| {
        if !data.problems.is_empty() {
            data.problems.join("; ")
        } else if total_plays > 0 {
            nikgob_core::i18n::export_import::fmt_no_music_in_takeout_in(loc, total_plays)
        } else {
            nikgob_core::i18n::export_import_in(loc).empty_error.to_owned()
        }
    });
    v::ExportPreviewView {
        path,
        source_name,
        loading: false,
        error,
        services,
        files: data.files.len(),
        total_plays,
        music_plays: cls.music_plays,
        likes: total_likes,
        saved: data.saved.len(),
        playlists,
        skipped_playlists: cls.skipped_playlists,
        problems: data.problems,
    }
}

/// The whole background part of an export import with selective user options.
async fn read_export_with(
    job: u64,
    path: PathBuf,
    lib: Library,
    youtube: Option<Arc<dyn StreamService>>,
    deezer: Option<Arc<dyn StreamService>>,
    options: v::ExportImportOptions,
    loc: nikgob_core::i18n::Locale,
    tx: Sender<Internal>,
) -> Result<Box<Parsed>, ColdFailure> {
    let mut data: ExportData = tokio::task::spawn_blocking(move || export::read_export(&path, true, loc))
        .await
        .map_err(|e| ColdFailure::Words(e.to_string()))??;
    if data.is_empty() {
        return Err(ColdFailure::Reasons(vec![ColdProblem::Known(if data.problems.is_empty() {
            ColdProblemKind::ExportNotFound
        } else {
            ColdProblemKind::ExportRead { problems: data.problems.clone() }
        })]));
    }
    let cls = classify_export(&lib, &mut data);
    let mut known = cls.known;
    let artists = cls.artists;
    let music = cls.music;
    let plain = cls.plain;
    let shelf = Arc::new(cls.shelf);
    let mut skipped_playlists = cls.skipped_playlists;
    apply_import_options(&mut data, &options);
    let mut keep = |p: &export::ExportPlaylist, full: &HashMap<String, StreamTrack>, optimistic: bool| {
        let ok = p.explicit_music
            || p.service != Service::Youtube
            || music_playlist(&p.items, |id| is_music(id, &music, &plain, full), optimistic);
        if !ok {
            log::info!("export: playlist «{}» left out: not music", p.name);
            skipped_playlists += 1;
        }
        ok
    };
    // YouTube ids without a title (playlist CSVs): ask YouTube Music.
    let mut full = HashMap::new();
    if let Some(yt) = youtube.clone() {
        let mut seen = HashSet::new();
        let blank: Vec<String> = data
            .likes
            .iter()
            .chain(data.playlists.iter().flat_map(|p| &p.items))
            .chain(data.plays.iter().filter(|p| export::is_music_play(p, &known, &artists)).map(|p| &p.item))
            .chain(
                data.liked_video_candidates
                    .iter()
                    .filter(|i| i.id.as_deref().is_some_and(|id| !plain.contains(id))),
            )
            .filter(|i| i.service == Service::Youtube && i.title.is_empty())
            .filter_map(|i| i.id.clone())
            .filter(|id| seen.insert(id.clone()))
            // Known already (an earlier import, a like pull): nothing to ask.
            .filter(|id| {
                lib.track_by_remote(&RemoteId::new(Service::Youtube, id.clone()))
                    .ok()
                    .flatten()
                    .is_none()
            })
            .take(YT_LOOKUPS)
            .collect();
        if !blank.is_empty() {
            send(&tx, ColdMsg::Progress {
                job,
                step: Step::YtTitles { count: blank.len() },
                progress: None,
            });
            full = youtube_lookups(yt, blank).await;
        }
    }
    data.playlists.retain(|p| keep(p, &full, false));
    // Resolve songs for likes, kept playlists, and eligible `LL` candidates
    // BEFORE deciding which playlist/`LL` items are individually validated music
    // and BEFORE filtering watch history.
    let topic: HashSet<String> = data
        .plays
        .iter()
        .filter(|p| p.watched.is_some_and(|w| w.topic))
        .filter_map(|p| p.item.id.clone())
        .collect();
    let mut songs: HashMap<RemoteId, TrackId> = HashMap::new();
    let mut keys: Vec<(String, Uuid)> = Vec::new();
    let mut ask: Vec<(RemoteId, Probe)> = Vec::new();
    let mut seen = HashSet::new();
    // A playlist's name may name the work its songs are from.
    let listed = data
        .likes
        .iter()
        .map(|i| (i, "", false))
        .chain(data.playlists.iter().flat_map(|p| p.items.iter().map(|i| (i, p.name.as_str(), false))))
        .chain(data.liked_video_candidates.iter().filter_map(|i| {
            let id = i.id.as_deref()?;
            let title = full.get(id).map_or(i.title.as_str(), |t| t.title.as_str());
            if export::non_music_title(title) || nikgob_import::non_music_channel(&i.artist) {
                return None;
            }
            let eligible = music.contains(id)
                || (!plain.contains(id)
                    && (full.get(id).is_some_and(|t| t.kind == TrackKind::Song)
                        || (!title.trim().is_empty() && export::music_video_title(title))));
            eligible.then_some((i, "", true))
        }));
    for (i, list, is_ll_candidate) in listed {
        let Some(id) = &i.id else { continue };
        let remote = RemoteId::new(i.service, id.clone());
        if !seen.insert(remote.clone()) {
            continue;
        }
        let probe = probe_of(i, &full, i.service != Service::Youtube || topic.contains(id)).with_hint(list);
        match known_song(&lib, &shelf, &remote, &probe) {
            Some((t, fresh)) => {
                if fresh {
                    keys.push((video_key(&remote), *t.as_uuid()));
                }
                songs.insert(remote, t);
            }
            // Spotify's ids are its songs already; a video's song is asked
            // unless it carries explicit non-music title markers.
            None if i.service == Service::Youtube && !probe.is_empty() => {
                let title = full.get(id).map_or(i.title.as_str(), |t| t.title.as_str());
                if !export::non_music_title(title) && (!is_ll_candidate || !plain.contains(id)) {
                    ask.push((remote, probe));
                }
            }
            None => {}
        }
    }
    let services: Vec<Arc<dyn StreamService>> = [youtube, deezer].into_iter().flatten().collect();
    let hits = if ask.is_empty() || services.is_empty() {
        Vec::new()
    } else {
        catalogue_songs(job, &lib, &services, &ask, &tx).await
    };
    let mut found = Vec::new();
    for (remote, hit) in hits {
        let probe = Probe::of_track(&hit);
        let t = match shelf.find(&probe) {
            Some(t) => {
                alias(&lib, &shelf, &probe, t);
                t
            }
            None => match lib.ensure_stream_tracks(std::slice::from_ref(&hit)) {
                Ok(ids) => ids[0],
                Err(e) => {
                    log::warn!("export: {}: {e}", hit.id);
                    continue;
                }
            },
        };
        keys.push((video_key(&remote), *t.as_uuid()));
        songs.insert(remote, t);
        found.push(hit);
    }
    if let Err(e) = lib.set_import_keys(EntityKind::Track, &keys) {
        log::warn!("export: import keys: {e}");
    }
    // Promote ONLY individually confirmed music entries from regular YouTube
    // `LL` likes and kept playlists into `known` (and `data.likes` for `LL`).
    let mut existing_like_ids: HashSet<String> = data
        .likes
        .iter()
        .filter(|i| i.service == Service::Youtube)
        .filter_map(|i| i.id.clone())
        .collect();
    for item in std::mem::take(&mut data.liked_video_candidates) {
        if is_validated_liked_video(&item, &known, &music, &plain, &full, &songs, &shelf)
            && let Some(id) = item.id.clone()
        {
            known.insert(id.clone());
            if existing_like_ids.insert(id) {
                data.likes.push(item);
            }
        }
    }
    for p in &data.playlists {
        if p.service != Service::Youtube {
            continue;
        }
        for item in &p.items {
            if is_validated_playlist_music_item(
                item,
                p.explicit_music,
                &known,
                &music,
                &plain,
                &full,
                &songs,
            ) && let Some(id) = &item.id
            {
                known.insert(id.clone());
            }
        }
    }
    let read = data.plays.len() + data.takeout_stats.dropped_before_plays();
    data.plays.retain(|p| export::is_music_play(p, &known, &artists));
    if data.plays.len() < read {
        let filtered = read.saturating_sub(data.plays.len());
        log::info!(
            "export: {} of {read} history entries are music ({filtered} filtered: {} ads, {} shorts, {} removed)",
            data.plays.len(),
            data.takeout_stats.filtered_ads,
            data.takeout_stats.filtered_shorts,
            data.takeout_stats.filtered_removed(),
        );
    }
    let wanted_of = |i: &Item| match i.id.as_ref().and_then(|id| songs.get(&RemoteId::new(i.service, id.clone()))) {
        Some(t) => Wanted::Known(*t),
        None => wanted(i, &full),
    };
    let plays = data.plays.len();
    let likes: Vec<Wanted> = data.likes.iter().map(wanted_of).collect();
    // Of a music playlist, the videos that are no music stay out.
    let keep_video = |i: &Item, list: &str| {
        let Some(id) = i.id.as_ref().filter(|_| i.service == Service::Youtube) else { return true };
        let title = full.get(id).map_or(i.title.as_str(), |t| t.title.as_str());
        let song = songs.contains_key(&RemoteId::new(i.service, id.clone()));
        if no_music_video(is_music(id, &music, &plain, &full), song, title) {
            log::info!("export: «{title}» of «{list}» left out: not music");
            return false;
        }
        true
    };
    let mut playlists: Vec<PendingPlaylist> = Vec::with_capacity(data.playlists.len());
    for p in &data.playlists {
        let tracks: Vec<Wanted> = p.items.iter().filter(|i| keep_video(i, &p.name)).map(wanted_of).collect();
        if tracks.is_empty() {
            if p.service == Service::Youtube {
                log::info!("export: playlist «{}» left out: no music tracks left", p.name);
                skipped_playlists += 1;
            }
            continue;
        }
        playlists.push(PendingPlaylist {
            service: p.service,
            name: p.name.clone(),
            remote: p.remote.clone().map(|id| RemoteId::new(p.service, id)),
            tracks,
            fetched: None,
        });
    }
    let files = data.files.len();
    let problems = data.problems.clone();
    let saved = data.saved.len();
    let progress_tx = tx.clone();
    let albums_to_import = std::mem::take(&mut data.albums);
    let artists_to_import = std::mem::take(&mut data.artists);
    let (new_plays, new_saved) = tokio::task::spawn_blocking(move || {
        let new_saved = store_saved(&lib, &data.saved, &songs, &shelf).map_err(|e| ColdFailure::Words(e.to_string()))?;
        if !albums_to_import.is_empty() {
            let stream_albums: Vec<nikgob_core::streaming::StreamAlbum> = albums_to_import
                .into_iter()
                .map(|a| nikgob_core::streaming::StreamAlbum {
                    id: RemoteId::new(Service::Spotify, a.id.unwrap_or_default()),
                    title: a.title,
                    artists: (!a.artist.is_empty())
                        .then(|| vec![ArtistRef::new(None, a.artist)])
                        .unwrap_or_default(),
                    year: None,
                    release_date: None,
                    release_type: nikgob_core::model::ReleaseType::Album,
                    cover_url: None,
                    total_tracks: None,
                    tracks: Vec::new(),
                })
                .collect();
            if let Err(e) = nikgob_import::import_saved_albums(&lib, &stream_albums) {
                log::warn!("export: spotify saved albums: {e}");
            }
        }
        if !artists_to_import.is_empty() {
            let stream_artists: Vec<nikgob_core::streaming::StreamArtist> = artists_to_import
                .into_iter()
                .map(|a| nikgob_core::streaming::StreamArtist {
                    id: RemoteId::new(Service::Spotify, a.id.unwrap_or_default()),
                    name: a.name,
                    image_url: None,
                    albums: Vec::new(),
                })
                .collect();
            if let Err(e) = nikgob_import::import_followed_artists(&lib, &stream_artists) {
                log::warn!("export: spotify followed artists: {e}");
            }
        }
        let progress = |done: usize| {
            let done = done.min(plays);
            send(&progress_tx, ColdMsg::Progress {
                job,
                step: Step::History { done, all: plays },
                progress: Some(done as f32 / plays.max(1) as f32),
            });
        };
        let new_plays =
            store_history(&lib, &data.plays, &full, &shelf, &progress).map_err(|e| ColdFailure::Words(e.to_string()))?;
        Ok::<_, ColdFailure>((new_plays, new_saved))
    })
    .await
    .map_err(|e| ColdFailure::Words(e.to_string()))??;
    Ok(Box::new(Parsed {
        plays,
        new_plays,
        saved,
        new_saved,
        found,
        likes,
        playlists,
        skipped_playlists,
        files,
        problems,
    }))
}

/// The API part: likes, the user's playlists with their tracks, recent plays.
async fn fetch_service(job: u64, svc: Arc<dyn StreamService>, tx: Sender<Internal>) -> Fetched {
    let progress = |step: Step, progress: Option<f32>| {
        send(&tx, ColdMsg::Progress { job, step, progress });
    };
    progress(Step::Likes, None);
    let liked = svc.liked().await;
    progress(Step::Playlists, None);
    let mut listed = svc.my_playlists().await;
    if let Err(StreamError::RateLimited { retry_after }) = &listed {
        tokio::time::sleep(retry_after.unwrap_or(Duration::from_secs(5)).min(Duration::from_secs(30))).await;
        listed = svc.my_playlists().await;
    }
    let (mut mine, playlists_err) = match listed {
        Ok(list) => (list, None),
        Err(e) => {
            log::warn!("{}: my_playlists: {e}", svc.service());
            (Vec::new(), Some(e))
        }
    };
    // YouTube Music lists liked songs (LM), watch later (WL) and podcast
    // episodes for later (SE) alongside user playlists: leave those out and
    // deduplicate by remote id across pages.
    let mut seen_ids = HashSet::new();
    mine.retain(|p| {
        !(p.id.service == Service::Youtube && matches!(p.id.id.as_str(), "LM" | "SE" | "WL"))
            && seen_ids.insert(p.id.id.clone())
    });
    let mut playlists = Vec::new();
    let mut missed = 0;
    for (i, p) in mine.iter().enumerate() {
        progress(
            Step::PlaylistsOf { done: i + 1, all: mine.len() },
            Some(i as f32 / mine.len().max(1) as f32),
        );
        let mut r = svc.playlist(&p.id.id).await;
        if let Err(StreamError::RateLimited { retry_after }) = &r {
            tokio::time::sleep(retry_after.unwrap_or(Duration::from_secs(5)).min(Duration::from_secs(30))).await;
            r = svc.playlist(&p.id.id).await;
        }
        match r {
            Ok(mut full) => {
                if full.name.trim().is_empty() && !p.name.trim().is_empty() {
                    full.name.clone_from(&p.name);
                }
                playlists.push(full);
            }
            Err(e) => {
                log::warn!("{}: playlist {}: {e}", svc.service(), p.id);
                missed += 1;
            }
        }
    }
    progress(Step::RecentPlays, None);
    let recent = svc.recent().await;
    Fetched {
        liked,
        playlists,
        playlists_err,
        missed,
        recent,
    }
}

impl Worker {
    fn cold_job(&mut self, origin: Origin, title: String) -> Option<u64> {
        let s = activity_in(self.locale());
        if self.streaming.cold.jobs.values().any(|j| j.origin == origin) {
            self.toast_info(s.import_running, None);
            return None;
        }
        self.streaming.cold.next += 1;
        let id = IMPORT_ID | STREAM_JOB | self.streaming.cold.next;
        self.streaming.cold.jobs.insert(
            id,
            ColdJob {
                origin,
                title,
                step: Step::Preparing,
                progress: None,
                counts: Counts::default(),
                likes: VecDeque::new(),
                playlists: VecDeque::new(),
                steps: 0,
                problems: Vec::new(),
                queue_wishlist: false,
            },
        );
        self.publish_cold_jobs();
        self.toast_work(s.import_started, None);
        Some(id)
    }

    /// `Command::ImportFromService`.
    pub(crate) fn import_from_service(&mut self, service: Service) {
        let Some(svc) = self.service(service) else {
            self.toast_err(self.off_text(service), None);
            return;
        };
        if !svc.account().is_logged_in() {
            let msg = nikgob_core::i18n::ErrorStrings::sign_in_service_first_in(self.locale(), service.display_name());
            self.toast_err(msg, None);
            return;
        }
        // Importing likes/playlists from a service while downloaded-only is on
        // would hide every imported stream track from Library immediately.
        if self.state.read().prefs.library_only_downloaded {
            let mut prefs = self.state.read().prefs.clone();
            prefs.library_only_downloaded = false;
            self.set_prefs(Box::new(prefs));
        }
        let title = StoredLine::ImportFromService { service }.encode();
        let Some(job) = self.cold_job(Origin::Service(service), title) else {
            return;
        };
        let tx = self.streaming.internal.clone();
        self.streaming.spawn(async move {
            let fetched = Box::new(fetch_service(job, svc, tx).await);
            Msg::Cold(ColdMsg::Fetched { job, service, fetched })
        });
    }

    /// `Command::PreviewExportFiles`: read-only archive inspection before importing.
    pub(crate) fn preview_export_files(&mut self, path: PathBuf) {
        self.export_preview_seq = self.export_preview_seq.wrapping_add(1);
        let seq = self.export_preview_seq;
        let source_name = path
            .file_name()
            .map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
        self.publish(|s| {
            s.export_preview = Some(v::ExportPreviewView {
                path: path.clone(),
                source_name,
                loading: true,
                error: None,
                services: Vec::new(),
                files: 0,
                total_plays: 0,
                music_plays: 0,
                likes: 0,
                saved: 0,
                playlists: Vec::new(),
                skipped_playlists: 0,
                problems: Vec::new(),
            });
        });
        let lib = self.lib.clone();
        let loc = self.locale();
        let later = self.later_tx.clone();
        let work = move || {
            let preview = build_export_preview(path, &lib, loc);
            let _ = later.send(crate::Later::new("export preview", move |w| {
                if w.export_preview_seq != seq {
                    return;
                }
                w.publish(|s| s.export_preview = Some(preview));
            }));
        };
        if let Err(e) = std::thread::Builder::new().name("export-preview".into()).spawn(work) {
            log::warn!("export preview: cannot spawn thread: {e}");
            self.publish(|s| {
                if let Some(p) = &mut s.export_preview {
                    p.loading = false;
                    p.error = Some(e.to_string());
                }
            });
        }
    }

    /// `Command::CloseExportPreview`.
    pub(crate) fn close_export_preview(&mut self) {
        self.export_preview_seq = self.export_preview_seq.wrapping_add(1);
        self.publish(|s| s.export_preview = None);
    }

    /// `Command::CommitExportFiles`.
    pub(crate) fn commit_export_files(&mut self, path: PathBuf, options: v::ExportImportOptions) {
        self.close_export_preview();
        let name = path
            .file_name()
            .map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
        let title = StoredLine::ImportExport { name }.encode();
        let Some(job) = self.cold_job(Origin::Files(path.clone()), title) else {
            return;
        };
        if let Some(j) = self.streaming.cold.jobs.get_mut(&job) {
            j.queue_wishlist = options.queue_wishlist;
        }
        let lib = self.lib.clone();
        let youtube = self.service(Service::Youtube);
        let deezer = self.service(Service::Deezer);
        let loc = self.locale();
        let tx = self.streaming.internal.clone();
        self.streaming.spawn(async move {
            let result = read_export_with(job, path, lib, youtube, deezer, options, loc, tx).await;
            Msg::Cold(ColdMsg::Parsed { job, result })
        });
    }

    /// `Command::ImportExportFiles` (direct import with default options).
    pub(crate) fn import_export_files(&mut self, path: PathBuf) {
        let saved = self.state.read().prefs.import_saved_songs;
        self.commit_export_files(
            path,
            v::ExportImportOptions {
                import_saved: saved,
                ..Default::default()
            },
        );
    }

    pub(crate) fn cold_msg(&mut self, m: ColdMsg) {
        match m {
            ColdMsg::Progress { job, step, progress } => {
                if let Some(j) = self.streaming.cold.jobs.get_mut(&job) {
                    j.step = step;
                    j.progress = progress;
                    self.publish_cold_jobs();
                }
            }
            ColdMsg::Parsed { job, result } => self.export_parsed(job, result),
            ColdMsg::Fetched { job, service, fetched } => self.service_fetched(job, service, *fetched),
            ColdMsg::Step(job) => self.cold_step(job),
            ColdMsg::Enriched { service, results } => self.enriched(service, results),
        }
    }

    fn export_parsed(&mut self, job: u64, result: Result<Box<Parsed>, ColdFailure>) {
        let Some(j) = self.streaming.cold.jobs.get_mut(&job) else { return };
        match result {
            Ok(p) => {
                log::info!(
                    "export: {} files, {} plays ({} new), {} likes, {} playlists",
                    p.files,
                    p.plays,
                    p.new_plays,
                    p.likes.len(),
                    p.playlists.len()
                );
                let p = *p;
                j.counts.plays = p.plays;
                j.counts.new_plays = p.new_plays;
                j.counts.saved = p.saved;
                j.counts.new_saved = p.new_saved;
                j.counts.skipped_playlists = p.skipped_playlists;
                j.problems = p.problems.into_iter().map(ColdProblem::Words).collect();
                j.steps = p.likes.len().div_ceil(LIKES_PER_STEP) + p.playlists.len();
                j.likes = p.likes.into();
                j.playlists = p.playlists.into();
                self.streaming.learn(&p.found);
                self.cold_step(job);
            }
            Err(e) => self.cold_finish(job, Some(e)),
        }
    }

    fn service_fetched(&mut self, job: u64, service: Service, f: Fetched) {
        if !self.streaming.cold.jobs.contains_key(&job) {
            return;
        }
        let mut problems = Vec::new();
        let mut counts = Counts::default();
        match &f.liked {
            Ok(liked) => {
                self.streaming.learn(liked);
                counts.likes = liked.len();
                counts.new_likes = self.apply_remote_likes(service, liked, true, false);
            }
            Err(e) => problems.push(ColdProblem::Known(ColdProblemKind::Likes { why: service_error_words(e) })),
        }
        match &f.recent {
            Ok(recent) => {
                counts.plays = recent.len();
                counts.new_plays = self.store_recent(recent);
            }
            Err(e) => {
                problems.push(ColdProblem::Known(ColdProblemKind::History { why: service_error_words(e) }))
            }
        }
        if let Some(e) = &f.playlists_err {
            let loc = self.locale();
            let why = service_error_words(e).words_in(loc);
            problems.push(ColdProblem::Words(format!("{}: {why}", activity_in(loc).playlists.to_lowercase())));
        }
        if f.missed > 0 {
            problems.push(ColdProblem::Known(ColdProblemKind::PlaylistsNotOpened { count: f.missed }));
        }
        let playlists: Vec<PendingPlaylist> = f
            .playlists
            .into_iter()
            .map(|p| PendingPlaylist {
                service,
                name: p.name.clone(),
                remote: Some(p.id.clone()),
                tracks: p.tracks.iter().cloned().map(|t| Wanted::Stream(Box::new(t))).collect(),
                fetched: Some(p),
            })
            .collect();
        let Some(j) = self.streaming.cold.jobs.get_mut(&job) else { return };
        j.counts = counts;
        j.problems = problems;
        j.steps = playlists.len();
        j.playlists = playlists.into();
        if f.liked.is_err() && f.recent.is_err() && j.playlists.is_empty() {
            let why = ColdFailure::Reasons(j.problems.clone());
            self.cold_finish(job, Some(why));
            return;
        }
        self.cold_step(job);
    }

    /// Recent plays from the API as events (minus the plays this app
    /// recorded itself); returns how many are new.
    fn store_recent(&mut self, recent: &[Played]) -> usize {
        const DAY_MS: i64 = 86_400_000;
        let tracks: Vec<StreamTrack> = recent.iter().map(|p| p.track.clone()).collect();
        self.streaming.learn(&tracks);
        let Some(ids) = self.log_err(activity_in(self.locale()).history_err, self.lib.ensure_stream_tracks(&tracks)) else {
            return 0;
        };
        let now = nikgob_library::now_ms();
        let device = DeviceId::from(IMPORT_DEVICE);
        let mut events = Vec::new();
        let mut daily_pairs = Vec::new();
        for (p, &track) in recent.iter().zip(&ids) {
            let len = p.track.duration_ms.unwrap_or(0) as i64;
            let kind = Some(p.track.id.service.source_kind());
            let context_id = Some(format!("import:{}_recent", p.track.id.service.as_str()));
            if p.track.id.service == Service::Youtube {
                // YouTube Music history has day-only granularity. Clamp both
                // Start and Complete inside the same UTC day and `<= now` so
                // Complete never spills across UTC midnight or into the future,
                // and deduplicate by `(track_id, utc_day)` multiset count.
                let day_start = p.at_ms.div_euclid(DAY_MS).saturating_mul(DAY_MS);
                let day_end = day_start.saturating_add(DAY_MS - 1);
                let max_end = day_end.min(now).max(day_start);
                let mut start_ts = p.at_ms.clamp(day_start, max_end);
                let mut end_ts = start_ts.saturating_add(len.max(0));
                if end_ts > max_end {
                    end_ts = max_end;
                    start_ts = end_ts.saturating_sub(len.max(0)).max(day_start);
                }
                let mk = |ts: UnixMs, t: EventType, pos: Option<u32>| Event {
                    id: event_id(ts, track, t),
                    ts,
                    track_id: track,
                    source_kind: kind,
                    event_type: t,
                    position_ms: pos,
                    context: EventContext::Other,
                    device: device.clone(),
                    origin: Some(EventOrigin::Import),
                    context_id: context_id.clone(),
                    end_reason: None,
                    attention: None,
                    volume: None,
                    actor: None,
                };
                daily_pairs.push((
                    mk(start_ts, EventType::Start, Some(0)),
                    mk(end_ts, EventType::Complete, u32::try_from(len.max(0)).ok()),
                ));
                continue;
            }
            let own = self.lib.events_of_track(track, 50).unwrap_or_default();
            let same = own.iter().any(|e| {
                e.event_type == EventType::Start
                    && e.device.as_str() != IMPORT_DEVICE
                    && (e.ts - p.at_ms).abs() <= len + SAME_PLAY_MS
            });
            if same {
                continue;
            }
            for (ts, t, pos) in [
                (p.at_ms, EventType::Start, Some(0)),
                (p.at_ms + len, EventType::Complete, u32::try_from(len).ok()),
            ] {
                events.push(Event {
                    id: event_id(ts, track, t),
                    ts,
                    track_id: track,
                    source_kind: kind,
                    event_type: t,
                    position_ms: pos,
                    context: EventContext::Other,
                    device: device.clone(),
                    origin: Some(EventOrigin::Import),
                    context_id: context_id.clone(),
                    end_reason: None,
                    attention: None,
                    volume: None,
                    actor: None,
                });
            }
        }
        let mut new = 0usize;
        if !daily_pairs.is_empty() {
            new += self
                .log_err(activity_in(self.locale()).history_err, self.lib.import_daily_plays(&daily_pairs))
                .unwrap_or(0);
        }
        if !events.is_empty() {
            let (starts, ends): (Vec<Event>, Vec<Event>) =
                events.into_iter().partition(|e| e.event_type == EventType::Start);
            new += self.log_err(activity_in(self.locale()).history_err, self.lib.import_events(&starts)).unwrap_or(0);
            let _ = self.log_err(activity_in(self.locale()).history_err, self.lib.import_events(&ends));
        }
        new
    }

    /// One step of a job's worker part: a batch of likes, or one playlist.
    fn cold_step(&mut self, job: u64) {
        let Some(j) = self.streaming.cold.jobs.get_mut(&job) else { return };
        if !j.likes.is_empty() {
            let n = j.likes.len().min(LIKES_PER_STEP);
            let batch: Vec<Wanted> = j.likes.drain(..n).collect();
            let queue_wishlist = j.queue_wishlist;
            let (found, new) = self.import_likes(&batch, queue_wishlist);
            let Some(j) = self.streaming.cold.jobs.get_mut(&job) else { return };
            j.counts.likes += found;
            j.counts.new_likes += new;
        } else if let Some(p) = j.playlists.pop_front() {
            let new = self.import_playlist(p);
            let Some(j) = self.streaming.cold.jobs.get_mut(&job) else { return };
            j.counts.playlists += 1;
            j.counts.new_playlists += usize::from(new);
        } else {
            self.cold_finish(job, None);
            return;
        }
        let Some(j) = self.streaming.cold.jobs.get_mut(&job) else { return };
        let left = j.likes.len().div_ceil(LIKES_PER_STEP) + j.playlists.len();
        j.step = Step::Imported { counts: j.counts };
        j.progress = Some(1.0 - left as f32 / j.steps.max(1) as f32);
        self.publish_cold_jobs();
        let _ = self
            .streaming
            .internal
            .send(Internal::Stream(Msg::Cold(ColdMsg::Step(job))));
    }

    /// Library tracks of what an import wants; `None` for a named track the
    /// library does not know.
    fn resolve_wanted(&mut self, wanted: &[Wanted]) -> Vec<Option<TrackId>> {
        let streams: Vec<StreamTrack> = wanted
            .iter()
            .filter_map(|w| match w {
                Wanted::Stream(t) => Some((**t).clone()),
                Wanted::Known(_) | Wanted::Named { .. } => None,
            })
            .collect();
        self.streaming.learn(&streams);
        let what = activity_in(self.locale()).import_err;
        let mut ids = self
            .log_err(what, self.lib.ensure_stream_tracks(&streams))
            .unwrap_or_default()
            .into_iter();
        wanted
            .iter()
            .map(|w| match w {
                Wanted::Known(t) => Some(*t),
                Wanted::Stream(_) => ids.next(),
                Wanted::Named { artist, title } => self.lib.track_by_name(artist, title).ok().flatten(),
            })
            .collect()
    }

    /// Likes from an export file; returns (found, new). The likes are not
    /// pushed back: they came from the service. Nothing is downloaded unless
    /// `queue_wishlist` is explicitly enabled by the user.
    fn import_likes(&mut self, batch: &[Wanted], queue_wishlist: bool) -> (usize, usize) {
        let mut found = 0;
        let mut new = 0;
        let mut wished = false;
        for track in self.resolve_wanted(batch).into_iter().flatten() {
            found += 1;
            match self.lib.like_state(LikeTarget::Track(track)).unwrap_or(None) {
                Some(false) => continue, // unliked by the user since
                Some(true) => {}
                None => {
                    if self.lib.like(track).is_err() {
                        continue;
                    }
                    new += 1;
                }
            }
            if queue_wishlist && self.wish_for_like(track, nikgob_core::model::WishlistOrigin::Like) {
                wished = true;
            }
        }
        if wished {
            self.publish_wishlist();
            self.wish_tick();
        }
        (found, new)
    }

    /// Creates (or, linked already, syncs) one imported playlist; `true`
    /// when a playlist was created.
    fn import_playlist(&mut self, p: PendingPlaylist) -> bool {
        let key = format!("{}:{}", p.service.as_str(), sort_key(&p.name));
        if let Some(remote) = &p.remote
            && let Some(link) = self.lib.playlist_by_remote(remote).ok().flatten()
        {
            let alive = self.lib.get_playlist(link.playlist_id).ok().flatten().is_some();
            if alive && let Some(fetched) = &p.fetched {
                if link.sync_mode != PlaylistSyncMode::Once {
                    self.apply_sync(link.playlist_id, fetched);
                } else if !fetched.tracks.is_empty()
                    && self.lib.playlist_len(link.playlist_id).ok() == Some(0)
                {
                    let what = activity_in(self.locale()).playlist_err;
                    let mut seen_tracks = HashSet::new();
                    let tracks: Vec<TrackId> = self
                        .resolve_wanted(&p.tracks)
                        .into_iter()
                        .flatten()
                        .filter(|t| seen_tracks.insert(*t))
                        .collect();
                    let _ = self.log_err(what, self.lib.playlist_add_many(link.playlist_id, &tracks));
                }
            }
            return false; // known (or deleted here on purpose)
        }
        let earlier = self
            .lib
            .import_key(EntityKind::Playlist, &key)
            .ok()
            .flatten()
            .map(PlaylistId::from_uuid);
        if let Some(pid) = earlier {
            let alive = self.lib.get_playlist(pid).ok().flatten().is_some();
            let linked = self.lib.playlist_remote(pid).ok().flatten().is_some();
            // A playlist of an export file meets its counterpart in the API.
            if alive
                && !linked
                && let (Some(remote), Some(fetched)) = (&p.remote, &p.fetched)
            {
                let mode = self.import_mode(fetched);
                let _ = self.lib.put_playlist_remote(&PlaylistRemote {
                    playlist_id: pid,
                    remote: remote.clone(),
                    sync_mode: mode,
                    remote_version: None,
                    synced_at: None,
                    base_json: None,
                });
                if mode != PlaylistSyncMode::Once {
                    self.apply_sync(pid, fetched);
                }
            }
            return false;
        }
        let mut seen_tracks = HashSet::new();
        let tracks: Vec<TrackId> = self
            .resolve_wanted(&p.tracks)
            .into_iter()
            .flatten()
            .filter(|t| seen_tracks.insert(*t))
            .collect();
        if tracks.is_empty() && p.fetched.is_none() {
            return false;
        }
        let what = activity_in(self.locale()).playlist_err;
        let Some(created) = self.log_err(what, self.lib.create_playlist(&p.name)) else {
            return false;
        };
        let pid = created.id;
        let _ = self.log_err(what, self.lib.playlist_add_many(pid, &tracks));
        // A playlist of an album's songs in its order: its streams between
        // two files are the files between them.
        let _ = self.log_err(what, self.lib.fold_playlist_gaps(pid));
        let now = self.sync_stamp(pid);
        match (&p.remote, &p.fetched) {
            (Some(remote), Some(fetched)) => {
                let ids: Vec<String> = fetched.tracks.iter().map(|t| t.id.id.clone()).collect();
                let _ = self.lib.put_playlist_remote(&PlaylistRemote {
                    playlist_id: pid,
                    remote: remote.clone(),
                    sync_mode: self.import_mode(fetched),
                    remote_version: fetched.version.clone(),
                    synced_at: Some(now),
                    base_json: serde_json::to_string(&ids).ok(),
                });
            }
            (Some(remote), None) => {
                let ids: Vec<String> = p
                    .tracks
                    .iter()
                    .filter_map(|w| match w {
                        Wanted::Stream(t) => Some(t.id.id.clone()),
                        Wanted::Known(_) | Wanted::Named { .. } => None,
                    })
                    .collect();
                let _ = self.lib.put_playlist_remote(&PlaylistRemote {
                    playlist_id: pid,
                    remote: remote.clone(),
                    sync_mode: PlaylistSyncMode::Once,
                    remote_version: None,
                    synced_at: Some(now),
                    base_json: serde_json::to_string(&ids).ok(),
                });
            }
            (None, _) => {}
        }
        let _ = self.lib.set_import_key(EntityKind::Playlist, &key, *pid.as_uuid());
        true
    }

    /// The sync mode of a playlist imported from the API: the default, but
    /// someone else's playlist can only be followed.
    fn import_mode(&self, p: &StreamPlaylist) -> PlaylistSyncMode {
        match self.state.read().prefs.playlist_sync_default {
            PlaylistSyncMode::TwoWay if !p.editable => PlaylistSyncMode::Follow,
            m => m,
        }
    }

    fn cold_finish(&mut self, job: u64, why: Option<ColdFailure>) {
        let loc = self.locale();
        let Some(j) = self.streaming.cold.jobs.remove(&job) else { return };
        let text = match &why {
            Some(why) => format!("{}: {}", activity_in(loc).import_failed, why.words_in(loc)),
            None => summary_in(loc, &j.counts),
        };
        let (subtitle, error) = match &why {
            Some(why) => (
                StoredLine::ColdFailed { detail: why.clone() }.encode(),
                Some(StoredLine::ColdReason { detail: why.clone() }.encode()),
            ),
            None => (
                StoredLine::ColdSummary {
                    found: j.counts.found(),
                    new: j.counts.found_new(),
                    skipped: j.counts.skipped_playlists,
                    problems: j.problems.clone(),
                }
                .encode(),
                None,
            ),
        };
        let has_new = j.counts.new_plays + j.counts.new_likes + j.counts.new_saved + j.counts.new_playlists > 0;
        let _ = self.lib.log_job("import", &j.title, &subtitle, error.as_deref());
        let cold = &mut self.streaming.cold;
        cold.history.push_front(v::Job {
            id: job,
            title: j.title,
            subtitle,
            progress: Some(1.0),
            rate: None,
            eta: None,
            paused: false,
            queued: false,
            controllable: false,
            pausable: false,
            error,
            at: nikgob_library::now_ms(),
        });
        cold.history.truncate(HISTORY_KEEP);
        self.publish_cold_jobs();
        if why.is_some() {
            self.toast_err(text, None);
        } else if has_new {
            self.toast_ok(text, None);
        } else {
            self.toast_info(text, None);
        }
        self.after_like_change(crate::Held::Tracks(None), Vec::new());
        if why.is_none() && j.counts.plays > 0 {
            if self.stats_seq > 0 {
                let period = self.state.read().stats.period;
                self.refresh_stats(period);
            }
            if self.history_seq > 0 {
                self.load_history();
            }
        }
        self.publish_wishlist();
        self.wish_tick();
        self.enrich_tick();
    }

    /// The cold-start jobs into "Загрузки" (the importer's own jobs share the
    /// id space; see [`STREAM_JOB`]).
    pub(crate) fn publish_cold_jobs(&mut self) {
        let loc = self.locale();
        let active: Vec<v::Job> = self
            .streaming
            .cold
            .jobs
            .iter()
            .map(|(&id, j)| v::Job {
                id,
                title: status::job_line_words_in(loc, &j.title),
                subtitle: j.step.words_in(loc),
                progress: j.progress,
                rate: None,
                eta: None,
                paused: false,
                queued: false,
                controllable: false,
                pausable: false,
                error: None,
                at: 0,
            })
            .collect();
        let history: Vec<v::Job> =
            self.streaming.cold.history.iter().map(|j| crate::import::shown_job_in(loc, j)).collect();
        let (next_active, next_history) = {
            let s = self.state.read();
            let mut a = s.downloads.active.clone();
            crate::running::put_jobs(&mut a, crate::running::JobKind::Cold, active);
            let mut h: Vec<_> = s.downloads.history.iter().filter(|j| j.id & STREAM_JOB == 0).cloned().collect();
            h.extend(history);
            crate::import::sort_history(&mut h);
            (a, h)
        };
        let mut old = None;
        self.publish(|s| {
            let oa = std::mem::replace(&mut s.downloads.active, next_active);
            let oh = std::mem::replace(&mut s.downloads.history, next_history);
            old = Some((oa, oh));
        });
        drop(old);
    }

    // ------------------------------------------------------------ enrichment

    /// Completes tracks an export made without their metadata, a small batch
    /// per service at a time (Spotify only when logged in: its catalog
    /// needs the Web API token).
    pub(crate) fn enrich_tick(&mut self) {
        if !self.background_enrichment() {
            return;
        }
        for &service in Service::ALL {
            let Some(svc) = self.service(service) else { continue };
            if service == Service::Spotify && !svc.account().is_logged_in() {
                continue;
            }
            // Imported tracks come from Spotify and YouTube Music only.
            if svc.catalogue_only() {
                continue;
            }
            let e = self.streaming.cold.enrich.entry(service).or_default();
            if e.busy || e.next_at.is_some_and(|t| Instant::now() < t) {
                continue;
            }
            let batch = match service {
                Service::Spotify => ENRICH_BATCH_SPOTIFY,
                Service::Youtube | Service::Deezer => ENRICH_BATCH_YOUTUBE,
                // `/tracks?ids=`: 50 a request.
                Service::Soundcloud => ENRICH_BATCH_SPOTIFY,
            };
            // Not what was tried this run or could not be completed lately;
            // past those, further down the list (they never hold it up).
            let now = nikgob_library::now_ms();
            let lib = &self.lib;
            let missed = |id: &str| {
                lib.cache_get(&enrich_miss_key(service, id))
                    .ok()
                    .flatten()
                    .is_some_and(|(at, _)| now - at < ENRICH_MISS_MS)
            };
            let mut window = batch * 3;
            let todo: Vec<(TrackId, String)> = loop {
                let rows = lib.stream_tracks_to_enrich(service, window).unwrap_or_default();
                let more = rows.len() == window as usize && window < ENRICH_WINDOW_MAX;
                let todo: Vec<(TrackId, String)> = rows
                    .into_iter()
                    .filter(|(t, id)| !e.tried.contains(t) && !missed(id.as_str()))
                    .take(batch as usize)
                    .collect();
                if todo.len() == batch as usize || !more {
                    break todo;
                }
                window = (window * 4).min(ENRICH_WINDOW_MAX);
            };
            if todo.is_empty() {
                e.next_at = Some(Instant::now() + ENRICH_IDLE);
                continue;
            }
            e.busy = true;
            e.tried.extend(todo.iter().map(|(t, _)| *t));
            self.streaming.spawn(async move {
                let ids: Vec<String> = todo.iter().map(|(_, id)| id.clone()).collect();
                let results = match svc.tracks(&ids).await {
                    Ok(found) => todo
                        .into_iter()
                        .zip(found)
                        .map(|((track, id), t)| (track, id, t.ok_or(StreamError::Unavailable)))
                        .collect(),
                    // The whole batch failed (rate limited): tried again later.
                    Err(e) => todo.into_iter().map(|(track, id)| (track, id, Err(e.clone()))).collect(),
                };
                Msg::Cold(ColdMsg::Enriched { service, results })
            });
        }
    }

    fn enriched(&mut self, service: Service, results: Vec<(TrackId, String, Result<StreamTrack, StreamError>)>) {
        let pause = match service {
            Service::Spotify => self.streaming.schedule.enrich_pause.0,
            Service::Youtube | Service::Deezer | Service::Soundcloud => self.streaming.schedule.enrich_pause.1,
        };
        let mut next = Instant::now() + pause;
        let mut done = 0;
        let now = nikgob_library::now_ms();
        for (track, id, r) in results {
            match r {
                Ok(t) => {
                    self.streaming.learn(std::slice::from_ref(&t));
                    // A video's own page has no length: not asked again soon.
                    if t.duration_ms.is_none() {
                        let _ = self.lib.cache_put(&enrich_miss_key(service, &id), now, "-");
                    }
                    if self.lib.upsert_stream_track(&t).is_ok() {
                        done += 1;
                    }
                }
                // YouTube Music has no song details for many videos that
                // play (an upload of a soundtrack, a cover), and a video's
                // page may be gone: the video is set aside only when it
                // fails to play, and not asked again soon.
                // SoundCloud's batch answer leaves out tracks this client may
                // not see that still play from their own listing: no proof
                // either.
                Err(StreamError::Unavailable) if matches!(service, Service::Youtube | Service::Soundcloud) => {
                    log::debug!("{service}: no details of {id}; it stays playable");
                    let _ = self.lib.cache_put(&enrich_miss_key(service, &id), now, "-");
                }
                Err(StreamError::Unavailable) => {
                    let kind = service.source_kind();
                    for s in self.lib.sources_of_track(track).unwrap_or_default() {
                        if s.kind == kind && s.locator == id {
                            log::info!("{track}: {service} no longer has {id}");
                            if let Err(e) = self.lib.set_source_aside(s.id) {
                                log::warn!("{track}: setting aside {id}: {e}");
                            }
                        }
                    }
                }
                Err(StreamError::RateLimited { retry_after }) => {
                    next = Instant::now() + retry_after.unwrap_or(Duration::from_secs(15 * 60));
                    if let Some(e) = self.streaming.cold.enrich.get_mut(&service) {
                        e.tried.remove(&track);
                    }
                }
                Err(e) => log::debug!("{service}: completing {id}: {e}"),
            }
        }
        log::debug!("{service}: completed {done} imported tracks");
        let e = self.streaming.cold.enrich.entry(service).or_default();
        e.busy = false;
        e.next_at = Some(next);
    }
}

#[cfg(test)]
#[path = "cold_tests.rs"]
mod tests;
