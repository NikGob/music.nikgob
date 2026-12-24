//! The radio queue: «Радио по треку», an artist's
//! radio and the endless mixes (moods, style mixes, «Новое для тебя», the
//! daylist) play as a queue that extends itself. The daylist starts with
//! the picks the home shows ([`Worker::start_radio_picked`]).
//!
//! * The queue holds the engine's [`Engine`] state and a short live buffer:
//!   when [`EXTEND_AT`] tracks or fewer are left, it is
//!   filled up to [`EXTEND_BY`] ahead, picked on the picks' thread from
//!   the current [`super::Snapshot`] (playback goes on meanwhile; two or
//!   three ahead are enough for the preload and a gapless step); what
//!   ended while they were picked is learnt after.
//! * How each track ended teaches the session: an approval (to the end or
//!   its outro, a like) pulls the next picks towards its sound, a rejection
//!   (a skip in its first half, a scrub-skip) pushes them away
//!   ([`Engine::judged`]: the session's verdict, «not now» and «did not
//!   land» told apart). The radio's tail follows at once: one rejection
//!   keeps the next track (it is preloaded) and picks the rest again with
//!   its push; two running (a wave's: of its cluster, «not now» in a
//!   settled vibe not counted, [`nikgob_recs::wave::Bandit::skips_running`]),
//!   «Не нравится» or a pick taken out of the queue by hand replace the
//!   radio's whole tail (playback waits for the new picks); a
//!   like of an unfamiliar track keeps the next and makes the best of its
//!   neighbours the one after, and asks the services around it. Only the
//!   radio's own entries ever go: what the user queued stays where it is.
//!   A replacement asked while picks are on their way waits for them, and
//!   they are forgotten unplayed ([`Engine::forget`]).
//! * New music by «Новое в радио» ([`v::Prefs::radio_new_share`]): for a
//!   track, YouTube Music's radio of it and Deezer's radio of its artist;
//!   for an artist, Deezer's radio of the artist (YouTube Music's without
//!   Deezer); for a service's track, its own service's radio or related
//!   list; the mixes take the discoveries. Background calls, each answer
//!   kept a day in the library's cache, nothing asked of a service that is
//!   paused by a rate limit. New music that comes after the queue was
//!   picked joins the queued tracks at once, its share of them evenly
//!   between ([`RadioState::take_new`](nikgob_recs::RadioState::take_new));
//!   with fewer than [`REFILL_AT`] candidates left, more is asked around
//!   the last tracks the radio played to the end. Each extension logs the
//!   share of new music queued so far. A new pick plays from the stream
//!   like any search result.
//! * «Подмешивать случайное» and «Преимущественно новые песни»
//!   ([`v::Prefs::radio_explore`], [`v::Prefs::radio_unheard`]) go to the
//!   engine before each extension and each splice of new music
//!   ([`Engine::set_explore`], [`Engine::set_unheard`]); a change holds from
//!   the next ones, what is queued stays.

//! * The radio is saved in `session.json` with the queue, so it goes on
//!   after a restart. Playing anything else (any command that replaces the
//!   queue) ends it; adding to the queue does not.
//! * «Автовоспроизведение» ([`v::Prefs::autoplay`]): when the last track of
//!   any other queue plays, a radio of that track takes the queue over and
//!   appends to it, never picking what the queue already had. After an
//!   album the album's world goes on first ([`v::Prefs::autoplay_continue_world`],
//!   [`crate::home_v2::world_next`]): its next album's tracks join the
//!   queue, album by album, and the radio comes past the world's end: a
//!   radio of the taste profile the session was pure in (any profile after
//!   a mixed one, [`Engine::continuing`]).
//! * «Моя волна» ([`RadioSeed::Wave`], [`super::wave`]) is a radio too:
//!   its picks come from the wave's bandit over the open pool, its novelty
//!   is its own (no splice of new music, no services asked around it), and
//!   a chip of its header or «↻ Другой вайб» replaces its whole tail at
//!   once while the track playing goes on, counted as no skip.
//! * Where its tracks come from is a hard rule: under «Миксы только из
//!   скачанного» nothing without a file is queued, without new music no
//!   stream pick is; switching either drops the radio's upcoming tracks
//!   that no longer fit and picks again.

mod new_music;
mod autoplay;
mod feedback;
mod save;
mod slots;

#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use nikgob_core::model::{ArtistId, EventContext, EventOrigin, TrackId};
use nikgob_core::streaming::{EntityKind, RemoteId, Service, StreamTrack};
use nikgob_recs::{Familiarity, Item, NewTrack, Outcome, Pick, RadioParams, RadioSeed, RadioState as Engine, Session, TrackLookup, Verdict, artist_key};
use nikgob_view as v;

use super::Msg;
use crate::Worker;
use crate::queue::Entry;
use crate::import::Internal;
use slots::{entries_at, into_slots, list_seed, misfit_slot, places_of, queue_order, reanchor};

pub(crate) use save::RadioSave;
pub(super) use save::ActiveMixNaming;

use autoplay::SuspendedAutoplay;
/// The queue extends itself when this many tracks or fewer are left…
const EXTEND_AT: usize = 2;
/// …up to this many ahead (all of them for a radio's first picks).
const EXTEND_BY: usize = 3;
/// New-music answers of the services kept this long.
const NEW_TTL_MS: i64 = 24 * 3600 * 1000;
/// With fewer new candidates left than this the pool is refilled around
/// what the radio played to the end…
const REFILL_AT: usize = 6;
/// …from this many of its last tracks at a time.
const REFILL_FROM: usize = 2;
/// The radio's tracks heard out remembered (new music is asked around the
/// last few)…
const HEARD_KEEP: usize = 20;
/// …and the songs asked around already.
const ASKED_KEEP: usize = 200;

/// One radio playing.
pub(crate) struct RadioRun {
    id: u64,
    state: Engine,
    pub(crate) title: v::RadioTitle,
    ctx: EventContext,
    /// Seeds the engine's jitter.
    seed: u64,
    /// The queue it plays in; `None` while its first tracks are picked.
    queue_gen: Option<u64>,
    /// Stream picks by the track they play as.
    streams: HashMap<TrackId, RemoteId>,
    /// New-music candidates by id (they play from the stream).
    pool: HashMap<RemoteId, StreamTrack>,
    extending: bool,
    /// An extension waits for the first snapshot.
    want: bool,
    /// Ends, likes and removals while an extension ran: applied to its
    /// result in the order they came.
    marks: Vec<Mark>,
    pending_new: Vec<NewTrack>,
    /// The queue ran out while an extension ran: play on when it comes.
    resume: bool,
    /// «↻ Другой вайб» pressed while this queue entry played: it moves on
    /// to the new vibe's first pick once the new tail is there.
    vibe_skip: Option<u64>,
    /// Started by «Автовоспроизведение» to continue another queue.
    autoplay: bool,
    /// The queue entries it added (a change of source drops the ones that
    /// no longer fit).
    added: HashSet<u64>,
    /// Queue entries already played/visited in this radio run (never removed
    /// by tail repicks so stepping back and forward preserves history).
    visited: HashSet<u64>,
    /// Its tracks heard out, the last last (new music is asked around
    /// them when the pool runs low).
    heard: Vec<TrackId>,
    /// The songs new music was asked around already.
    asked: HashSet<String>,
    /// Picks queued so far and how many of them new.
    queued: (usize, usize),
    /// Why each new candidate is offered: where it was found.
    via: HashMap<RemoteId, nikgob_core::i18n::PerLocale<String>>,
    /// The library's songs that found each new pick of a wave
    /// ([`SEEDS_KEEP`] picks at most): the log of new music learns how far
    /// their finds are to be trusted.
    seeds: HashMap<RemoteId, Vec<TrackId>>,
    /// Its upcoming entries past the first this many are to be picked
    /// again ([`Worker::radio_redo`])…
    redo: Option<usize>,
    /// …and the extension on its way was asked before that: its picks go
    /// unplayed…
    stale: bool,
    /// …and its state forgets what left the queue meanwhile.
    forgotten: Vec<Item>,
    /// New songs whose previews were heard while an extension ran: looked
    /// at again once it is applied ([`HEARD_LATER_MAX`] at most).
    heard_later: Vec<TrackId>,
    /// The places of the new songs taken out for their previews (the entry
    /// each stood after, else before; [`SLOTS_MAX`] at most): the next
    /// picks take them in the queue's order.
    slots: Vec<(u64, bool)>,
    /// A radio whose pool has nothing left (not even to play again) in this
    /// snapshot: it is not asked again until its source/filter or the
    /// snapshot changes (prevents 1 kHz spin loops on exhausted radios).
    wave_dry: Option<std::sync::Weak<super::Snapshot>>,
    /// A wave whose first picks found nothing waits for the top-ups of its
    /// filters instead of ending ([`Refill`]).
    refill: Option<Refill>,
    /// Locale-neutral naming inputs for active dynamic home-mix radios (`Daylist`, `Style`)
    /// so language switches and restarts relocalize titles without depending on Home slots.
    pub(super) mix_naming: Option<ActiveMixNaming>,
}

/// A wave waiting for the top-ups of its filters (each pick of a wave of
/// every scene asks for the cluster it is in).
#[derive(Debug, Default)]
struct Refill {
    /// A top-up ended with songs: the next empty picks end the wave.
    done: bool,
    /// The filters whose top-ups already ended for this startup wait: not
    /// asked again until playback starts or the filter changes.
    empty: Vec<String>,
}

/// What the user did to a track of the radio while an extension ran.
enum Mark {
    /// How it ended and what the session said of it.
    Ended(Item, Outcome, Verdict),
    /// Liked while it played (its raw sound, when analysed).
    Liked(Item, Option<nikgob_recs::Vector>),
    /// Taken out of the queue, or «Не нравится».
    Removed(Item),
    /// The wave's filter changed.
    Wave(nikgob_recs::wave::WaveSeed),
    /// «↻ Другой вайб» while the item played.
    Vibe(Option<Item>),
}

impl Mark {
    fn apply(self, state: &mut Engine) {
        match self {
            Self::Ended(item, outcome, verdict) => state.judged(item, outcome, verdict),
            Self::Liked(item, vector) => state.liked(item, vector),
            Self::Removed(item) => state.removed(item),
            Self::Wave(seed) => state.set_wave(seed),
            Self::Vibe(playing) => {
                state.other_vibe(playing.as_ref());
            }
        }
    }
}

/// What an end tells the radio: complete, or where it was skipped; a play
/// the bar was dragged into that reached its end (a «Дальше» at 90 % or
/// later, or run out) is told as a skip there, so what was heard says
/// ([`nikgob_recs::session::judge`]), not reaching the end.
fn outcome_of(complete: bool, position_ms: u32, duration_ms: Option<u32>, scrub: Option<nikgob_recs::session::Scrub>) -> Outcome {
    if complete && scrub.is_none_or(|s| s.blind) { Outcome::Complete } else { Outcome::Skip { position_ms, duration_ms, scrub } }
}

#[derive(Default)]
pub(crate) struct RadioState {
    run: Option<RadioRun>,
    /// Autoplay parked while repeat is active for the same queue generation.
    suspended_autoplay: Option<SuspendedAutoplay>,
    seq: u64,
    /// The queue generation autoplay found nothing for: not tried again
    /// until the queue is replaced.
    autoplay_dry: Option<u64>,
    /// The card «Моя волна» was started from, by the run it started.
    pub(crate) wave_preset: Option<(u64, Option<v::MixKey>)>,
    /// The user's scenes for the wave's header, of a snapshot and locale.
    pub(crate) scenes: Option<(std::sync::Weak<super::Snapshot>, v::Locale, Vec<v::WaveSceneCard>)>,
    /// The wave's open pool, of a snapshot.
    pub(crate) wave_pool: Option<super::wave::WavePool>,
    /// The run whose extension on its way keeps to what plays while
    /// YouTube Music asks to wait.
    paused_pick: Option<u64>,
    /// Such an extension of this run found nothing: no top-up before
    /// this; a wake picks again then ([`RadioMsg::PauseOver`]).
    paused_dry: Option<(u64, std::time::Instant)>,
    /// YouTube Music calls for new music held back while the listener
    /// plays it, by run, asked again when its turn comes (bounded by
    /// [`DEFERRED_MAX`]).
    deferred: Vec<(u64, Call, String)>,
    /// A wake for them is on its way.
    deferred_wake: bool,
}

/// New-music calls held back for the listener, at most.
const DEFERRED_MAX: usize = 16;
/// Previews heard during an extension kept to be looked at after it.
const HEARD_LATER_MAX: usize = 16;
/// The songs of the session looked at for the works of its streams.
const STREAM_WORKS_LOOK: usize = 20;
/// Places of misfits waiting for their replacements, at most.
const SLOTS_MAX: usize = 8;
/// The new picks whose seeds a wave keeps at most.
const SEEDS_KEEP: usize = 128;
/// Library cache key of what the waves learnt of their clusters
/// ([`nikgob_recs::wave::BanditMemory`]).
const WAVE_MEMORY_KEY: &str = "recs.wave_memory";


impl RadioState {
    /// The number of the radio playing.
    pub(crate) fn run_id(&self) -> Option<u64> {
        self.run.as_ref().map(|r| r.id)
    }

    /// The engine of the radio playing.
    pub(crate) fn engine(&self) -> Option<&Engine> {
        self.run.as_ref().map(|r| &r.state)
    }
}

pub(crate) enum RadioMsg {
    Extended {
        id: u64,
        state: Box<Engine>,
        picks: Vec<Pick>,
        /// A wave's open pool, built or kept for its snapshot.
        wave_pool: Option<super::wave::WavePool>,
        /// The user's scenes for the wave's header, found for a snapshot
        /// and locale on the way.
        scenes: Option<(std::sync::Weak<super::Snapshot>, v::Locale, Vec<v::WaveSceneCard>)>,
        /// What a wave's picks asked, ready for the worker.
        wave_asked: Option<super::wave::WaveAsked>,
    },
    /// YouTube Music's pause that left radio `id` with nothing to pick is
    /// over.
    PauseOver(u64),
    /// The new song `track` radio `id` queued was heard by its preview and
    /// still fits what the radio plays, or not.
    Heard { id: u64, track: TrackId, fits: bool },
    /// The new-music calls held back for the listener may go.
    AskDeferred,
    NewFound {
        id: u64,
        tracks: Vec<StreamTrack>,
        /// YouTube Music calls not sent: the listener's YouTube Music began
        /// meanwhile; they are asked again later.
        held: Vec<(Call, String)>,
        /// Artists matched in a service on the way.
        artists: Vec<(ArtistId, RemoteId)>,
        /// Answers to keep: cache key and tracks.
        answers: Vec<(String, Vec<StreamTrack>)>,
        /// Where each was found ([`nikgob_recs::explain::new_found`]).
        via: Vec<(RemoteId, nikgob_core::i18n::PerLocale<String>)>,
    },
}

/// One new-music call for a radio.
pub(crate) enum Call {
    /// YouTube Music's radio of a song.
    Radio(String),
    /// A service's related list of a track (Deezer: the radio of its artist).
    Related(Service, String),
    /// A service's radio of an artist; without its id there, looked up by
    /// name first.
    ArtistRadio {
        service: Service,
        artist: ArtistId,
        id: Option<String>,
        name: String,
    },
}

/// Whether a radio pick may be queued under `prefs`: nothing without a
/// file under «Миксы только из скачанного», and no stream pick without new
/// music, unless the radio is about new music itself (`new_seed`: «Новое
/// для тебя», a service's song). (The engine already picks so; this holds
/// while the snapshot it picked from is older than the prefs.)
pub(super) fn radio_allows(track: TrackId, stream: bool, new_seed: bool, prefs: &v::Prefs, snap: Option<&super::Snapshot>, kind: v::RadioKind) -> bool {
    if stream && !streams_allowed(new_seed, prefs, kind) {
        return false;
    }
    !prefs.mixes_downloaded_only || snap.and_then(|s| s.catalog.get(track)).is_some_and(|t| t.local)
}

/// New music from the services may be queued.
fn streams_allowed(new_seed: bool, prefs: &v::Prefs, kind: v::RadioKind) -> bool {
    !prefs.mixes_downloaded_only && (new_seed || super::new_share(prefs, kind) > 0.0)
}

/// The kind of a radio of `seed` (the share of new music it remembers).
pub(super) fn kind_of(seed: &RadioSeed, autoplay: bool) -> v::RadioKind {
    match seed {
        _ if autoplay => v::RadioKind::Autoplay,
        RadioSeed::Track(_) | RadioSeed::Stream { .. } | RadioSeed::Tracks(_) => v::RadioKind::Track,
        RadioSeed::Artist(_) => v::RadioKind::Artist,
        _ => v::RadioKind::Mix,
    }
}

impl RadioRun {
    fn kind(&self) -> v::RadioKind {
        kind_of(&self.state.seed, self.autoplay)
    }
}

/// The radio is about new music whatever «Новое в радио» says.
fn new_seed(seed: &RadioSeed) -> bool {
    matches!(seed, RadioSeed::Discover | RadioSeed::Stream { .. } | RadioSeed::Wave(_))
}

/// A wave: its new music is its own.
fn is_wave(seed: &RadioSeed) -> bool {
    matches!(seed, RadioSeed::Wave(_))
}

/// What a radio of `seed` plays, as the history's `context_id`.
fn seed_context_id(seed: &RadioSeed, autoplay: bool) -> String {
    let what = match seed {
        RadioSeed::Track(t) => format!("track:{t}"),
        RadioSeed::Stream { id, .. } => format!("stream:{id}"),
        RadioSeed::Artist(a) => format!("artist:{a}"),
        RadioSeed::Tracks(tracks) => format!("list:{}", tracks.first().map(ToString::to_string).unwrap_or_default()),
        RadioSeed::Mood(m) => format!("mood:{m:?}"),
        RadioSeed::Style { index, .. } => format!("style:{index}"),
        RadioSeed::Discover => "discover".to_owned(),
        RadioSeed::Daylist { part, .. } => format!("daylist:{part:?}"),
        RadioSeed::Wave(_) => "wave".to_owned(),
    };
    format!("{}:{what}", if autoplay { "autoplay" } else { "radio" })
}

/// Who chose what a radio of `seed` adds: autoplay, a mix or a radio.
fn origin_of(state: &Engine, autoplay: bool) -> EventOrigin {
    if autoplay {
        EventOrigin::Autoplay
    } else if state.is_mix() {
        EventOrigin::Mix
    } else {
        EventOrigin::Radio
    }
}

impl Worker {
    /// Radio and wave must stay strictly on local files when offline or when
    /// «Миксы только из скачанного» is on. The library page's
    /// `library_only_downloaded` switch filters library lists only.
    pub(super) fn radio_local_only(&self) -> bool {
        self.effective_offline() || self.state.read().prefs.mixes_downloaded_only
    }

    /// Prefs snapshot for radio filtering with `mixes_downloaded_only` forced
    /// whenever offline or downloaded-only is active.
    fn radio_prefs(&self) -> v::Prefs {
        let local_only = self.radio_local_only();
        let mut prefs = self.state.read().prefs.clone();
        if local_only {
            prefs.mixes_downloaded_only = true;
        }
        prefs
    }

    /// The library's songs that found the new song `track` a wave plays.
    pub(crate) fn radio_seeds_of(&self, track: TrackId) -> Vec<TrackId> {
        let Some(run) = self.recs.radio.run.as_ref() else { return Vec::new() };
        run.streams.get(&track).and_then(|r| run.seeds.get(r)).cloned().unwrap_or_default()
    }


    /// Who chose the queue entry `entry`, when the playing radio added it.
    pub(crate) fn radio_origin(&mut self, entry: u64) -> Option<EventOrigin> {
        if !self.radio_alive() {
            return None;
        }
        let run = self.recs.radio.run.as_ref()?;
        run.added.contains(&entry).then(|| origin_of(&run.state, run.autoplay))
    }

    /// «Автовоспроизведение» added the queue entry `entry` to the queue
    /// delete it when the user steps back and forward through history.
    pub(crate) fn radio_mark_visited(&mut self, entry: u64) {
        if self.radio_alive()
            && let Some(run) = self.recs.radio.run.as_mut()
        {
            run.visited.insert(entry);
        }
    }

    /// The radio of the queue playing is picking (or about to pick) more.
    pub(crate) fn radio_picking(&self) -> bool {
        let generation = self.queue.generation();
        self.recs
            .radio
            .run
            .as_ref()
            .is_some_and(|r| r.queue_gen.is_none_or(|g| g == generation) && (r.extending || r.want || r.redo.is_some()))
    }
    /// playing radio (or autoplay) added it.
    pub(crate) fn radio_context(&mut self, entry: u64) -> Option<(EventContext, String)> {
        if !self.radio_alive() {
            return None;
        }
        let run = self.recs.radio.run.as_ref()?;
        run.added.contains(&entry).then(|| (run.ctx, seed_context_id(&run.state.seed, run.autoplay)))
    }

    /// `Command::StartRadio`.
    pub(crate) fn start_radio_cmd(&mut self, seed: v::RadioSeed) {
        match seed {
            v::RadioSeed::Track(t) => {
                let title = self.lib.get_track(t).ok().flatten().map_or_else(String::new, |t| t.title);
                self.start_radio(RadioSeed::Track(t), v::RadioTitle::Seed(title), EventContext::Radio, Some(t));
            }
            v::RadioSeed::Artist(a) => {
                let name = self.lib.get_artist(a).ok().flatten().map_or_else(String::new, |a| a.name);
                self.start_radio(RadioSeed::Artist(a), v::RadioTitle::Seed(name), EventContext::Radio, None);
            }
            v::RadioSeed::Stream(r) => {
                let Some(t) = self.stream_track(&r) else {
                    log::warn!("radio of an unknown stream track {r}");
                    self.toast_nothing_to_play();
                    return;
                };
                let Some(id) = self.upsert_streams(std::slice::from_ref(&t)).first().copied() else { return };
                let title = v::RadioTitle::Seed(t.title.clone());
                // A track of the library (liked, in a playlist) is its own seed.
                let in_catalog = self.snapshot().is_some_and(|s| s.catalog.get(id).is_some());
                let seed = if in_catalog { RadioSeed::Track(id) } else { self.stream_seed(id, &t) };
                self.start_radio(seed, title, EventContext::Radio, Some(id));
            }
            v::RadioSeed::Album(r) => {
                let title = self.lib.get_release(r).ok().flatten().map_or_else(String::new, |r| r.title);
                let (ids, _) = self.release_tracks_for(r, None, None);
                self.start_list_radio_titled(&ids, &[], v::RadioTitle::Album(title));
            }
            v::RadioSeed::Playlist(p) => {
                let (ids, name) = self.playlist_tracks(p, None);
                let title = if p == v::LIKED_PLAYLIST {
                    v::RadioTitle::Playlist {
                        name: nikgob_core::i18n::nav_in(v::Locale::Ru).liked.to_owned(),
                        liked: true,
                    }
                } else {
                    v::RadioTitle::Playlist { name, liked: false }
                };
                self.start_list_radio_titled(&ids, &[], title);
            }
            v::RadioSeed::StreamAlbum(r) => self.stream_list_radio(r, true),
            v::RadioSeed::StreamPlaylist(r) => self.stream_list_radio(r, false),
        }
    }

    /// «Радио по альбому», «Радио по плейлисту»: a radio grown from the
    /// list `ids` ([`list_seed`]; `streams` are a service list's songs).
    /// The list is only the seed: the radio's picks, filtered as any
    /// radio's, play first.
    pub(crate) fn start_list_radio(&mut self, ids: &[TrackId], streams: &[StreamTrack], album: bool, name: &str) {
        let title = if album {
            v::RadioTitle::Album(name.to_owned())
        } else {
            v::RadioTitle::Playlist { name: name.to_owned(), liked: false }
        };
        self.start_list_radio_titled(ids, streams, title);
    }

    fn start_list_radio_titled(&mut self, ids: &[TrackId], streams: &[StreamTrack], title: v::RadioTitle) {
        let snap = self.snapshot();
        let seed = {
            let index = self.analysis.index().read();
            list_seed(
                ids,
                streams,
                |t| snap.as_ref().is_none_or(|s| s.catalog.get(t).is_some()),
                |t| index.get(t).copied(),
                |name| snap.as_ref()?.artist_keys.get(&artist_key(name)).copied(),
            )
        };
        let Some(seed) = seed else {
            self.toast_nothing_to_play();
            return;
        };
        self.start_radio(seed, title, EventContext::Radio, None);
    }

    /// The seed of a service's song `t` (the library's `id`) the catalog
    /// lacks: its sound when analysed, and the library artists it matches.
    fn stream_seed(&self, id: TrackId, t: &StreamTrack) -> RadioSeed {
        let snap = self.snapshot();
        let artists = t.artists.iter().filter_map(|a| snap.as_ref()?.artist_keys.get(&artist_key(&a.name)).copied()).collect();
        let vector = self.analysis.index().read().get(id).copied();
        RadioSeed::Stream { id: t.id.clone(), vector, artists }
    }

    /// Starts a radio: `first` plays at once (a track's radio), the rest
    /// comes as it is picked. When `first` is already the current playing or
    /// paused track, it keeps playing from its current position instead of
    /// restarting from 0:00 while the queue around it becomes the new radio.
    pub(crate) fn start_radio(&mut self, seed: RadioSeed, title: v::RadioTitle, ctx: EventContext, first: Option<TrackId>) {
        // The seed track is the user's choice; the rest the radio's.
        let mut state = Engine::new(seed);
        // A wave starts from what waves learnt before.
        if is_wave(&state.seed) {
            state.set_wave_memory(super::cache_read(&self.lib, WAVE_MEMORY_KEY).unwrap_or_default());
        }
        let seamless_active = first.is_some_and(|t| {
            self.playing.is_some_and(|p| p.track == t)
                && self.queue.current().is_some_and(|c| Some(c.id) == self.playing.map(|p| p.id))
                && matches!(self.status, v::Status::Playing | v::Status::Buffering | v::Status::Paused)
        });
        let seamless_restored = !seamless_active
            && first.is_some_and(|t| {
                self.playing.is_none()
                    && self.resume_at.is_some()
                    && self.status == v::Status::Paused
                    && self.queue.current().is_some_and(|c| c.track == t)
            });
        let seamless = seamless_active || seamless_restored;
        if seamless {
            self.bump_play_intent();
            self.queue_actor = self.api_actor();
        } else {
            self.user_switch(if first.is_some() { EventOrigin::Manual } else { origin_of(&state, false) });
        }
        let r = &mut self.recs.radio;
        r.seq += 1;
        let run = RadioRun {
            id: r.seq,
            state,
            title,
            ctx,
            seed: fastrand::u64(..),
            queue_gen: None,
            streams: HashMap::new(),
            pool: HashMap::new(),
            extending: false,
            want: false,
            marks: Vec::new(),
            pending_new: Vec::new(),
            resume: false,
            vibe_skip: None,
            autoplay: false,
            added: HashSet::new(),
            visited: HashSet::new(),
            heard: Vec::new(),
            asked: HashSet::new(),
            queued: (0, 0),
            via: HashMap::new(),
            seeds: HashMap::new(),
            redo: None,
            stale: false,
            forgotten: Vec::new(),
            heard_later: Vec::new(),
            slots: Vec::new(),
            wave_dry: None,
            refill: None,
            mix_naming: None,
        };
        log::info!("radio «{}» starts ({:?})", run.title.title_in(v::Locale::Ru), run.state.seed);
        let origin = run.title.to_queue_origin();
        r.suspended_autoplay = None;
        r.run = Some(run);
        if !self.radio_local_only() {
            self.radio_add_discoveries();
            self.radio_fetch_new();
        }
        match first {
            Some(_) if seamless => {
                // Keep the already-playing (or paused) seed entry intact so
                // playback never jumps back to 0:00; replace the rest of the
                // queue with the new radio and let `publish_player -> radio_top_up`
                // pick what comes next.
                self.new_list(None);
                self.queue.replace_keeping_current(origin);
                self.cleared_queue = None;
                self.recs.why.clear();
                self.autoplay_entries.clear();
                self.play_context = ctx;
                self.play_context_id = self.recs.radio.run.as_ref().map(|r| seed_context_id(&r.state.seed, false));
                let generation = self.queue.generation();
                self.origin_gen = Some(generation);
                if let Some(run) = self.recs.radio.run.as_mut() {
                    run.queue_gen = Some(generation);
                }
                self.session_saved.mark_dirty();
                if seamless_restored {
                    self.resume();
                } else {
                    if self.desired_paused() {
                        self.resume();
                    }
                    self.preload_next();
                }
                self.publish_player();
            }
            Some(t) => {
                // A radio keeps the shuffle button as it is.
                self.new_list(None);
                self.queue.set_ordered(&[t], 0, origin);
                self.play_context = ctx;
                self.play_context_id = self.recs.radio.run.as_ref().map(|r| seed_context_id(&r.state.seed, false));
                let generation = self.queue.generation();
                if let Some(run) = self.recs.radio.run.as_mut() {
                    run.queue_gen = Some(generation);
                }
                if let Some(e) = self.queue.current() {
                    self.start(e);
                }
            }
            None => {
                self.radio_extend();
                self.publish_player();
            }
        }
    }

    /// Plays a radio picked already (the home's daylist): `picks` first,
    /// then on from `state`, which served them; `streams` are the stream
    /// picks' tracks.
    pub(crate) fn start_radio_picked(
        &mut self,
        state: Engine,
        picks: Vec<Pick>,
        streams: Vec<StreamTrack>,
        title: v::RadioTitle,
        ctx: EventContext,
    ) {
        self.user_switch(origin_of(&state, false));
        let r = &mut self.recs.radio;
        r.seq += 1;
        let id = r.seq;
        self.streaming.learn(&streams);
        r.suspended_autoplay = None;
        r.run = Some(RadioRun {
            id,
            state: state.clone(),
            title,
            ctx,
            seed: fastrand::u64(..),
            queue_gen: None,
            streams: HashMap::new(),
            pool: streams.into_iter().map(|t| (t.id.clone(), t)).collect(),
            // As if its first picks were on their way: new music found
            // meanwhile joins the state they come with.
            extending: true,
            want: false,
            marks: Vec::new(),
            pending_new: Vec::new(),
            resume: false,
            vibe_skip: None,
            autoplay: false,
            added: HashSet::new(),
            visited: HashSet::new(),
            heard: Vec::new(),
            asked: HashSet::new(),
            queued: (0, 0),
            via: HashMap::new(),
            seeds: HashMap::new(),
            redo: None,
            stale: false,
            forgotten: Vec::new(),
            heard_later: Vec::new(),
            slots: Vec::new(),
            wave_dry: None,
            refill: None,
            mix_naming: None,
        });
        log::info!(
            "radio «{}» starts from its picks ({:?})",
            self.recs.radio.run.as_ref().map_or(std::borrow::Cow::Borrowed(""), |r| r.title.title_in(v::Locale::Ru)),
            state.seed
        );
        if !self.radio_local_only() {
            self.radio_add_discoveries();
            self.radio_fetch_new();
        }
        self.radio_extended(id, state, picks, None);
    }

    /// The radio still plays its queue (any other playback ended it).
    pub(super) fn radio_alive(&mut self) -> bool {
        let generation = self.queue.generation();
        let r = &mut self.recs.radio;
        if r.suspended_autoplay.as_ref().is_some_and(|s| s.queue_gen != generation) {
            r.suspended_autoplay = None;
        }
        match &r.run {
            Some(run) if run.queue_gen.is_none_or(|g| g == generation) => true,
            Some(run) => {
                log::info!("radio «{}» ends: the queue was replaced", run.title.title_in(v::Locale::Ru));
                r.run = None;
                // A wave's pool goes with it.
                r.wave_pool = None;
                false
            }
            None => false,
        }
    }

    /// What the queue view says about the radio.
    pub(crate) fn radio_view(&mut self) -> Option<v::RadioView> {
        if !self.radio_alive() {
            return None;
        }
        // The short buffer is topped up after every track: only picks the
        // queue waits for (nothing ahead) show.
        let nothing_ahead = self.queue.upcoming().is_empty();
        let wave = self.wave_view();
        let loc = self.state.read().prefs.resolved_locale();
        self.recs.radio.run.as_ref().map(|r| {
            v::RadioView {
                title: r.title.clone(),
                extending: (r.extending || r.want) && nothing_ahead,
                autoplay: r.autoplay,
                kind: r.kind(),
                wave,
                ..Default::default()
            }
            .with_locale(loc)
        })
    }

    /// Three tracks or fewer left: the next ones are picked.
    pub(crate) fn radio_top_up(&mut self) {
        if !self.radio_alive() {
            self.autoplay_start();
            return;
        }
        let left = self.queue.upcoming().len();
        let snap = self.snapshot();
        let Some(run) = &self.recs.radio.run else { return };
        if run.autoplay && self.queue.repeat != v::Repeat::Off {
            return;
        }
        if run.extending || run.refill.as_ref().is_some_and(|r| !r.done) || (run.queue_gen.is_some() && left > EXTEND_AT) {
            return;
        }
        if self.recs.radio.paused_dry.is_some_and(|(id, t)| id == run.id && std::time::Instant::now() < t) {
            return;
        }
        if let (Some(dry), Some(snap)) = (&run.wave_dry, &snap)
            && std::sync::Weak::ptr_eq(dry, &Arc::downgrade(snap))
        {
            return;
        }
        self.radio_extend();
    }

    /// Stops any active radio or wave without interrupting the current track.
    pub(super) fn stop_radio(&mut self) {
        self.recs.radio.suspended_autoplay = None;
        if self.recs.radio.run.take().is_some() {
            self.session_saved.mark_dirty();
            self.publish_player();
        }
    }

    /// «Новое в радио» or «Миксы только из скачанного» changed: the radio's
    /// upcoming tracks that no longer fit go, and it picks again.
    pub(crate) fn radio_source_changed(&mut self) {
        if !self.radio_alive() {
            return;
        }
        let prefs = self.radio_prefs();
        let snap = self.snapshot();
        let Some(run) = self.recs.radio.run.as_ref() else { return };
        let drop: Vec<u64> = self
            .queue
            .upcoming()
            .iter()
            .filter(|e| run.added.contains(&e.id))
            .filter(|e| {
                !radio_allows(e.track, run.streams.contains_key(&e.track), new_seed(&run.state.seed), &prefs, snap.as_deref(), run.kind())
            })
            .map(|e| e.id)
            .collect();
        log::info!("radio «{}»: the source changed, {} upcoming go", run.title.title_in(v::Locale::Ru), drop.len());
        if let Some(run) = self.recs.radio.run.as_mut() {
            run.wave_dry = None;
        }
        self.sleep_replacing(&drop);
        for id in drop {
            self.queue.remove(id);
        }
        if !self.radio_local_only() {
            self.radio_fetch_new();
        }
        self.preload_next();
        self.publish_player();
    }

    /// Fills the queue up to [`EXTEND_BY`] ahead on the picks' thread
    /// ([`super::picker`]).
    fn radio_extend(&mut self) {
        let ahead = self.queue.upcoming().len();
        let prefs = self.radio_prefs();
        let Some(kind) = self.recs.radio.run.as_ref().map(RadioRun::kind) else { return };
        let new_share = super::new_share(&prefs, kind);
        // While YouTube Music asks to wait, a radio picks among what plays
        // now (its files; the picks are looked at again when they come);
        // after the pause it picks as before.
        let paused = !prefs.mixes_downloaded_only && self.pause_left(Service::Youtube).is_some();
        let local_only = prefs.mixes_downloaded_only || paused;
        let snap = self.snapshot();
        // What is known of a seed the catalog lacks, once there is a
        // snapshot to tell it by (autoplay may start before the first one).
        let facts = match (&snap, self.recs.radio.run.as_ref()) {
            (Some(s), Some(r)) if !r.state.has_seed_facts() => match r.state.seed {
                RadioSeed::Track(t) => self.seed_facts_in(s, t),
                _ => None,
            },
            _ => None,
        };
        let Some(run) = self.recs.radio.run.as_mut() else { return };
        if run.extending {
            return;
        }
        let Some(snap) = snap else {
            // The first build is on its way.
            run.want = true;
            self.recs_dirty(Duration::ZERO);
            return;
        };
        if let Some(f) = facts {
            log::info!("radio «{}»: its seed is beyond the catalog, by its {} artists", run.title.title_in(v::Locale::Ru), f.artists.len());
            run.state.set_seed_facts(f);
            self.session_saved.mark_dirty();
        }
        run.want = false;
        run.extending = true;
        let (id, mut state) = (run.id, run.state.clone());
        self.recs.radio.paused_pick = paused.then_some(id);
        state.attune(self.recs.session.clone(), self.recs.weights);
        state.set_no_repeat_ms(i64::from(prefs.radio_no_repeat_hours) * 3_600_000);
        state.set_explore(Some(prefs.radio_explore.fraction()));
        state.set_unheard(prefs.radio_unheard.fraction());
        let params = RadioParams { new_share, seed: run.seed };
        let n = if run.queue_gen.is_none() { EXTEND_BY } else { EXTEND_BY.saturating_sub(ahead).max(1) };
        let tx = self.recs.tx.clone();
        if is_wave(&state.seed) {
            // The queue as it is: what plays before the picks, in its order.
            let upcoming: Vec<Item> = self
                .queue
                .upcoming()
                .iter()
                .map(|e| self.recs.radio.run.as_ref().and_then(|r| r.streams.get(&e.track)).map_or(Item::Track(e.track), |r| Item::Stream(r.clone())))
                .collect();
            if self.recs.radio.run.as_ref().is_some_and(|r| r.queue_gen.is_some()) {
                state.set_upcoming(upcoming);
            }
            // The works of the streams queued or played lately that the
            // library's catalog lacks (the user's own, or the wave's from a
            // pool built since): no other version of them is picked.
            let lately: Vec<TrackId> = self.queue.upcoming().iter().map(|e| e.track).chain(self.recs.session.tracks().map(|p| p.track).collect::<Vec<_>>().into_iter().rev().take(STREAM_WORKS_LOOK)).collect();
            let works: Vec<String> = lately
                .into_iter()
                .filter(|t| snap.catalog.position(*t).is_none())
                .filter_map(|t| self.lib.stream_refs(t).ok()?.into_iter().next())
                .map(|r| nikgob_recs::discover::stream_work_key(&r))
                .collect();
            state.note_stream_works(works);
            self.wave_extend(id, state, snap, local_only, n, params.seed);

            return;
        }
        self.recs.radio.wave_pool = None;
        let spawned = self.recs.picker.send(super::picker::Lane::Radio, move || {
            // The prefs as they are now, even before the snapshot follows.
            let picks = state.extend(&snap.recs().local_only(local_only), n, &params);
            let msg = super::radio::RadioMsg::Extended {
                id,
                state: Box::new(state),
                picks,
                wave_pool: None,
                scenes: None,
                wave_asked: None,
            };
            let _ = tx.send(Internal::Recs(Msg::Radio(msg)));
        });
        if let Err(e) = spawned {
            log::warn!("radio: cannot pick: {e}");
            if let Some(run) = self.recs.radio.run.as_mut() {
                run.extending = false;
            }
        }
    }

    /// A wave's extension (see the module docs): its open pool kept for the
    /// snapshot, or the inputs to build it on the picks' thread.
    fn wave_extend(&mut self, id: u64, mut state: Engine, snap: Arc<super::Snapshot>, local_only: bool, n: usize, seed: u64) {
        let kept = self.discoveries_kept();
        self.new_log_load();
        let bans = self.recs.newlog.bans;
        // The previews the picks may ask for (none when they cannot run
        // today: no row is written for them).
        let room = if local_only { crate::streams::AskRoom::default() } else { self.ask_room() };
        let topped_gen = self.recs.niche.topped_gen;
        let pool = self.recs.radio.wave_pool.clone().filter(|p| p.holds(&snap, kept, bans, topped_gen));
        // What a new pool is built from (only when it is needed).
        let inputs = match (&pool, local_only) {
            (None, false) => {
                // The niches' top-ups are read from the cache on the picks'
                // thread: the home's niches and the wave's own filters.
                let niches: Vec<(v::MixKey, Vec<TrackId>)> = match self.recs.home.as_ref() {
                    Some(h) if !snap.local_only => h.lanes.iter().filter(|l| !l.niche.is_empty()).map(|l| (l.key, l.niche.clone())).collect(),
                    _ => Vec::new(),
                };
                let waves = if snap.local_only { Vec::new() } else { self.recs.niche.wave_kept.clone() };
                Some((self.discoveries_all(), self.discovery_sources(), niches, waves, self.recs.newlog.log.clone(), self.analysis.index().clone()))
            }
            _ => None,
        };
        let lib = self.lib.clone();
        let loc = self.state.read().prefs.resolved_locale();
        // The header's scenes, when this snapshot has none yet (they scan
        // the library: not on the worker).
        let has_scenes = self.recs.radio.scenes.as_ref().is_some_and(|(w, cached_loc, _)| {
            *cached_loc == loc && std::sync::Weak::ptr_eq(w, &Arc::downgrade(&snap))
        });
        let profiles = (!has_scenes).then(|| self.recs.home.as_ref().map(|h| h.blend_profiles_in(loc)).unwrap_or_default());
        let tx = self.recs.tx.clone();
        let spawned = self.recs.picker.send(super::picker::Lane::Radio, move || {
            let t0 = std::time::Instant::now();
            let pool = match (pool, inputs) {
                (Some(p), _) => Some(p),
                (None, Some((found, sources, niches, waves, log, index))) => {
                    let mut topped: Vec<super::niche::NicheFound> = niches.iter().filter_map(|(k, seeds)| super::niche::cached(&lib, *k, seeds)).collect();
                    topped.extend(super::niche::wave_topped(&lib, &waves));
                    let heard = |t: &StreamTrack| super::open::heard_in(&lib, &index, t);
                    let cands = super::open::open_pool(&snap, &found, &sources, &topped, &log, &heard);
                    Some(super::wave::WavePool::new(&snap, kept, bans, topped_gen, cands))
                }
                (None, None) => None,
            };
            let cands: &[nikgob_recs::open_world::OpenCandidate] = pool.as_ref().map_or(&[], |p| p.cands.as_slice());
            let picks = super::wave::extend(&mut state, &snap, cands, local_only, n, seed);
            log::info!(
                "wave: {} picked in {:.1} ms from a pool of {} (cluster {:?})",
                picks.len(),
                t0.elapsed().as_secs_f32() * 1e3,
                cands.len(),
                state.wave_bandit().and_then(|b| b.current_scene())
            );
            let scenes = profiles.map(|p| (Arc::downgrade(&snap), loc, super::wave::scenes(&snap, &p, loc)));
            // What the picks ask, its library work done here.
            let asks = state.take_wave_asks();
            let asked = (!local_only).then(|| super::wave::prepare_asks(&lib, cands, asks, room));
            let msg = RadioMsg::Extended { id, state: Box::new(state), picks, wave_pool: pool, scenes, wave_asked: asked };
            let _ = tx.send(Internal::Recs(Msg::Radio(msg)));
        });
        if let Err(e) = spawned {
            log::warn!("wave: cannot pick: {e}");
            if let Some(run) = self.recs.radio.run.as_mut() {
                run.extending = false;
            }
        }
    }

    /// The playing wave's filter is now `seed` (`None`: «↻ Другой вайб»,
    /// another cluster): its whole tail is picked again, the track playing
    /// goes on and counts as no skip.
    pub(crate) fn radio_wave_changed(&mut self, seed: Option<nikgob_recs::wave::WaveSeed>) {
        if !self.radio_alive() {
            return;
        }
        let playing = self.playing.map(|e| e.track);
        let Some(run) = self.recs.radio.run.as_mut() else { return };
        let Some(old) = run.state.wave_seed().cloned() else { return };
        // A chip after «↻ Другой вайб»: its tail joins as a chip's does.
        run.vibe_skip = None;
        // The song playing, as the radio served it: «Другой вайб» leaves
        // its cluster, not that of the picks ahead of it.
        let playing = playing.map(|t| run.streams.get(&t).map_or(Item::Track(t), |r| Item::Stream(r.clone())));
        run.wave_dry = None;
        run.refill = None;
        // Picks on their way for a queue not started yet: they are of
        // what the user just changed; the newer asks again.
        if run.extending && run.queue_gen.is_none() {
            run.stale = true;
        }
        let seed = match seed {
            Some(s) => Some(s),
            // One cluster only: «Другой вайб» leaves the scene chosen for
            // every scene (another cluster then), else it starts afresh.
            None if !run.state.other_vibe(playing.as_ref()) && old.filter.scene != nikgob_recs::open_world::Scene::All => {
                let mut s = old.clone();
                s.filter.scene = nikgob_recs::open_world::Scene::All;
                s.only.clear();
                Some(s)
            }
            None => {
                if run.extending {
                    run.marks.push(Mark::Vibe(playing));
                }
                None
            }
        };
        if let Some(s) = seed {
            run.state.set_wave(s.clone());
            if run.extending {
                run.marks.push(Mark::Wave(s));
            }
        }
        self.radio_repick(0);
        self.session_saved.mark_dirty();
    }

    /// «↻ Другой вайб» was pressed while `entry` played: it gives way to
    /// the new vibe's first pick when the new tail comes.
    pub(crate) fn radio_vibe_skip(&mut self, entry: Option<u64>) {
        if let Some(run) = self.recs.radio.run.as_mut() {
            run.vibe_skip = entry;
        }
    }

    /// The first snapshot is here: a radio waiting for it goes on.
    pub(crate) fn radio_snapshot_ready(&mut self) {
        if self.recs.radio.run.as_ref().is_some_and(|r| r.want) {
            if !self.radio_local_only() {
                self.radio_add_discoveries();
            }
            self.radio_extend();
        }
    }

    /// Drains any new-music service calls held back while buffering or while
    /// YouTube Music was playing.
    pub(crate) fn radio_ask_deferred(&mut self) {
        let held = std::mem::take(&mut self.recs.radio.deferred);
        if held.is_empty() || self.radio_local_only() {
            return;
        }
        let alive = self.radio_alive();
        let run = self.recs.radio.run_id();
        let mut by_run: Vec<(u64, Vec<(Call, String)>)> = Vec::new();
        for (id, call, seed) in held.into_iter().filter(|(id, ..)| alive && Some(*id) == run) {
            match by_run.iter_mut().find(|(r, _)| *r == id) {
                Some((_, v)) => v.push((call, seed)),
                None => by_run.push((id, vec![(call, seed)])),
            }
        }
        for (id, calls) in by_run {
            self.radio_ask(id, calls);
        }
    }

    pub(crate) fn radio_msg(&mut self, m: RadioMsg) {
        match m {
            RadioMsg::PauseOver(id) => self.radio_pause_over(id),
            RadioMsg::Heard { id, track, fits } => self.radio_heard(id, track, fits),
            RadioMsg::AskDeferred => {
                self.recs.radio.deferred_wake = false;
                self.radio_ask_deferred();
            }
            RadioMsg::Extended { id, state, picks, wave_pool, scenes, wave_asked } => {
                if scenes.is_some() {
                    self.recs.radio.scenes = scenes;
                }
                if let Some(pool) = wave_pool {
                    // The wave's new picks play from the pool's tracks.
                    let snap = pool.snapshot();
                    if let Some(run) = self.recs.radio.run.as_mut().filter(|r| r.id == id) {
                        for p in &picks {
                            if let Item::Stream(r) = &p.item
                                && let Some(c) = pool.cands.iter().find(|c| c.track.id == *r)
                            {
                                run.pool.insert(r.clone(), c.track.clone());
                                if let Some(s) = &snap {
                                    if run.seeds.len() >= SEEDS_KEEP {
                                        run.seeds.clear();
                                    }
                                    let seeds = c.near.iter().filter(|&&i| i < s.model.len()).take(nikgob_recs::novelty::SEEDS_KEPT).map(|&i| s.model.id(i)).collect();
                                    run.seeds.insert(r.clone(), seeds);
                                }
                            }
                        }
                    }
                    self.recs.radio.wave_pool = Some(pool);
                }
                let refill = wave_asked.and_then(|a| self.wave_asked(id, a));
                self.radio_extended(id, *state, picks, refill);
            }
            RadioMsg::NewFound {
                id,
                tracks,
                held,
                artists,
                answers,
                via,
            } => {
                if !held.is_empty() {
                    self.radio_defer(id, held);
                }
                let now = nikgob_library::now_ms();
                for (key, tracks) in answers {
                    if let Ok(json) = serde_json::to_string(&tracks) {
                        let _ = self.lib.cache_put(&key, now, &json);
                    }
                }
                for (artist, remote) in artists {
                    let _ = self.lib.set_external_id(EntityKind::Artist, &remote, *artist.as_uuid());
                }
                let local_only = self.radio_local_only();
                if let Some(run) = self.recs.radio.run.as_mut().filter(|r| r.id == id) {
                    run.via.extend(via);
                    if !local_only {
                        self.radio_add_new(tracks);
                        self.radio_splice_new();
                    }
                }
            }
        }
    }

    fn radio_extended(&mut self, id: u64, state: Engine, picks: Vec<Pick>, refill: Option<String>) {
        self.radio_extended_now(id, state, picks, refill);
        // The previews heard while it ran: their songs are looked at now.
        let later = self.recs.radio.run.as_mut().filter(|r| r.id == id && !r.extending).map(|r| std::mem::take(&mut r.heard_later)).unwrap_or_default();
        for track in later {
            self.radio_preview_heard(track);
        }
        // Places still waiting for a replacement: picked for now.
        if self.recs.radio.run.as_ref().is_some_and(|r| r.id == id && !r.extending && !r.slots.is_empty()) {
            self.radio_extend();
        }
    }

    fn radio_extended_now(&mut self, id: u64, mut state: Engine, picks: Vec<Pick>, refill: Option<String>) {
        let alive = self.radio_alive();
        let paused_pick = self.recs.radio.paused_pick.take_if(|r| *r == id).is_some();
        let Some(run) = self.recs.radio.run.as_mut().filter(|r| r.id == id) else { return };
        run.extending = false;
        for mark in run.marks.drain(..) {
            mark.apply(&mut state);
        }
        state.add_new(run.pending_new.drain(..));
        run.state = state;
        self.session_saved.mark_dirty();
        if !alive {
            return;
        }
        // Asked to pick again while these were picked: they go unplayed,
        // and the tail dropped meanwhile is forgotten by their state too.
        let forgotten = std::mem::take(&mut run.forgotten);
        run.state.forget(&forgotten);
        // (Before the queue started only a wave's change makes them stale:
        // the picks for it come instead.)
        if std::mem::take(&mut run.stale) {
            let items: Vec<Item> = picks.into_iter().map(|p| p.item).collect();
            run.state.forget(&items);
            self.radio_extend();
            self.radio_redo();
            self.publish_player();
            return;
        }
        // Stream picks play as "seen" tracks of their service.
        let prefs = self.radio_prefs();
        let snap = self.snapshot();
        let wants_new = self.recs.radio.run.as_ref().is_some_and(|r| new_seed(&r.state.seed));
        let kind = self.recs.radio.run.as_ref().map_or(v::RadioKind::Track, RadioRun::kind);
        // Only the first pick of a radio is explained (besides new music):
        // the first that is not its seed.
        let (first_batch, seed_track) = self.recs.radio.run.as_ref().map_or((false, None), |r| {
            (r.queued.0 == 0, if let RadioSeed::Track(t) = r.state.seed { Some(t) } else { None })
        });
        let mut explained = !first_batch;
        let lately = self.played_lately();
        let mut ids = Vec::with_capacity(picks.len());
        let mut whys: Vec<Option<nikgob_core::i18n::PerLocale<String>>> = Vec::with_capacity(picks.len());
        // The pick each queued id is of: a pick not queued is forgotten by
        // the radio (its state took it as served).
        let mut items: Vec<Item> = Vec::with_capacity(picks.len());
        for p in &picks {
            match &p.item {
                Item::Track(t) => {
                    if radio_allows(*t, false, wants_new, &prefs, snap.as_deref(), kind) {
                        let why = if explained || Some(*t) == seed_track {
                            None
                        } else {
                            explained = true;
                            let before = ids.last().copied().or(seed_track);
                            let lib = &self.lib;
                            let title = |t: TrackId| lib.get_track(t).ok().flatten().map(|t| t.title);
                            snap.as_ref().and_then(|s| s.recs().why_pick_pair(p, before, &title))
                        };
                        ids.push(*t);
                        whys.push(why);
                        items.push(p.item.clone());
                    }
                }
                // New music (never under «Миксы только из скачанного»).
                Item::Stream(_) if !streams_allowed(wants_new, &prefs, kind) => {}
                Item::Stream(r) => {
                    let pooled = self.recs.radio.run.as_ref().and_then(|run| run.pool.get(r).cloned());
                    let Some(t) = pooled.or_else(|| self.stream_track(r)) else { continue };
                    self.streaming.learn(std::slice::from_ref(&t));
                    if let Some(tid) = self.upsert_streams(std::slice::from_ref(&t)).first().copied() {
                        // New music that is a track played lately or queued.
                        if lately.contains(&tid) || ids.contains(&tid) {
                            continue;
                        }
                        explained |= first_batch;
                        let found = self.recs.radio.run.as_ref().and_then(|run| run.via.get(r).cloned());
                        ids.push(tid);
                        whys.push(found.or_else(|| self.discovery_why(&t)));
                        items.push(p.item.clone());
                        if let Some(run) = self.recs.radio.run.as_mut() {
                            run.streams.insert(tid, r.clone());
                        }
                        // A radio's new song about to play is heard first
                        // when it can be (the wave asks for its own): by a
                        // free preview, a YouTube Music one for its songs.
                        if !self.recs.radio.run.as_ref().is_some_and(|run| is_wave(&run.state.seed)) {
                            self.want_preview(tid, (r.service == Service::Youtube).then(|| r.id.clone()));
                        }
                    }
                }
            }
        }
        // YouTube Music asks to wait (it may have begun while these were
        // picked): only what plays now is queued.
        let paused_now = !prefs.mixes_downloaded_only && self.pause_left(Service::Youtube).is_some();
        if paused_now && !ids.is_empty() {
            let picked = ids.len();
            let (mut keep, mut keep_why, mut keep_items) = (Vec::with_capacity(picked), Vec::with_capacity(picked), Vec::with_capacity(picked));
            for ((t, why), item) in ids.into_iter().zip(whys).zip(items) {
                if self.plays_now(t) {
                    keep.push(t);
                    keep_why.push(why);
                    keep_items.push(item);
                }
            }
            items = keep_items;
            if keep.len() < picked {
                log::info!("radio: {} of {picked} picks wait for YouTube Music's pause, not queued", picked - keep.len());
            }
            (ids, whys) = (keep, keep_why);
        }
        // What was picked and is not queued was never served: the radio
        // (its served songs, the wave's blocks) forgets it.
        let dropped: Vec<Item> = picks.iter().map(|p| p.item.clone()).filter(|x| !items.contains(x)).collect();
        if !dropped.is_empty()
            && let Some(run) = self.recs.radio.run.as_mut()
        {
            run.state.forget(&dropped);
            if run.extending {
                run.forgotten.extend(dropped);
            }
        }
        if ids.is_empty() && paused_pick && !paused_now {

            // The pause ended while it picked among the files: as ever now.
            self.radio_extend();
            return;
        }
        if paused_now && ids.is_empty() {
            // Nothing that plays now: the queue waits for the pause (see
            // `streams::held`), and the radio picks again after it.
            let left = self.pause_left(Service::Youtube).unwrap_or(Duration::from_secs(30));
            log::info!("radio: nothing that plays while YouTube Music asks to wait; picks again in {} s", left.as_secs());
            self.recs.radio.paused_dry = Some((id, std::time::Instant::now() + left));
            let after = left + crate::streams::wake_jitter();
            self.streaming.spawn_internal(async move {
                tokio::time::sleep(after).await;
                Internal::Recs(Msg::Radio(RadioMsg::PauseOver(id)))
            });
            self.publish_player();
            return;
        }
        let waiting_refill = {
            let Some(run) = self.recs.radio.run.as_mut() else { return };
            // A wave with no picks left waits while its filter is topped up (both
            // on startup and mid-stream; it gives up once the top-up brings nothing
            // or the post-refill pick still yields nothing, see
            // [`Worker::wave_refill_ended`]).
            let local_only = prefs.mixes_downloaded_only;
            if !local_only && ids.is_empty() && is_wave(&run.state.seed) {
                if run.refill.is_none()
                    && let Some(token) = refill
                {
                    log::info!("wave: nothing new of its filter yet, it waits for the top-up of {token}");
                    run.refill = Some(Refill::default());
                }
                if run.refill.as_ref().is_some_and(|r| !r.done) {
                    run.want = true;
                    true
                } else {
                    false
                }
            } else {
                false
            }
        };
        if waiting_refill {
            self.niche_tick();
            self.publish_player();
            return;
        }
        let upcoming_empty = self.queue.upcoming().is_empty();
        let Some(run) = self.recs.radio.run.as_mut() else { return };
        let mut went_dry = false;
        if run.queue_gen.is_some() {
            let dry = ids.is_empty();
            if is_wave(&run.state.seed) {
                went_dry = dry && upcoming_empty && (run.wave_dry.is_none() || run.resume);
                run.refill = None;
            }
            run.wave_dry = dry.then(|| snap.as_ref().map(Arc::downgrade)).flatten();
            if dry {
                run.want = false;
            }
        }
        if went_dry {
            log::info!("wave: its filter has nothing left");
            self.toast_nothing_to_play();
        }
        let Some(run) = self.recs.radio.run.as_mut() else { return };
        let new_now = ids.iter().filter(|t| run.streams.contains_key(t)).count();
        run.queued.0 += ids.len();
        run.queued.1 += new_now;
        log::info!(
            "radio «{}»: {} more, {new_now} new; {} of {} new so far ({:.0} %), {} new left",
            run.title.title_in(v::Locale::Ru),
            ids.len(),
            run.queued.1,
            run.queued.0,
            100.0 * run.queued.1 as f32 / run.queued.0.max(1) as f32,
            run.state.new_left()
        );
        if run.autoplay && ids.is_empty() {
            // Nothing fits (a small library under «только скачанное»): the
            // queue simply ends, and autoplay waits for another one.
            log::info!("autoplay: nothing to go on with");
            self.recs.radio.autoplay_dry = run.queue_gen;
            self.recs.radio.run = None;
            self.session_saved.mark_dirty();
            self.radio_stops_waiting();
            self.publish_player();
            return;
        }
        match run.queue_gen {
            None if ids.is_empty() => {
                self.recs.radio.run = None;
                self.session_saved.mark_dirty();
                self.next_origin = None;
                if self.effective_offline() {
                    self.toast_err(nikgob_core::i18n::mobile_in(self.locale()).offline_cannot_play_toast, None);
                } else {
                    self.toast_nothing_to_play();
                }
                self.publish_player();
            }
            None => {
                let origin = run.title.to_queue_origin();
                let ctx = run.ctx;
                // A radio's picks are a path: they keep their order (or play
                // shuffled under shuffle with «Перемешивать радио и
                // автовоспроизведение»); the shuffle button stays as it is.
                self.new_list(None);
                let shuffled = self.shuffle_radio();
                self.queue.set_path(&ids, origin, shuffled);
                self.play_context = ctx;
                self.play_context_id = None;
                let generation = self.queue.generation();
                // In the picks' own order, as `whys` are.
                let entries: Vec<u64> = self.queue.context_order().iter().map(|e| e.id).collect();
                self.recs.why.clear();
                self.explain_entries(&entries, whys);
                if let Some(run) = self.recs.radio.run.as_mut() {
                    run.queue_gen = Some(generation);
                    run.refill = None;
                    run.added.extend(entries);
                }
                if let Some(e) = self.queue.current() {
                    self.start(e);
                }
            }
            Some(_) => {
                let resume = std::mem::take(&mut run.resume);
                let in_queue: HashSet<TrackId> = self.queue.tracks().into_iter().collect();
                let mut fresh_ids = Vec::with_capacity(ids.len());
                let mut fresh_whys = Vec::with_capacity(whys.len());
                for (t, why) in ids.into_iter().zip(whys.into_iter()) {
                    if !in_queue.contains(&t) && !fresh_ids.contains(&t) {
                        fresh_ids.push(t);
                        fresh_whys.push(why);
                    }
                }
                let shuffled = self.shuffle_radio();
                let entries: Vec<u64> = self.queue.enqueue_path(&fresh_ids, shuffled).iter().map(|e| e.id).collect();
                // New songs taken out for their previews: the picks stand
                // in their places, in the queue's order.
                let slots = self.recs.radio.run.as_mut().map(|r| std::mem::take(&mut r.slots)).unwrap_or_default();
                let left = into_slots(&mut self.queue, &entries, slots);
                if let Some(run) = self.recs.radio.run.as_mut()
                    && !entries.is_empty()
                {
                    run.slots = left;
                }
                self.explain_entries(&entries, fresh_whys);
                let came = !entries.is_empty();
                if let Some(run) = self.recs.radio.run.as_mut() {
                    run.added.extend(entries);
                    if !came {
                        // Even when `ids` was non-empty, if every pick was
                        // already in the queue nothing was added: mark dry for
                        // this snapshot so `publish_player -> radio_top_up`
                        // cannot spin.
                        run.wave_dry = snap.as_ref().map(Arc::downgrade);
                        run.want = false;
                    } else {
                        run.wave_dry = None;
                    }
                }
                let waiting = self.playing.is_none() && matches!(self.status, v::Status::Stopped | v::Status::Buffering);
                // «↻ Другой вайб»: its first pick is here, the song it was
                // pressed on gives way (unless the sleep timer ends with it);
                // nothing came, it plays on and the wish is gone.
                let vibe = self.recs.radio.run.as_mut().and_then(|r| r.vibe_skip.take()).filter(|_| came);
                if resume && waiting {
                    match self.queue.current() {
                        Some(e) => self.start(e),
                        None => self.radio_stops_waiting(),
                    }
                } else if vibe.is_some() && vibe == self.playing.map(|e| e.id) && !self.sleep_ends_with_playing() {
                    self.vibe_move_on();
                } else {
                    self.preload_next();
                    self.publish_player();
                }
            }
        }
        if !self.radio_local_only() {
            self.radio_splice_new();
            self.radio_refill();
        }
        self.radio_prune();
    }

    pub(crate) fn radio_ran_out(&mut self) {
        if !self.radio_alive() {
            return;
        }
        let snap = self.snapshot();
        let (waiting_refill, should_extend) = {
            let Some(run) = self.recs.radio.run.as_mut() else { return };
            if let (Some(dry), Some(snap)) = (&run.wave_dry, &snap)
                && std::sync::Weak::ptr_eq(dry, &Arc::downgrade(snap))
            {
                return;
            }
            run.resume = true;
            if run.refill.as_ref().is_some_and(|f| !f.done) {
                run.want = true;
                (true, false)
            } else {
                (false, !run.extending)
            }
        };
        if waiting_refill {
            self.status = v::Status::Buffering;
            self.niche_tick();
            self.publish_player();
        } else if should_extend {
            self.radio_extend();
        }
    }

}

#[cfg(test)]
mod dry_guard_tests {
    use std::sync::{Arc, Weak};

    #[test]
    fn dry_snapshot_pointer_matches_until_snapshot_rebuilt() {
        let s1 = Arc::new(1u8);
        let dry: Option<Weak<u8>> = Some(Arc::downgrade(&s1));
        assert!(dry.as_ref().is_some_and(|d| Weak::ptr_eq(d, &Arc::downgrade(&s1))));
        let s2 = Arc::new(2u8);
        assert!(!dry.as_ref().is_some_and(|d| Weak::ptr_eq(d, &Arc::downgrade(&s2))));
    }
}
