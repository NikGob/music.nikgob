//! Album / playlist / artist pages of a service, and playing and liking
//! stream items by remote id. Nothing joins the library by being shown; a
//! track gets its (outside-the-library) row when it is queued.
//!
//! What was fetched is kept ([`PageCache`]): albums for a day, artists for
//! six hours, playlists for half an hour or until a sync sees a new
//! version. Opening it again (going back) shows it at once and asks
//! nothing; one fetch serves everyone who asked while it ran (opening an
//! album and pressing play is one request).

use std::collections::HashMap;
use std::time::{Duration, Instant};

use nikgob_core::model::{EventContext, LikeTarget, TrackId};
use nikgob_core::streaming::{
    EntityKind, RemoteId, Service, StreamAlbum, StreamArtist, StreamError, StreamPlaylist, StreamTrack, join_names,
};
use nikgob_view::{self as v, Command};

use super::{Msg, error_text_in};
use crate::Worker;

/// What a service sent for a page.
#[derive(Clone)]
pub(crate) enum PageData {
    Album(StreamAlbum),
    Playlist(StreamPlaylist),
    Artist { artist: StreamArtist, top_tracks: Vec<StreamTrack> },
}

/// What to do with an album / playlist once it is fetched.
#[derive(Clone)]
pub(crate) enum Then {
    Play {
        start: Option<RemoteId>,
        shuffle: bool,
    },
    Like(bool),
    /// The album to «Хочу скачать» without a like.
    Download,
    /// The playlist into the library, following its service.
    Follow,
    /// After the current track ([`Command::PlayStreamAlbumNext`]).
    Next,
    /// At the end of the queue ([`Command::EnqueueStreamAlbum`]).
    Enqueue,
    /// Into a library playlist ([`Command::AddStreamAlbumToPlaylist`]).
    AddToPlaylist(v::PlaylistId),
    /// «Радио по альбому» / «Радио по плейлисту» of it.
    Radio,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Kind {
    Album,
    Playlist,
    Artist,
}

/// A page of a service: its kind and remote id.
pub(crate) type Key = (Kind, RemoteId);

/// Pages kept at most.
const PAGES_MAX: usize = 400;

/// Web cover urls a UI is told to ask anew at most: the newest ones, so a
/// long run of refreshes does not grow the list for the window's life.
const REFETCH_KEPT: usize = 64;

/// The album `id` is being fetched (`inflight`: the fetches running).
fn album_fetching<W>(inflight: &HashMap<Key, W>, id: &RemoteId) -> bool {
    inflight.contains_key(&(Kind::Album, id.clone()))
}

pub(crate) fn key_of(page: &v::StreamPage) -> Key {
    let kind = match page {
        v::StreamPage::Album(_) => Kind::Album,
        v::StreamPage::Playlist(_) => Kind::Playlist,
        v::StreamPage::Artist(_) => Kind::Artist,
    };
    (kind, page.remote().clone())
}

fn key_of_data(d: &PageData) -> Key {
    match d {
        PageData::Album(a) => (Kind::Album, a.id.clone()),
        PageData::Playlist(p) => (Kind::Playlist, p.id.clone()),
        PageData::Artist { artist, .. } => (Kind::Artist, artist.id.clone()),
    }
}

/// Who waits for a fetch.
pub(crate) enum Waiter {
    Page { seq: u64, page: v::StreamPage },
    Then(Then),
    /// Explicit «Обновить обложку» waiting for its outcome toast.
    CoverRefresh,
}

/// Fetched pages, and the fetches running with who waits for them.
#[derive(Default)]
pub(crate) struct PageCache {
    /// When each page was fetched; `None` once it is stale (asked for anew),
    /// which is never a time: nothing here counts back from the clock, so a
    /// machine that has been up for less than a page's life cannot underflow.
    entries: HashMap<Key, (Option<Instant>, PageData)>,
    inflight: HashMap<Key, Vec<Waiter>>,
    cover_refreshes: std::collections::HashSet<RemoteId>,
}

impl PageCache {
    /// Whatever was fetched, however long ago (marks, counts).
    pub(crate) fn get(&self, key: &Key) -> Option<&PageData> {
        self.entries.get(key).map(|(_, d)| d)
    }

    /// Fetched less than `ttl` ago.
    pub(crate) fn fresh(&self, key: &Key, ttl: Duration) -> Option<&PageData> {
        self.entries
            .get(key)
            .filter(|(at, _)| at.is_some_and(|at| at.elapsed() < ttl))
            .map(|(_, d)| d)
    }

    pub(crate) fn album(&self, id: &RemoteId) -> Option<&StreamAlbum> {
        match self.get(&(Kind::Album, id.clone())) {
            Some(PageData::Album(a)) => Some(a),
            _ => None,
        }
    }

    pub(crate) fn playlist(&self, id: &RemoteId) -> Option<&StreamPlaylist> {
        match self.get(&(Kind::Playlist, id.clone())) {
            Some(PageData::Playlist(p)) => Some(p),
            _ => None,
        }
    }

    pub(crate) fn put(&mut self, data: PageData) {
        if self.entries.len() >= PAGES_MAX
            && let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, (at, _))| *at)
                .map(|(k, _)| k.clone())
        {
            self.entries.remove(&oldest);
        }
        self.entries.insert(key_of_data(&data), (Some(Instant::now()), data));
    }

    /// The playlist changed in its service: the next open fetches it.
    pub(crate) fn stale_playlist(&mut self, id: &RemoteId) {
        self.stale(&(Kind::Playlist, id.clone()));
    }

    /// The album is asked for anew («Обновить обложку»): the next open
    /// fetches it.
    pub(crate) fn stale_album(&mut self, id: &RemoteId) {
        self.stale(&(Kind::Album, id.clone()));
    }

    fn stale(&mut self, key: &Key) {
        if let Some((at, _)) = self.entries.get_mut(key) {
            *at = None;
        }
    }
}

/// The first choice for artist playback (the discography comes newest first).
pub(crate) fn newest_release(a: &StreamArtist) -> Option<RemoteId> {
    a.albums.first().map(|al| al.id.clone())
}

/// The row of a service's track `t`, `track` its library track if it has
/// one (it reads only the library: the home's builder makes rows too).
pub(crate) fn stream_row_of(lib: &nikgob_library::Library, t: &StreamTrack, track: Option<TrackId>) -> v::StreamTrackRow {
    let row = track.and_then(|id| lib.get_track_row(id).ok().flatten());
    let album = t.album.as_ref();
    let shared_local = row.as_ref().is_some_and(|r| !r.has_local && r.recording_local);
    let elsewhere = if shared_local {
        track.and_then(|id| lib.recording_album(id).ok().flatten()).map(|(_, title)| title)
    } else {
        None
    };
    let has_local = row.as_ref().is_some_and(|r| r.is_downloaded());
    let temporary = !shared_local && row.as_ref().is_some_and(|r| r.is_temporary());
    v::StreamTrackRow {
        remote: t.id.clone(),
        title: t.title.clone(),
        artist: t.artist_line(),
        artists: t.artists.as_slice().into(),
        album: album.map(|a| a.title.clone()),
        album_id: album.and_then(|a| a.id.clone()),
        duration: t.duration_ms.map(Duration::from_millis),
        disc_no: t.disc_no.unwrap_or(1),
        track_no: t.track_no.unwrap_or(0),
        cover_url: t.cover_url.clone(),
        kind: t.kind,
        playable: t.playable,
        in_library: track
            .and_then(|id| lib.track_in_library(id).ok().flatten())
            .unwrap_or(false),
        liked: row.as_ref().is_some_and(|r| r.liked),
        has_local,
        temporary,
        elsewhere,
        track,
        also_on: Vec::new(),
    }
}

/// How much of a service's album `a` the library has ([`Worker::album_have`]),
/// `theirs` the service's track count ([`Worker::album_theirs`]).
pub(crate) fn album_have_of(
    lib: &nikgob_library::Library,
    a: &StreamAlbum,
    theirs: u32,
) -> (Option<nikgob_core::model::ReleaseId>, v::AlbumHave) {
    let release = lib.release_by_remote(&a.id).ok().flatten();
    // The service's count when the library knows fewer of its places: a
    // few songs of the user's are a few of all of them.
    let p = release.and_then(|r| lib.release_progress(r).ok().flatten()).map(|mut p| {
        p.total = p.total.max(theirs);
        p
    });
    let have = v::AlbumHave {
        local: p.map_or(0, |p| p.local),
        in_library: p.map_or(0, |p| p.in_library),
        total: p.map_or(0, |p| p.total).max(theirs),
        // The album is shown whole; only some songs of it are the user's.
        mine: p.filter(|p| p.partial()).map(|p| p.wanted),
    };
    (release, have)
}

/// The card of a service's album `a` ([`album_have_of`] says how much of it
/// the library has).
pub(crate) fn album_card_of(lib: &nikgob_library::Library, a: &StreamAlbum, theirs: u32) -> v::StreamAlbumCard {
    let (release, have) = album_have_of(lib, a, theirs);
    v::StreamAlbumCard {
        remote: a.id.clone(),
        title: a.title.clone(),
        artist: join_names(&a.artists),
        artists: a.artists.as_slice().into(),
        year: a.year,
        release_type: a.release_type,
        cover_url: a.cover_url.clone(),
        total_tracks: a.total_tracks,
        release,
        have,
    }
}

impl Worker {
    pub(crate) fn load_stream(&mut self, page: v::StreamPage) {
        let remote = page.remote().clone();
        let Some(svc) = self.service(remote.service) else {
            let mut view = v::StreamPageView::loading(page);
            view.loading = false;
            view.error = Some(self.off_text(remote.service));
            self.publish(|s| s.stream_page = Some(view));
            return;
        };
        self.streaming.page_seq += 1;
        let seq = self.streaming.page_seq;
        let key = key_of(&page);
        let ttl = self.page_ttl(key.0);
        // Fetched lately: shown at once, nothing is asked.
        if let Some(data) = self.streaming.pages.fresh(&key, ttl).cloned() {
            log::debug!("{:?} {}: from the page cache", key.0, key.1);
            // The page can outlive its entries in the bounded track cache.
            if let PageData::Artist { top_tracks, .. } = &data {
                self.streaming.learn(top_tracks);
            }
            let view = self.page_view(&page, &data);
            self.publish(|s| s.stream_page = Some(view));
            return;
        }
        // Fetched long ago: shown while it is fetched again.
        let view = match self.streaming.pages.get(&key).cloned() {
            Some(data) => {
                let mut view = self.page_view(&page, &data);
                view.loading = true;
                view
            }
            None => v::StreamPageView::loading(page.clone()),
        };
        self.publish(|s| s.stream_page = Some(view));
        self.fetch_page(key, Waiter::Page { seq, page }, svc);
    }

    /// «Обновить обложку» of a service's album: what the service, the page
    /// cache and the UI keep of it and of its cover goes, its page is
    /// fetched again (now, when it is open, or as a background album fetch),
    /// and so is the discography of the open artist that shows it.
    /// Reports an explicit toast on completion (updated / not found / error).
    pub(crate) fn refresh_stream_album_cover(&mut self, id: RemoteId) {
        let Some(svc) = self.service(id.service) else {
            let s = nikgob_core::i18n::activity_in(self.locale());
            self.toast_err(s.cover_refresh_failed, None);
            return;
        };
        if !album_fetching(&self.streaming.pages.inflight, &id) {
            self.toast_work(crate::cover_refresh::looking(self.locale()), None);
        }
        self.streaming.pages.cover_refreshes.insert(id.clone());
        self.streaming.pages.stale_album(&id);
        svc.forget(EntityKind::Album, &id.id);
        let (page, artist) = {
            let s = self.state.read();
            let page = s.stream_page.as_ref().filter(|p| *p.page.remote() == id).map(|p| (p.page.clone(), p.cover_url.clone()));
            let artist = s.artist.as_ref().and_then(|a| {
                let card = a.discography.albums.iter().find(|c| c.remote == id)?;
                Some((a.card.id, card.cover_url.clone()))
            });
            (page, artist)
        };
        // The covers are asked anew once the fetch says what the album's is
        // now ([`Self::loaded`]): asking the old one here would be a second
        // `refetch_covers` in the same frame, and the UI takes only the last.
        if let Some((page @ v::StreamPage::Album(_), _)) = page {
            self.load_stream(page);
        } else {
            self.fetch_page((Kind::Album, id.clone()), Waiter::CoverRefresh, svc);
        }
        if let Some((artist, _)) = artist {
            let _ = self.lib.cache_drop(&super::discography::cache_key(artist));
            self.load_discography(artist, false);
        }
    }

    /// Web covers a UI asks anew: added to the ones it has not taken yet, so
    /// two refreshes in one frame both reach it (it reads the list once per
    /// change of the count).
    pub(crate) fn refetch_covers(&mut self, urls: impl IntoIterator<Item = String>) {
        let urls: Vec<String> = urls.into_iter().filter(|u| !u.is_empty()).collect();
        if urls.is_empty() {
            return;
        }
        self.publish(|s| {
            let mut all = std::mem::take(&mut s.refetch_covers.1);
            for url in urls {
                if !all.contains(&url) {
                    all.push(url);
                }
            }
            if all.len() > REFETCH_KEPT {
                all.drain(..all.len() - REFETCH_KEPT);
            }
            s.refetch_covers = (s.refetch_covers.0 + 1, all);
        });
    }

    /// How long a page of this kind is shown without asking again.
    fn page_ttl(&self, kind: Kind) -> Duration {
        let s = &self.streaming.schedule;
        match kind {
            Kind::Album => s.album_ttl,
            Kind::Artist => s.artist_ttl,
            Kind::Playlist => s.playlist_ttl,
        }
    }

    /// Fetches a page for `waiter`, or adds it to the fetch already running.
    fn fetch_page(&mut self, key: Key, waiter: Waiter, svc: std::sync::Arc<dyn nikgob_core::streaming::StreamService>) {
        if let Some(waiting) = self.streaming.pages.inflight.get_mut(&key) {
            log::debug!("{:?} {}: joins the fetch running", key.0, key.1);
            waiting.push(waiter);
            return;
        }
        self.streaming.pages.inflight.insert(key.clone(), vec![waiter]);
        let k = key.clone();
        let abort_key = key;
        self.streaming.spawn_guarded(
            async move {
                let id = &k.1.id;
                let result = match k.0 {
                    Kind::Album => svc.album(id).await.map(PageData::Album),
                    Kind::Playlist => svc.playlist(id).await.map(PageData::Playlist),
                    Kind::Artist => match svc.artist(id).await {
                        Ok(artist) => {
                            // YouTube Music caches the top tracks with the artist page.
                            let top_tracks = svc.artist_top(id).await.unwrap_or_default();
                            Ok(PageData::Artist { artist, top_tracks })
                        }
                        Err(e) => Err(e),
                    },
                };
                Msg::Loaded { key: k, result }
            },
            move || Msg::Loaded {
                key: abort_key,
                result: Err(StreamError::Network("page fetch aborted".into())),
            },
        );
    }

    /// A fetch came back: kept, and everyone waiting for it hears.
    pub(crate) fn loaded(&mut self, key: Key, result: Result<PageData, StreamError>) {
        if let Ok(data) = &result {
            self.remember(data);
        }
        for w in self.streaming.pages.inflight.remove(&key).unwrap_or_default() {
            match w {
                Waiter::Page { seq, page } => self.page_loaded(seq, page, result.clone()),
                Waiter::Then(then) => self.fetched(then, result.clone()),
                Waiter::CoverRefresh => {}
            }
        }
        if key.0 == Kind::Album && self.streaming.pages.cover_refreshes.remove(&key.1) {
            let s = nikgob_core::i18n::activity_in(self.locale());
            match &result {
                Ok(PageData::Album(a)) => {
                    if let Some(url) = &a.cover_url {
                        self.refetch_covers([url.clone()]);
                        self.toast_ok(s.cover_updated, None);
                    } else {
                        self.toast_info(s.no_better_cover, None);
                    }
                }
                Ok(_) => self.toast_info(s.no_better_cover, None),
                Err(_) => self.toast_err(s.cover_refresh_failed, None),
            }
        }
    }

    pub(crate) fn remember(&mut self, data: &PageData) {
        let guest = self.is_guest();
        match data {
            PageData::Album(a) => {
                if !guest {
                    self.learn_album(a);
                }
                self.streaming.learn(&a.tracks);
            }
            PageData::Playlist(p) => self.streaming.learn(&p.tracks),
            PageData::Artist { top_tracks, .. } => self.streaming.learn(top_tracks),
        }
        self.streaming.pages.put(data.clone());
    }

    pub(crate) fn page_loaded(
        &mut self,
        seq: u64,
        page: v::StreamPage,
        result: Result<PageData, StreamError>,
    ) {
        if seq != self.streaming.page_seq {
            return;
        }
        let view = match result {
            Ok(data) => self.page_view(&page, &data),
            Err(e) => {
                log::warn!("{page:?}: {e}");
                let mut view = v::StreamPageView::loading(page);
                view.loading = false;
                view.error = Some(error_text_in(&e, self.locale()));
                view
            }
        };
        self.publish(|s| s.stream_page = Some(view));
    }

    /// Refreshes the open page's library marks (likes, files) after a change.
    pub(crate) fn refresh_stream_page(&mut self) {
        let Some(page) = self.state.read().stream_page.as_ref().map(|p| p.page.clone()) else {
            return;
        };
        let data = self.streaming.pages.get(&key_of(&page)).cloned();
        if let Some(data) = data {
            let view = self.page_view(&page, &data);
            self.publish(|s| s.stream_page = Some(view));
        }
    }

    fn page_view(&mut self, page: &v::StreamPage, data: &PageData) -> v::StreamPageView {
        let mut view = v::StreamPageView::loading(page.clone());
        view.loading = false;
        match data {
            PageData::Album(a) => {
                view.title = a.title.clone();
                view.subtitle = join_names(&a.artists);
                view.subtitle_artists = a.artists.as_slice().into();
                view.cover_url = a.cover_url.clone();
                view.year = a.year;
                view.released = a.release_date.as_deref().and_then(|d| v::ReleaseDay::parse(d, a.year));
                view.release_type = Some(a.release_type);
                view.tracks = a.tracks.iter().map(|t| self.stream_row_auto(t)).collect();
                (view.release, view.have) = self.album_have(a);
                if let Some(r) = view.release {
                    if !self.is_guest() {
                        self.keep_released(r, a);
                    }
                    self.mark_elsewhere(r, &mut view.tracks);
                    view.library = self.library_have(r);
                }
                // The page's own rows: a song of it filed on another album
                // is had, but the counts never speak of rows it does not show.
                if !view.tracks.is_empty() {
                    let rows = &view.tracks;
                    view.have = v::AlbumHave {
                        // A temporary copy is had as little as a stream:
                        // the page counts files, not stand-ins.
                        local: rows.iter().filter(|t| t.has_local && !t.temporary).count() as u32,
                        in_library: rows.iter().filter(|t| t.in_library).count() as u32,
                        total: rows.len() as u32,
                        mine: view.have.mine,
                    };
                }
                view.liked = view
                    .release
                    .and_then(|r| self.lib.release_liked(r).ok())
                    .unwrap_or_else(|| !view.tracks.is_empty() && view.tracks.iter().all(|t| t.liked));
            }
            PageData::Playlist(p) => {
                view.title = p.name.clone();
                view.subtitle = p.owner.clone().unwrap_or_default();
                view.cover_url = p.cover_url.clone();
                view.tracks = p.tracks.iter().map(|t| self.stream_row_auto(t)).collect();
                view.playlist = self.lib.playlist_by_remote(&p.id).ok().flatten().map(|r| r.playlist_id);
                view.editable = p.editable;
            }
            PageData::Artist { artist: a, top_tracks } => {
                view.title = a.name.clone();
                view.cover_url = a.image_url.clone();
                view.tracks = top_tracks.iter().map(|t| self.stream_row_auto(t)).collect();
                view.albums = a.albums.iter().map(|al| self.album_card(al)).collect();
                view.artist = self.lib.artist_by_remote(&a.id).ok().flatten();
                if !self.is_guest()
                    && let (Some(id), Some(url)) = (view.artist, &a.image_url)
                {
                    let _ = self.lib.set_stream_artist_image(id, url);
                }
                view.liked = view.artist.is_some_and(|id| self.lib.is_liked(id).unwrap_or(false));
            }
        }
        view.total_duration = view.tracks.iter().filter_map(|t| t.duration).sum();
        view
    }

    /// A row with its library track looked up, falling back to read-only
    /// cross-release local recording matching for un-added album views.
    pub(crate) fn stream_row_auto(&self, t: &StreamTrack) -> v::StreamTrackRow {
        self.stream_row_auto_matched(t).0
    }

    /// Like [`Self::stream_row_auto`], also returning the matched local
    /// recording `TrackId` when `row.track` is `None` so callers such as
    /// `artist_popular_tracks` can deduplicate against already-shown local rows.
    pub(crate) fn stream_row_auto_matched(&self, t: &StreamTrack) -> (v::StreamTrackRow, Option<TrackId>) {
        let mut row = self.stream_row(t, self.library_track_of(t));
        let mut matched = None;
        if !row.has_local
            && let Ok(Some((id, album, twin_liked))) = self.lib.matching_local_recording(t)
        {
            matched = Some(id);
            row.has_local = true;
            row.temporary = false;
            row.liked = row.liked || twin_liked;
            if row.elsewhere.is_none() {
                row.elsewhere = album;
            }
        }
        (row, matched)
    }

    /// Binds newly created/matched library `TrackId`s onto any matching
    /// `StreamTrackRow`s currently shown in `ViewState` (`artist.popular_tracks`,
    /// `stream_page`, `search`, `home.discover`) so like / library / download
    /// indicators update live without navigating away.
    pub(crate) fn bind_stream_tracks_in_views(&mut self, pairs: &[(RemoteId, TrackId)]) {
        if pairs.is_empty() {
            return;
        }
        let lookup = |remote: &RemoteId| pairs.iter().find(|(r, _)| r == remote).map(|(_, id)| *id);
        let row_needs = |r: &v::StreamTrackRow| lookup(&r.remote).is_some_and(|id| r.track != Some(id));
        let any_needed = {
            let s = self.state.read();
            s.artist.as_ref().is_some_and(|a| {
                a.popular_tracks
                    .iter()
                    .any(|t| matches!(t, v::SearchTrack::Stream(r) if row_needs(r)))
            }) || s.stream_page.as_ref().is_some_and(|sp| sp.tracks.iter().any(row_needs))
                || s.home.discover.iter().any(row_needs)
                || s.search.streams.iter().any(|sec| sec.tracks.iter().any(row_needs))
                || s.search
                    .answer
                    .tracks
                    .iter()
                    .any(|t| matches!(t, v::SearchTrack::Stream(r) if row_needs(r)))
                || matches!(
                    s.search.answer.top.as_ref(),
                    Some(v::TopResult::Track(v::SearchTrack::Stream(r))) if row_needs(r)
                )
        };
        if !any_needed {
            return;
        }
        self.patch_stream_remotes_in_views(pairs);
    }

    /// Refreshes `track`, `liked`, `in_library`, and local flags for every
    /// visible `StreamTrackRow` matching `pairs` across open artist, stream,
    /// search, and home views.
    fn patch_stream_remotes_in_views(&mut self, pairs: &[(RemoteId, TrackId)]) {
        if pairs.is_empty() {
            return;
        }
        let mut meta: HashMap<TrackId, (bool, bool, bool, bool)> = HashMap::new();
        for &(_, id) in pairs {
            meta.entry(id).or_insert_with(|| {
                let row = self.lib.get_track_row(id).ok().flatten();
                let in_lib = self.lib.track_in_library(id).ok().flatten().unwrap_or(false);
                let liked = row.as_ref().is_some_and(|r| r.liked);
                let has_local = row.as_ref().is_some_and(|r| r.is_downloaded());
                let temporary = row.as_ref().is_some_and(|r| !r.recording_local && r.is_temporary());
                (liked, in_lib, has_local, temporary)
            });
        }
        let lookup = |remote: &RemoteId| pairs.iter().find(|(r, _)| r == remote).map(|(_, id)| *id);
        self.publish(|s| {
            let patch = |r: &mut v::StreamTrackRow| {
                if let Some(id) = lookup(&r.remote) {
                    r.track = Some(id);
                    if let Some(&(liked, in_lib, has_local, temporary)) = meta.get(&id) {
                        r.liked = liked;
                        r.in_library = in_lib;
                        if has_local {
                            r.has_local = true;
                            r.temporary = temporary;
                        }
                    }
                }
            };
            if let Some(a) = s.artist.as_mut() {
                for t in &mut a.popular_tracks {
                    if let v::SearchTrack::Stream(r) = t {
                        patch(r);
                    }
                }
            }
            if let Some(sp) = s.stream_page.as_mut() {
                sp.tracks.iter_mut().for_each(patch);
            }
            s.home.discover.iter_mut().for_each(patch);
            for sec in &mut s.search.streams {
                sec.tracks.iter_mut().for_each(patch);
            }
            for t in &mut s.search.answer.tracks {
                if let v::SearchTrack::Stream(r) = t {
                    patch(r);
                }
            }
            if let Some(v::TopResult::Track(v::SearchTrack::Stream(r))) = s.search.answer.top.as_mut() {
                patch(r);
            }
        });
    }

    pub(crate) fn stream_row(&self, t: &StreamTrack, track: Option<TrackId>) -> v::StreamTrackRow {
        stream_row_of(&self.lib, t, track)
    }

    /// How much of a service's album the library has: the one count its
    /// card, its page and the library card of the linked album all show
    /// ([`v::AlbumHave`]). Counted over the linked library album; the total
    /// is the larger of the service's track count (of the full album when
    /// it was fetched) and the library's.
    pub(crate) fn album_have(&self, a: &StreamAlbum) -> (Option<nikgob_core::model::ReleaseId>, v::AlbumHave) {
        album_have_of(&self.lib, a, self.album_theirs(a))
    }

    /// The service's track count of `a`: of the full album when it was
    /// fetched ([`Self::album_have`]).
    pub(crate) fn album_theirs(&self, a: &StreamAlbum) -> u32 {
        let full = self.streaming.pages.album(&a.id).unwrap_or(a);
        let listed = (!full.tracks.is_empty()).then_some(full.tracks.len() as u32);
        full.total_tracks.max(a.total_tracks).max(listed).unwrap_or(0)
    }

    /// Rows whose library track is on another album than `release` name it.
    fn mark_elsewhere(&self, release: nikgob_core::model::ReleaseId, rows: &mut [v::StreamTrackRow]) {
        for t in rows.iter_mut() {
            let Some(row) = t.track.and_then(|id| self.lib.get_track_row(id).ok().flatten()) else { continue };
            if let Some(other) = row.release_id.filter(|r| *r != release) {
                t.elsewhere = self.lib.get_release(other).ok().flatten().map(|r| r.title);
            }
        }
    }

    /// The linked library album's title and count, as its own page says.
    fn library_have(&self, release: nikgob_core::model::ReleaseId) -> Option<(String, v::AlbumHave)> {
        let r = self.lib.get_release(release).ok().flatten()?;
        let p = self.lib.release_progress(release).ok().flatten()?;
        Some((r.title, v::AlbumHave { local: p.local, in_library: p.in_library, total: p.total, mine: p.partial().then_some(p.wanted) }))
    }

    /// The linked library album learns the track count and cover.
    pub(crate) fn learn_album(&self, a: &StreamAlbum) {
        let listed = (!a.tracks.is_empty()).then_some(a.tracks.len() as u32);
        let _ = self
            .lib
            .learn_stream_album(&a.id, a.total_tracks.max(listed), a.cover_url.as_deref());
    }

    pub(crate) fn album_card(&self, a: &StreamAlbum) -> v::StreamAlbumCard {
        album_card_of(&self.lib, a, self.album_theirs(a))
    }

    pub(crate) fn artist_card(&self, a: &StreamArtist) -> v::StreamArtistCard {
        v::StreamArtistCard {
            remote: a.id.clone(),
            name: a.name.clone(),
            image_url: a.image_url.clone(),
            artist: self.lib.artist_by_remote(&a.id).ok().flatten(),
        }
    }

    pub(crate) fn playlist_card(&self, p: &StreamPlaylist) -> v::StreamPlaylistCard {
        let linked = self.lib.playlist_by_remote(&p.id).ok().flatten();
        v::StreamPlaylistCard {
            remote: p.id.clone(),
            name: p.name.clone(),
            owner: p.owner.clone(),
            cover_url: p.cover_url.clone(),
            total_tracks: p.total_tracks,
            editable: p.editable,
            playlist: linked.as_ref().map(|r| r.playlist_id),
            sync_mode: linked.map(|r| r.sync_mode),
        }
    }

    // ------------------------------------------------------------- play / like

    pub(crate) fn play_stream_tracks(&mut self, remotes: &[RemoteId], start: usize, origin: v::QueueOrigin) {
        let start_remote = remotes.get(start).cloned();
        let known: Vec<RemoteId> = remotes
            .iter()
            .filter(|r| self.streaming.known.contains_key(r))
            .cloned()
            .collect();
        let ids = self.seen_tracks(&known);
        if ids.is_empty() {
            self.toast_nothing_to_play();
            return;
        }
        let start = start_remote
            .and_then(|r| known.iter().position(|k| *k == r))
            .unwrap_or(0);
        self.user_switch(nikgob_core::model::EventOrigin::Manual);
        self.new_list(None);
        self.queue.set(&ids, start, origin);
        self.play_context = EventContext::Search;
        self.play_context_id = None;
        if let Some(e) = self.queue.current() {
            self.start(e);
        }
        self.after_stream_play();
    }

    /// `Command::PlaySearch`: a song of the search results (or a mixed
    /// artist popular-track list when `origin` is `QueueOrigin::Artist`).
    /// For search results, «Трек из поиска» ([`v::Prefs::search_play`]) says
    /// what follows it; for `QueueOrigin::Artist`, the full list always plays
    /// with `EventContext::Artist`. When offline, uncached stream tracks are
    /// filtered out without writing to SQLite.
    pub(crate) fn play_search(&mut self, picks: &[v::SearchPick], start: usize, origin: v::QueueOrigin) {
        let (mode, autoplay) = {
            let p = &self.state.read().prefs;
            (p.search_play, p.autoplay)
        };
        let offline = self.effective_offline();
        let is_artist = matches!(origin, v::QueueOrigin::Artist(_));
        let radio_single = !is_artist && mode == v::SearchPlay::Radio;
        let alone;
        let picks = if radio_single {
            alone = picks.get(start).cloned().into_iter().collect::<Vec<_>>();
            if !autoplay && let Some(pick) = alone.first() {
                if offline {
                    let ok = match pick {
                        v::SearchPick::Library(t) => self.track_playable_offline(*t),
                        v::SearchPick::Stream(r) => self
                            .lib
                            .track_by_remote(r)
                            .ok()
                            .flatten()
                            .is_some_and(|id| self.track_playable_offline(id)),
                    };
                    if !ok {
                        self.toast_err(nikgob_core::i18n::mobile_in(self.locale()).offline_cannot_play_toast, None);
                        return;
                    }
                }
                let seed = match pick {
                    v::SearchPick::Library(t) => v::RadioSeed::Track(*t),
                    v::SearchPick::Stream(r) => v::RadioSeed::Stream(r.clone()),
                };
                // The song's radio, its queue still named after the search.
                let before = self.queue.generation();
                self.start_radio_cmd(seed);
                if self.queue.generation() != before {
                    self.queue.origin = origin;
                    self.publish_player();
                }
                self.after_stream_play();
                return;
            }
            &alone[..]
        } else {
            picks
        };
        let start = if radio_single { 0 } else { start };
        let mut ids = Vec::with_capacity(picks.len());
        let mut start_at = None;
        for (i, p) in picks.iter().enumerate() {
            let id = match p {
                v::SearchPick::Library(t) => (!offline || self.track_playable_offline(*t)).then_some(*t),
                v::SearchPick::Stream(r) => {
                    if offline {
                        self.lib
                            .track_by_remote(r)
                            .ok()
                            .flatten()
                            .filter(|&id| self.track_playable_offline(id))
                    } else {
                        self.streaming
                            .known
                            .get(r)
                            .cloned()
                            .and_then(|t| self.upsert_streams(std::slice::from_ref(&t)).first().copied())
                    }
                }
            };
            if let Some(id) = id {
                if i == start {
                    start_at = Some(ids.len());
                }
                ids.push(id);
            }
        }
        if ids.is_empty() {
            if offline {
                self.toast_err(nikgob_core::i18n::mobile_in(self.locale()).offline_cannot_play_toast, None);
            } else {
                self.toast_nothing_to_play();
            }
            return;
        }
        if offline && start < picks.len() && start_at.is_none() {
            self.toast_info(nikgob_core::i18n::mobile_in(self.locale()).offline_skipped_toast, None);
        }
        let start_at = start_at.unwrap_or(0);
        let context_id = if is_artist {
            self.state
                .read()
                .artist
                .as_ref()
                .filter(|a| matches!(&origin, v::QueueOrigin::Artist(name) if a.card.name == *name))
                .map(|a| format!("artist:{}", a.card.id))
        } else {
            None
        };
        self.user_switch(nikgob_core::model::EventOrigin::Manual);
        self.new_list(None);
        self.queue.set(&ids, start_at, origin);
        self.play_context = if is_artist { EventContext::Artist } else { EventContext::Search };
        self.play_context_id = context_id;
        if let Some(e) = self.queue.current() {
            self.start(e);
        }
        self.after_stream_play();
    }

    /// Stream rows that just got their track rows show which one plays: the
    /// open page and the search sections are drawn again with them.
    fn after_stream_play(&mut self) {
        self.refresh_stream_page();
        self.streaming.search.forget_links();
        self.rebuild_sections();
    }

    /// «Радио по альбому» (`album`) or «Радио по плейлисту» of a service's
    /// list: once its tracks are here.
    pub(crate) fn stream_list_radio(&mut self, id: RemoteId, album: bool) {
        self.with_page((if album { Kind::Album } else { Kind::Playlist }, id), Then::Radio);
    }

    pub(crate) fn with_album(&mut self, id: RemoteId, then: Then) {
        self.with_page((Kind::Album, id), then);
    }

    /// Play or queue the artist's top tracks, falling back to the newest
    /// release when the service lists no playable top tracks.
    pub(crate) fn with_artist(&mut self, id: RemoteId, then: Then) {
        self.with_page((Kind::Artist, id), then);
    }

    pub(crate) fn with_playlist(&mut self, id: RemoteId, then: Then) {
        self.with_page((Kind::Playlist, id), then);
    }

    /// Plays / likes a page: kept (fresh) → at once, else fetched (or the
    /// fetch already running is joined).
    fn with_page(&mut self, key: Key, then: Then) {
        let ttl = self.page_ttl(key.0);
        if let Some(data) = self.streaming.pages.fresh(&key, ttl).cloned() {
            self.fetched(then, Ok(data));
            return;
        }
        let Some(svc) = self.service(key.1.service) else {
            self.toast_err(self.off_text(key.1.service), None);
            return;
        };
        self.fetch_page(key, Waiter::Then(then), svc);
    }

    pub(crate) fn fetched(&mut self, then: Then, result: Result<PageData, StreamError>) {
        let data = match result {
            Ok(d) => d,
            Err(e) => {
                log::warn!("fetching for play/like: {e}");
                let loc = self.locale();
                let msg = nikgob_core::i18n::ErrorStrings::failed_with_in(loc, &error_text_in(&e, loc));
                self.toast_err(msg, None);
                return;
            }
        };
        if let (Then::Follow, PageData::Playlist(p)) = (&then, &data) {
            self.follow_playlist(p);
            return;
        }
        let (tracks, name, origin, ctx, album, playlist) = match data {
            PageData::Album(a) => (
                a.tracks,
                a.title.clone(),
                v::QueueOrigin::Album(a.title),
                EventContext::Album,
                Some(a.id),
                None,
            ),
            PageData::Playlist(p) => (
                p.tracks,
                p.name.clone(),
                v::QueueOrigin::Playlist(p.name),
                EventContext::Playlist,
                None,
                Some(p.id),
            ),
            PageData::Artist { artist, top_tracks } => {
                if !matches!(then, Then::Play { .. } | Then::Next | Then::Enqueue) {
                    return;
                }
                if top_tracks.iter().any(|t| t.playable) {
                    (
                        top_tracks,
                        artist.name.clone(),
                        v::QueueOrigin::Artist(artist.name),
                        EventContext::Artist,
                        None,
                        None,
                    )
                } else if let Some(album) = newest_release(&artist) {
                    self.with_album(album, then);
                    return;
                } else {
                    self.toast_nothing_to_play();
                    return;
                }
            }
        };
        let playable: Vec<StreamTrack> = tracks.into_iter().filter(|t| t.playable).collect();
        match then {
            // As the library album's next / queue / «В плейлист…» do.
            Then::Next => {
                let ids = self.upsert_streams(&playable);
                if ids.is_empty() {
                    return;
                }
                self.queue.play_next(&ids);
                self.preload_next();
                self.publish_player();
                let msg = nikgob_core::i18n::PlayerStrings::next_up_quoted_in(self.locale(), &name);
                self.toast_ok(msg, None);
                self.after_stream_play();
            }
            Then::Enqueue => {
                let ids = self.upsert_streams(&playable);
                self.command(Command::Enqueue(ids));
                self.after_stream_play();
            }
            Then::AddToPlaylist(pid) => {
                let ids = self.upsert_streams(&playable);
                if !ids.is_empty() {
                    self.command(Command::AddToPlaylist(pid, ids));
                }
            }
            Then::Radio => {
                let ids = self.upsert_streams(&playable);
                self.start_list_radio(&ids, &playable, album.is_some(), &name);
            }
            Then::Play { start, shuffle } => {
                let ids = self.upsert_streams(&playable);
                let start = start
                    .and_then(|r| playable.iter().position(|t| t.id == r))
                    .and_then(|i| ids.get(i).copied());
                // The album or playlist of the library the page is, if any.
                let context_id = match (&album, &playlist) {
                    (Some(a), _) => self.lib.release_by_remote(a).ok().flatten().map(|r| format!("release:{r}")),
                    (_, Some(p)) => self.lib.playlist_by_remote(p).ok().flatten().map(|l| format!("playlist:{}", l.playlist_id)),
                    _ => None,
                };
                // Top tracks follow the service's order like a ready playlist.
                let kind = if album.is_some() { v::ListKind::Album } else { v::ListKind::ReadyPlaylist };
                self.play_list(ids, start, shuffle, kind, origin, ctx, context_id);
                self.after_stream_play();
            }
            Then::Download => {
                let ids = self.upsert_streams(&playable);
                let release = album
                    .and_then(|a| self.lib.release_by_remote(&a).ok().flatten())
                    .or_else(|| {
                        ids.first()
                            .and_then(|t| self.lib.get_track(*t).ok().flatten())
                            .and_then(|t| t.release_id)
                    });
                match release {
                    Some(r) => self.download_whole_release(r),
                    None => self.toast_err(nikgob_core::i18n::errors_in(self.locale()).album_download_failed, None),
                }
            }
            Then::Follow => {}
            Then::Like(on) => {
                let ids = self.upsert_streams(&playable);
                let release = album
                    .and_then(|a| self.lib.release_by_remote(&a).ok().flatten())
                    .or_else(|| {
                        ids.first()
                            .and_then(|t| self.lib.get_track(*t).ok().flatten())
                            .and_then(|t| t.release_id)
                    });
                match release {
                    Some(r) => self.command(Command::Like(LikeTarget::Release(r), on)),
                    None => self.toast_err(nikgob_core::i18n::errors_in(self.locale()).album_like_failed, None),
                }
                self.refresh_stream_page();
            }
        }
    }

    /// `Command::FollowStreamPlaylist`: a library playlist that follows
    /// `p` (the default sync mode; someone else's playlist is only
    /// followed), its tracks in the library (waiting in «Хочу скачать» like
    /// an imported playlist's).
    fn follow_playlist(&mut self, p: &StreamPlaylist) {
        let loc = self.locale();
        let open = |id| v::Link::Route(v::Route::Playlist(id));
        let open_label = nikgob_core::i18n::common_in(loc).open;
        if let Some(link) = self.lib.playlist_by_remote(&p.id).ok().flatten()
            && self.lib.get_playlist(link.playlist_id).ok().flatten().is_some()
        {
            let text = nikgob_core::i18n::activity::fmt_playlist_already_in_library_in(loc, &p.name);
            self.toast_open(v::ToastKind::Info, text, open_label, open(link.playlist_id));
            return;
        }
        let what = nikgob_core::i18n::activity_in(loc).playlist_err;
        let Some(created) = self.log_err(what, self.lib.create_playlist(&p.name)) else { return };
        let pid = created.id;
        let ids = self.upsert_streams(&p.tracks);
        let _ = self.log_err(what, self.lib.playlist_add_many(pid, &ids));
        self.wish_for_likes(&ids, nikgob_core::model::WishlistOrigin::Import);
        // A catalogue (Deezer) is not synced with: its playlist is a
        // snapshot.
        let catalogue = self.service(p.id.service).is_none_or(|s| s.catalogue_only());
        let mode = match self.state.read().prefs.playlist_sync_default {
            _ if catalogue => nikgob_core::streaming::PlaylistSyncMode::Once,
            nikgob_core::streaming::PlaylistSyncMode::TwoWay if !p.editable => {
                nikgob_core::streaming::PlaylistSyncMode::Follow
            }
            m => m,
        };
        let base: Vec<String> = p.tracks.iter().map(|t| t.id.id.clone()).collect();
        let synced = self.sync_stamp(pid);
        let _ = self.log_err(
            what,
            self.lib.put_playlist_remote(&nikgob_library::PlaylistRemote {
                playlist_id: pid,
                remote: p.id.clone(),
                sync_mode: mode,
                remote_version: super::sync::version_of(p),
                synced_at: Some(synced),
                base_json: serde_json::to_string(&base).ok(),
            }),
        );
        self.load_library();
        self.publish_wishlist();
        self.refresh_stream_page();
        let text = nikgob_core::i18n::activity::fmt_playlist_in_library_in(loc, &p.name);
        self.toast_open(v::ToastKind::Success, text, open_label, open(pid));
    }

    /// «В библиотеку» of a song of a service: its track is made, then put
    /// into the library ([`Command::TrackInLibrary`]: no like, nothing
    /// downloads).
    pub(crate) fn stream_in_library(&mut self, remote: &RemoteId, on: bool) {
        let Some(t) = self.streaming.known.get(remote).cloned() else {
            self.api_skip(format!("{remote} is not known: find it again"));
            self.toast_err(nikgob_core::i18n::errors_in(self.locale()).stream_track_stale, None);
            return;
        };
        let Some(id) = self.upsert_streams(std::slice::from_ref(&t)).first().copied() else {
            return;
        };
        self.command(Command::TrackInLibrary { track: id, on });
        self.patch_stream_remotes_in_views(&[(remote.clone(), id)]);
        self.refresh_stream_page();
        // A library track is a library hit now: the sections merge again.
        self.streaming.search.forget_links();
        self.rebuild_sections();
    }

    pub(crate) fn like_stream(&mut self, remote: &RemoteId, on: bool) {
        let Some(t) = self.streaming.known.get(remote).cloned() else {
            self.api_skip(format!("{remote} is not known: find it again"));
            self.toast_err(nikgob_core::i18n::errors_in(self.locale()).stream_track_stale, None);
            return;
        };
        let Some(id) = self.upsert_streams(std::slice::from_ref(&t)).first().copied() else {
            return;
        };
        self.command(Command::Like(LikeTarget::Track(id), on));
        self.patch_stream_remotes_in_views(&[(remote.clone(), id)]);
        // A liked Deezer track learns its ISRC (search hits and album
        // tracks come without): one request for the track alone.
        if on
            && t.isrc.is_none()
            && remote.service == Service::Deezer
            && let Some(dz) = self.service(Service::Deezer)
        {
            let rid = remote.id.clone();
            self.streaming.spawn(async move {
                match dz.track(&rid).await {
                    Ok(full) => Msg::IsrcFilled(id, Box::new(full)),
                    Err(e) => {
                        log::info!("deezer: no ISRC for {rid}: {e}");
                        Msg::IsrcFilled(id, Box::new(StreamTrack::new(RemoteId::new(Service::Deezer, rid), "")))
                    }
                }
            });
        }
        self.refresh_stream_page();
        // A liked track is a library hit now: the sections merge again.
        self.streaming.search.forget_links();
        self.rebuild_sections();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::Internal;
    use nikgob_core::model::{Codec, Source, SourceKind};
    use nikgob_core::streaming::FakeService;
    use std::sync::Arc;

    fn artist_worker() -> (Worker, Arc<FakeService>, crossbeam_channel::Receiver<Internal>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let yt = Arc::new(FakeService::youtube());
        let (tx, rx) = crossbeam_channel::unbounded();
        let worker = Worker::new(
            crate::RuntimeConfig {
                library: nikgob_library::Library::open_in_memory().unwrap(),
                streams: vec![yt.clone()],
                library_dir: dir.path().to_path_buf(),
                prefs: v::Prefs::default(),
                prefs_path: None,
                settings_path: None,
                import: None,
            },
            Box::new(crate::NullPlayback),
            Arc::new(parking_lot::RwLock::new(v::ViewState::default())),
            Arc::new(|| {}),
            tx,
        );
        (worker, yt, rx, dir)
    }

    fn finish_page(worker: &mut Worker, rx: &crossbeam_channel::Receiver<Internal>) {
        let Internal::Stream(Msg::Loaded { key, result }) = rx.recv_timeout(Duration::from_secs(5)).unwrap() else {
            panic!("expected a page");
        };
        worker.loaded(key, result);
    }

    #[test]
    fn artist_page_shows_and_learns_top_tracks_and_refreshes_cached_rows() {
        let (mut worker, yt, rx, _dir) = artist_worker();
        let page = v::StreamPage::Artist(RemoteId::new(Service::Youtube, "yt-art-daft"));
        worker.load_stream(page.clone());
        finish_page(&mut worker, &rx);
        let view = worker.state.read().stream_page.clone().unwrap();
        let Some(PageData::Artist { top_tracks, .. }) = worker.streaming.pages.get(&key_of(&page)) else {
            panic!("expected the cached artist");
        };
        assert!(!view.albums.is_empty());
        assert!(!top_tracks.is_empty());
        assert_eq!(view.tracks.len(), top_tracks.len());
        for (row, t) in view.tracks.iter().zip(top_tracks) {
            assert_eq!(row.remote, t.id);
            assert_eq!(worker.streaming.known.get(&t.id), Some(t));
            assert!(row.track.is_none() && !row.liked && !row.has_local && !row.in_library);
        }

        let track = worker.lib.upsert_stream_track(&top_tracks[0]).unwrap();
        worker.lib.like(track).unwrap();
        worker.lib.add_source(&Source::new(track, SourceKind::LocalFile, "song.opus", Codec::Opus)).unwrap();
        worker.streaming.known = Default::default();
        worker.load_stream(page);
        let view = worker.state.read().stream_page.clone().unwrap();
        let row = &view.tracks[0];
        assert!(!view.loading && view.error.is_none());
        assert_eq!(row.track, Some(track));
        assert!(row.liked && row.has_local && row.in_library);
        assert!(worker.streaming.known.contains_key(&row.remote));
        assert_eq!(yt.calls("artist"), 1);
        assert_eq!(yt.calls("artist_top"), 1);
    }

    #[test]
    fn top_tracks_are_optional_and_requested_only_for_a_found_artist() {
        let (mut worker, yt, rx, _dir) = artist_worker();
        worker.load_stream(v::StreamPage::Artist(RemoteId::new(Service::Youtube, "missing")));
        finish_page(&mut worker, &rx);
        assert!(worker.state.read().stream_page.as_ref().unwrap().error.is_some());
        assert_eq!(yt.calls("artist_top"), 0);

        yt.rate_limit_next("artist_top", 1, None);
        worker.load_stream(v::StreamPage::Artist(RemoteId::new(Service::Youtube, "yt-art-daft")));
        finish_page(&mut worker, &rx);
        let view = worker.state.read().stream_page.clone().unwrap();
        assert!(!view.loading && view.error.is_none());
        assert!(!view.albums.is_empty() && view.tracks.is_empty());
        assert_eq!(yt.calls("artist_top"), 1);
    }

    #[test]
    fn an_artist_without_releases_queues_only_playable_top_tracks() {
        let (mut worker, _yt, _rx, _dir) = artist_worker();
        let id = RemoteId::new(Service::Youtube, "artist");
        let track = StreamTrack::new(RemoteId::new(Service::Youtube, "song"), "Song");
        let mut blocked = StreamTrack::new(RemoteId::new(Service::Youtube, "blocked"), "Blocked");
        blocked.playable = false;
        worker.remember(&PageData::Artist {
            artist: StreamArtist { id: id.clone(), name: "Artist".into(), image_url: None, albums: Vec::new() },
            top_tracks: vec![blocked, track.clone()],
        });
        worker.with_artist(id, Then::Enqueue);
        assert_eq!(worker.queue.len(), 1);
        assert_eq!(worker.queue.current().unwrap().track, worker.library_track_of(&track).unwrap());
    }

    fn album(id: &str) -> PageData {
        PageData::Album(StreamAlbum {
            id: RemoteId::new(Service::Deezer, id),
            title: format!("album {id}"),
            artists: Vec::new(),
            year: None,
            release_date: None,
            release_type: Default::default(),
            cover_url: Some(format!("https://cdn-images.dzcdn.net/images/cover/{id}/1000x1000-000000-80-0-0.jpg")),
            total_tracks: Some(1),
            tracks: Vec::new(),
        })
    }

    #[test]
    fn a_refresh_says_it_looks_only_when_its_album_is_not_being_fetched() {
        let album = RemoteId::new(Service::Deezer, "1");
        let mut inflight: HashMap<Key, ()> = HashMap::new();
        assert!(!album_fetching(&inflight, &album));
        // Another album, or this one as a playlist: not this fetch.
        inflight.insert((Kind::Album, RemoteId::new(Service::Deezer, "2")), ());
        inflight.insert((Kind::Playlist, album.clone()), ());
        assert!(!album_fetching(&inflight, &album));
        inflight.insert((Kind::Album, album.clone()), ());
        assert!(album_fetching(&inflight, &album));
    }

    /// «Обновить обложку» marks the album stale: the next open fetches it
    /// again. It must not count back from the clock — a machine up for less
    /// than a year has no instant that far behind `Instant::now()`.
    #[test]
    fn a_stale_album_is_fetched_again() {
        let mut pages = PageCache::default();
        let id = RemoteId::new(Service::Deezer, "1");
        let key = (Kind::Album, id.clone());
        pages.put(album("1"));
        assert!(pages.fresh(&key, Duration::from_secs(3600)).is_some());
        pages.stale_album(&id);
        assert!(pages.fresh(&key, Duration::from_secs(3600)).is_none(), "stale: fetched again");
        // Still shown while it is fetched again.
        assert!(pages.album(&id).is_some());
        // Fetched again: fresh once more.
        pages.put(album("1"));
        assert!(pages.fresh(&key, Duration::from_secs(3600)).is_some());
    }

    /// A stale page is the first one dropped when the cache is full.
    #[test]
    fn a_stale_page_is_dropped_before_a_fresh_one() {
        let mut pages = PageCache::default();
        for i in 0..PAGES_MAX {
            pages.put(album(&i.to_string()));
        }
        let stale = RemoteId::new(Service::Deezer, "0");
        pages.stale_album(&stale);
        pages.put(album("new"));
        assert!(pages.album(&stale).is_none(), "the stale page went");
        assert!(pages.album(&RemoteId::new(Service::Deezer, "1")).is_some());
    }

    #[test]
    fn play_search_artist_origin_plays_full_list_under_radio_mode_and_filters_offline() {
        use nikgob_core::model::{Artist, ArtistCredit, Track};
        let (mut worker, _yt, _rx, _dir) = artist_worker();
        let artist = worker.lib.upsert_artist(&Artist::new("Kai Angel")).unwrap();
        let credit = ArtistCredit::single(&artist.name, Some(artist.id));
        let mut t = Track::new("Local Track", credit);
        t.duration_ms = Some(180_000);
        let local_id = worker.lib.upsert_track(&t).unwrap().id;
        worker
            .lib
            .add_source(&Source::new(local_id, SourceKind::LocalFile, "local.opus", Codec::Opus))
            .unwrap();
        // Create the file on disk so `track_playable_offline` returns true.
        std::fs::write(worker.res.path("local.opus"), b"ogg").unwrap();

        let s1 = StreamTrack::new(RemoteId::new(Service::Youtube, "art-s1"), "Stream 1");
        let s2 = StreamTrack::new(RemoteId::new(Service::Youtube, "art-s2"), "Stream 2");
        worker.streaming.learn(&[s1.clone(), s2.clone()]);

        let tracks = worker.ranked_artist_tracks(artist.id);
        let releases = worker.lib.releases_of_artist(artist.id).unwrap();
        let loc = worker.locale();
        worker.state.write().artist = Some(worker.res.artist_detail_in(&artist, &tracks, &releases, false, loc));

        // Even under SearchPlay::Radio, QueueOrigin::Artist plays the full list with EventContext::Artist.
        {
            let mut st = worker.state.write();
            st.prefs.search_play = v::SearchPlay::Radio;
            st.prefs.autoplay = false;
        }
        let picks = vec![
            v::SearchPick::Library(local_id),
            v::SearchPick::Stream(s1.id.clone()),
            v::SearchPick::Stream(s2.id.clone()),
        ];
        worker.play_search(&picks, 1, v::QueueOrigin::Artist("Kai Angel".into()));
        assert_eq!(worker.queue.len(), 3, "artist origin must queue the entire popular list");
        assert_eq!(worker.play_context, EventContext::Artist);
        assert_eq!(worker.play_context_id.as_deref(), Some(format!("artist:{}", artist.id)).as_deref());

        // Search origin under SearchPlay::Radio (with autoplay) still queues a single seed track.
        worker.state.write().prefs.autoplay = true;
        worker.play_search(&picks, 0, v::QueueOrigin::Search { service: None });
        assert_eq!(worker.queue.len(), 1);
        assert_eq!(worker.play_context, EventContext::Search);

        // Offline mode filters out uncached streams without mutating SQLite.
        let s3 = StreamTrack::new(RemoteId::new(Service::Youtube, "art-offline-only"), "Uncached");
        worker.streaming.learn(std::slice::from_ref(&s3));
        worker.state.write().prefs.offline_mode = true;
        let offline_picks = vec![
            v::SearchPick::Stream(s3.id.clone()),
            v::SearchPick::Library(local_id),
        ];
        worker.play_search(&offline_picks, 0, v::QueueOrigin::Artist("Kai Angel".into()));
        assert_eq!(worker.queue.len(), 1);
        assert_eq!(worker.queue.current().unwrap().track, local_id);
        assert_eq!(
            worker.lib.track_by_remote(&s3.id).unwrap(),
            None,
            "offline play_search must not write uncached stream tracks to SQLite"
        );
    }

    #[test]
    fn artist_popular_tracks_update_live_on_like_library_and_download_upsert() {
        use nikgob_core::model::Artist;
        let (mut worker, _yt, _rx, _dir) = artist_worker();
        let artist = worker.lib.upsert_artist(&Artist::new("Live Artist")).unwrap();
        let s_like = StreamTrack::new(RemoteId::new(Service::Youtube, "live-like"), "Like Me");
        let s_lib = StreamTrack::new(RemoteId::new(Service::Youtube, "live-lib"), "Add Me");
        let s_dl = StreamTrack::new(RemoteId::new(Service::Youtube, "live-dl"), "Download Me");
        worker.streaming.learn(&[s_like.clone(), s_lib.clone(), s_dl.clone()]);

        let loc = worker.locale();
        let mut page = worker.res.artist_detail_in(&artist, &[], &[], false, loc);
        page.popular_tracks = vec![
            v::SearchTrack::Stream(worker.stream_row(&s_like, None)),
            v::SearchTrack::Stream(worker.stream_row(&s_lib, None)),
            v::SearchTrack::Stream(worker.stream_row(&s_dl, None)),
        ];
        worker.state.write().artist = Some(page);

        worker.like_stream(&s_like.id, true);
        worker.stream_in_library(&s_lib.id, true);
        let dl_ids = worker.upsert_streams(std::slice::from_ref(&s_dl));

        let st = worker.state.read();
        let rows = &st.artist.as_ref().unwrap().popular_tracks;
        let v::SearchTrack::Stream(r_like) = &rows[0] else { panic!("expected stream row") };
        assert!(r_like.track.is_some() && r_like.liked && r_like.in_library);
        let v::SearchTrack::Stream(r_lib) = &rows[1] else { panic!("expected stream row") };
        assert!(r_lib.track.is_some() && !r_lib.liked && r_lib.in_library);
        let v::SearchTrack::Stream(r_dl) = &rows[2] else { panic!("expected stream row") };
        assert_eq!(r_dl.track, Some(dl_ids[0]));
    }

    #[test]
    fn retarget_merged_tracks_updates_queue_and_active_playing_entry() {
        use nikgob_core::model::{ArtistCredit, Track};
        let (mut worker, _yt, _rx, _dir) = artist_worker();
        let credit = ArtistCredit::single("Artist", None);
        let from = worker.lib.upsert_track(&Track::new("Dup", credit.clone())).unwrap().id;
        let into = worker.lib.upsert_track(&Track::new("Canon", credit)).unwrap().id;
        worker.queue.set(&[from], 0, v::QueueOrigin::Library);
        worker.playing = worker.queue.current();
        assert!(worker.retarget_merged_tracks(&[(from, into)]));
        assert_eq!(worker.queue.current().unwrap().track, into);
        assert_eq!(worker.playing.unwrap().track, into);
    }

    #[test]
    fn with_artist_plays_top_tracks_before_falling_back_to_newest_release() {
        let (mut worker, _yt, _rx, _dir) = artist_worker();
        let id = RemoteId::new(Service::Youtube, "art-both");
        let top = StreamTrack::new(RemoteId::new(Service::Youtube, "top-song"), "Top Song");
        let album = StreamAlbum {
            id: RemoteId::new(Service::Youtube, "alb-1"),
            title: "Newest Album".into(),
            artists: Vec::new(),
            year: Some(2026),
            release_date: None,
            release_type: Default::default(),
            cover_url: None,
            total_tracks: Some(1),
            tracks: Vec::new(),
        };
        worker.remember(&PageData::Artist {
            artist: StreamArtist { id: id.clone(), name: "Both Artist".into(), image_url: None, albums: vec![album] },
            top_tracks: vec![top.clone()],
        });
        worker.with_artist(id, Then::Play { start: None, shuffle: false });
        assert_eq!(worker.queue.len(), 1);
        assert_eq!(worker.queue.current().unwrap().track, worker.library_track_of(&top).unwrap());
        assert_eq!(worker.play_context, EventContext::Artist);
        assert_eq!(worker.queue.origin, v::QueueOrigin::Artist("Both Artist".into()));
    }
}
