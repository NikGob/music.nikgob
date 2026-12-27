//! The library's part of the search, off the player's loop.
//!
//! [`Command::Search`] read the library on the worker's thread, a quarter
//! of a second and more for a word of a letter or two, while no click or
//! playback event was answered. Now the query goes to a thread of its own
//! with a resolver of its own ([`crate::Resolver::fork`]); the answer comes
//! back to the loop, which shows it and then asks the services, as it did.
//!
//! * **Newest wins.** Queries that wait while one is read are one read: the
//!   newest.
//! * **Stale answers are dropped.** Every query (an emptied field too) has
//!   a number; an answer to any but the newest is never shown, so a slow
//!   read cannot put an older query's rows over the newer one's.
//!
//! [`Command::Search`]: nikgob_view::Command::Search

use std::time::Instant;

use crossbeam_channel::{Receiver, Sender};
use nikgob_view as v;

use crate::convert::Resolver;
use crate::{Later, Worker};

/// Most of each kind the library's part shows.
const SHOWN: u32 = 20;
/// Most tracks the «Add to playlist» dialog search shows.
const PLAYLIST_SHOWN: u32 = 50;

enum SearchRequest {
    Main(Query),
    Playlist(Query),
}

struct Query {
    seq: u64,
    /// As typed (the view shows it so).
    raw: String,
    only_local: bool,
    locale: nikgob_core::i18n::Locale,
}

/// The library's answer to query `seq`.
pub(crate) struct Answer {
    seq: u64,
    raw: String,
    tracks: Vec<v::TrackRow>,
    releases: Vec<v::ReleaseCard>,
    artists: Vec<v::ArtistCard>,
    playlists: Vec<v::PlaylistCard>,
    /// The tracks found with their ISRCs: the services' sections match
    /// their songs to them.
    lib_tracks: Vec<(nikgob_library::TrackRow, Option<String>)>,
}

/// The library's isolated answer to a playlist-add search query `seq`.
pub(crate) struct PlaylistAnswer {
    seq: u64,
    raw: String,
    tracks: Vec<v::TrackRow>,
}

impl Answer {
    /// The answer of a search without the library («Источники» of the
    /// search leave it out).
    fn empty(seq: u64, raw: String) -> Self {
        Self {
            seq,
            raw,
            tracks: Vec::new(),
            releases: Vec::new(),
            artists: Vec::new(),
            playlists: Vec::new(),
            lib_tracks: Vec::new(),
        }
    }
}

/// The worker's end of the search thread.
pub(crate) struct LibrarySearch {
    /// `None`: no thread (it did not start or it stopped): read on the loop.
    queries: Option<Sender<SearchRequest>>,
    /// The newest main search query.
    seq: u64,
    /// The newest playlist-add dialog search query.
    playlist_seq: u64,
}

impl LibrarySearch {
    /// Starts the thread with a fork of the worker's resolver; answers go
    /// to the loop through `later`.
    pub(crate) fn start(res: &Resolver, later: Sender<Later>) -> Self {
        let (queries, inbox) = crossbeam_channel::unbounded::<SearchRequest>();
        let fork = res.fork();
        let spawned = std::thread::Builder::new().name("nikgob-search".into()).spawn(move || run(&inbox, &later, fork));
        let queries = match spawned {
            Ok(_) => Some(queries),
            Err(e) => {
                log::error!("search: its thread did not start, the library is read on the loop: {e}");
                None
            }
        };
        Self { queries, seq: 0, playlist_seq: 0 }
    }
}

fn run(inbox: &Receiver<SearchRequest>, later: &Sender<Later>, mut res: Resolver) {
    while let Ok(first) = inbox.recv() {
        let mut main_q: Option<Query> = None;
        let mut playlist_q: Option<Query> = None;
        let take_req = |req: SearchRequest, main_q: &mut Option<Query>, playlist_q: &mut Option<Query>| match req {
            SearchRequest::Main(q) => *main_q = Some(q),
            SearchRequest::Playlist(q) => *playlist_q = Some(q),
        };
        take_req(first, &mut main_q, &mut playlist_q);
        while let Ok(newer) = inbox.try_recv() {
            take_req(newer, &mut main_q, &mut playlist_q);
        }
        if let Some(q) = main_q {
            let answer = read(&mut res, q.seq, q.raw, q.only_local, q.locale);
            if later.send(Later::new("the library's search answer", move |w| w.library_answered(answer))).is_err() {
                return;
            }
        }
        if let Some(q) = playlist_q {
            let answer = read_playlist(&mut res, q.seq, q.raw, q.only_local, q.locale);
            if later.send(Later::new("the playlist add search answer", move |w| w.playlist_search_answered(answer))).is_err() {
                return;
            }
        }
    }
}

/// The library's answer to `raw` (its words, at most [`SHOWN`] of each kind).
fn read(res: &mut Resolver, seq: u64, raw: String, only_local: bool, loc: nikgob_core::i18n::Locale) -> Answer {
    let started = Instant::now();
    let lib = res.library().clone();
    let text = raw.trim();
    let mut r = lib.search(text, SHOWN).unwrap_or_default();
    if only_local {
        r.tracks.retain(|t| t.has_local);
        r.releases.retain(|x| x.local_tracks > 0);
        r.artists.retain(|a| a.local_track_count > 0);
    }
    log::debug!(
        target: "nikgob_runtime::streams",
        "search «{text}»: library {} tracks, {} albums in {} ms",
        r.tracks.len(),
        r.releases.len(),
        started.elapsed().as_millis()
    );
    let tracks = r.tracks.iter().map(|t| res.track_in(t, loc)).collect();
    let releases = r.releases.iter().map(|x| res.release(x)).collect();
    let artists = r.artists.iter().map(|a| res.artist(a)).collect();
    let playlists = r.playlists.iter().map(|p| res.playlist(p)).collect();
    let lib_tracks = r
        .tracks
        .into_iter()
        .map(|t| {
            let isrc = lib.get_track(t.id).ok().flatten().and_then(|x| x.isrc);
            (t, isrc)
        })
        .collect();
    Answer { seq, raw, tracks, releases, artists, playlists, lib_tracks }
}

fn read_playlist(res: &mut Resolver, seq: u64, raw: String, only_local: bool, loc: nikgob_core::i18n::Locale) -> PlaylistAnswer {
    let lib = res.library().clone();
    let text = raw.trim();
    let mut r = lib.search(text, PLAYLIST_SHOWN).unwrap_or_default();
    if only_local {
        r.tracks.retain(|t| t.has_local);
    }
    let tracks = r.tracks.iter().map(|t| res.track_in(t, loc)).collect();
    PlaylistAnswer { seq, raw, tracks }
}

impl Worker {
    /// `Command::Search`: the library's part is read off the loop, then
    /// shown with the services asked ([`Self::library_answered`]); an
    /// emptied field clears the search at once.
    pub(crate) fn search(&mut self, q: String) {
        self.library_search.seq += 1;
        let seq = self.library_search.seq;
        let sources = self.streaming.search.sources;
        if q.trim().is_empty() {
            self.search_streams("", Vec::new());
            self.publish(|s| {
                s.search = v::SearchView {
                    sources,
                    ..Default::default()
                };
            });
            return;
        }
        if !sources.library {
            self.library_answered(Answer::empty(seq, q));
            return;
        }
        let locale = self.locale();
        let only_local = self.effective_offline() || self.state.read().prefs.library_only_downloaded;
        let q = match &self.library_search.queries {
            Some(queries) => match queries.send(SearchRequest::Main(Query { seq, raw: q, only_local, locale })) {
                Ok(()) => return,
                Err(e) => match e.0 {
                    SearchRequest::Main(q) | SearchRequest::Playlist(q) => q.raw,
                },
            },
            None => q,
        };
        log::warn!("search: its thread stopped, the library is read on the loop");
        self.library_search.queries = None;
        let answer = read(&mut self.res, seq, q, only_local, locale);
        self.library_answered(answer);
    }

    /// `Command::SearchPlaylistTracks`: isolated library track search for the
    /// «Add to playlist» dialog, never overwriting `ViewState::search`.
    pub(crate) fn search_playlist_tracks(&mut self, q: String) {
        self.library_search.playlist_seq += 1;
        let seq = self.library_search.playlist_seq;
        if q.trim().is_empty() {
            self.publish(|s| s.playlist_search = v::PlaylistSearchView::default());
            return;
        }
        let query_preview = q.clone();
        self.publish(|s| {
            s.playlist_search.query = query_preview;
            s.playlist_search.searching = true;
        });
        let locale = self.locale();
        let only_local = self.effective_offline() || self.state.read().prefs.library_only_downloaded;
        let q = match &self.library_search.queries {
            Some(queries) => match queries.send(SearchRequest::Playlist(Query { seq, raw: q, only_local, locale })) {
                Ok(()) => return,
                Err(e) => match e.0 {
                    SearchRequest::Main(q) | SearchRequest::Playlist(q) => q.raw,
                },
            },
            None => q,
        };
        log::warn!("search: its thread stopped, the playlist search is read on the loop");
        self.library_search.queries = None;
        let answer = read_playlist(&mut self.res, seq, q, only_local, locale);
        self.playlist_search_answered(answer);
    }

    pub(crate) fn playlist_search_answered(&mut self, a: PlaylistAnswer) {
        if a.seq != self.library_search.playlist_seq {
            return;
        }
        self.publish(|s| {
            s.playlist_search = v::PlaylistSearchView {
                query: a.raw,
                searching: false,
                tracks: a.tracks,
            };
        });
    }

    /// The library answered query `a.seq`: shown when it is the newest
    /// (the services' sections and the merged answer stay until their new
    /// answers), then the services and the torrents are asked.
    pub(crate) fn library_answered(&mut self, a: Answer) {
        if a.seq != self.library_search.seq {
            log::debug!(target: "nikgob_runtime::streams", "search: the answer to «{}» came after a newer query", a.raw.trim());
            return;
        }
        let Answer { raw, tracks, releases, artists, playlists, lib_tracks, .. } = a;
        let trimmed = raw.trim().to_owned();
        let sources = self.streaming.search.sources;
        self.publish(|s| {
            s.search = v::SearchView {
                query: raw,
                tracks,
                releases,
                artists,
                playlists,
                searching: false,
                sources,
                // The services' sections and the merged answer stay until
                // their new answers.
                streams: std::mem::take(&mut s.search.streams),
                answer: std::mem::take(&mut s.search.answer),
                torrents: std::mem::take(&mut s.search.torrents),
            };
        });
        self.turn.lap("library shown");
        self.search_streams(&trimmed, lib_tracks);
        self.turn.lap("services asked");
        if sources.torrents && !self.effective_offline() && self.state.read().search.torrents.query != trimmed {
            self.search_torrents(trimmed);
        }
    }
}
