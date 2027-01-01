use super::*;

use nikgob_core::model::{EventType, LikeTarget, PlaylistId};
use nikgob_library::{Sort, TrackSortKey};
use nikgob_view::LIKED_PLAYLIST;

impl Worker {
    // ---------------------------------------------------------------- loads

    /// The library's playlists and the albums liked as a whole among them
    /// ([`nikgob_view::LibraryView::liked_albums`]), both latest first,
    /// «Любимые» staying first; under «только скачанное» the albums with a
    /// file.
    fn shelf(&mut self) -> (Vec<nikgob_view::PlaylistCard>, Vec<(usize, nikgob_view::ReleaseCard)>) {
        let only_local = self.effective_offline() || self.state.read().prefs.library_only_downloaded;
        let mut errors = Vec::new();
        let loc = self.locale();
        let shelf = library_load::shelf(&self.lib, &mut self.res, only_local, loc, &mut errors);
        for what in errors {
            self.toast_err(nikgob_core::i18n::ErrorStrings::error_with_in(loc, &what), None);
        }
        shelf
    }

    /// The library filter on «Треки»: what the library search finds,
    /// without the stream when «только скачанное» is on.
    pub(crate) fn filter_tracks(&mut self, q: &str) {
        let q = q.trim();
        if q.is_empty() {
            let mut old = None;
            self.publish(|s| old = s.library.track_hits.take());
            if let Some(old) = old {
                self.drop_off_loop(old);
            }
            return;
        }
        let only_local = self.effective_offline() || self.state.read().prefs.library_only_downloaded;
        let rows: Vec<_> = self
            .log_err(nikgob_core::i18n::LibOp::TrackFilter.label_in(self.locale()), self.lib.search(q, 500))
            .map(|r| r.tracks)
            .unwrap_or_default()
            .into_iter()
            .filter(|t| t.is_downloaded() || !only_local)
            .collect();
        let q = q.to_owned();
        let loc = self.locale();
        let hits = rows.iter().map(|t| self.res.track_in(t, loc)).collect();
        let mut old = None;
        self.publish(|s| {
            old = std::mem::replace(&mut s.library.track_hits, Some((q, hits)));
        });
        if let Some(old) = old {
            self.drop_off_loop(old);
        }
    }

    pub(crate) fn load_tracks(&mut self, offset: usize, limit: usize, sort: nikgob_view::TrackSort) {
        let key = match sort {
            nikgob_view::TrackSort::Artist => Sort::asc(TrackSortKey::Artist),
            nikgob_view::TrackSort::Title => Sort::asc(TrackSortKey::Title),
            nikgob_view::TrackSort::Album => Sort::asc(TrackSortKey::Album),
            nikgob_view::TrackSort::Added => Sort::desc(TrackSortKey::Added),
            nikgob_view::TrackSort::Duration => Sort::asc(TrackSortKey::Duration),
        };
        // A library load on its way leaves these rows be.
        self.library_load.tracks_asked += 1;
        let filter = track_filter(self.effective_offline() || self.state.read().prefs.library_only_downloaded);
        let rows = self
            .log_err(nikgob_core::i18n::LibOp::Tracks.label_in(self.locale()), self.lib.tracks_filtered(offset as u32, limit as u32, key, filter))
            .unwrap_or_default();
        let loc = self.locale();
        let rows = rows.iter().map(|r| self.res.track_in(r, loc)).collect();
        let mut old = Vec::new();
        self.publish(|s| {
            s.library.tracks_offset = offset;
            old = std::mem::replace(&mut s.library.tracks, rows);
            s.library.track_sort = sort;
        });
        if !old.is_empty() {
            self.drop_off_loop(old);
        }
    }

    pub(crate) fn load_release(&mut self, id: nikgob_core::model::ReleaseId) {
        self.mesh.detail_seq = self.mesh.detail_seq.wrapping_add(1);
        let Some(release) = self.lib.get_release(id).ok().flatten() else {
            return;
        };
        // Its songs outside the library too: the ones a service knows it
        // has and nothing here plays from a file (▶ stream, ↓ download).
        // A line per place the album counts: a hole where none has a row.
        let Some(listing) = self.lib.release_listing(id).ok().flatten() else {
            return;
        };
        let liked = self.lib.release_liked(id).unwrap_or(false);
        let rules = self.album_rules();
        let loc = self.locale();
        let mut detail = self.res.release_detail_in(&release, &listing, liked, rules, loc);
        detail.added_whole = self.lib.release_choice(id).is_ok_and(|(whole, _)| whole);
        detail.released = self
            .kept_released(release.id)
            .as_deref()
            .and_then(|d| nikgob_view::ReleaseDay::parse(d, release.year));
        detail.label = None;
        let local_tracks: Vec<TrackId> = detail.tracks.iter().filter(|t| t.has_local).map(|t| t.id).collect();
        let mut old = None;
        self.publish(|s| {
            old = std::mem::replace(&mut s.release, Some(detail));
        });
        if let Some(old) = old {
            self.drop_off_loop(old);
        }
        if !local_tracks.is_empty() {
            self.load_release_facts(id, release.year, local_tracks);
        }
        if !self.effective_offline() {
            self.complete_tracklist(id);
        }
    }

    /// Reads release date and record label from the first readable local track
    /// file off the main worker thread, patching the open release page if it is
    /// still shown.
    fn load_release_facts(
        &mut self,
        id: nikgob_core::model::ReleaseId,
        release_year: Option<i32>,
        local_tracks: Vec<TrackId>,
    ) {
        self.release_facts_seq = self.release_facts_seq.wrapping_add(1);
        let seq = self.release_facts_seq;
        let (lib, res, later) = (self.lib.clone(), self.res.fork(), self.later_tx.clone());
        let work = move || {
            let tags = local_tracks.into_iter().find_map(|tid| {
                let src = lib.active_source(tid).ok().flatten().filter(|s| s.kind.is_local())?;
                res.facts().tags(&res.path(&src.locator))
            });
            let label = tags
                .as_ref()
                .and_then(|t| t.label.as_deref())
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_owned);
            let released = tags
                .as_ref()
                .and_then(|t| t.date.as_deref())
                .and_then(|d| nikgob_view::ReleaseDay::parse(d, release_year));
            if released.is_none() && label.is_none() {
                return;
            }
            let _ = later.send(Later::new("release facts", move |w| {
                if w.release_facts_seq != seq {
                    return;
                }
                let changed = w.state.read().release.as_ref().is_some_and(|r| {
                    r.card.id == id
                        && ((released.is_some() && r.released != released)
                            || (label.is_some() && r.label != label))
                });
                if !changed {
                    return;
                }
                w.publish(|s| {
                    if let Some(r) = s.release.as_mut().filter(|r| r.card.id == id) {
                        if let Some(d) = released {
                            r.released = Some(d);
                        }
                        if let Some(l) = label {
                            r.label = Some(l);
                        }
                    }
                });
            }));
        };
        if let Some(svc) = &self.import {
            svc.spawn_blocking(work);
        } else {
            let _ = std::thread::Builder::new().name("nikgob-release-facts".into()).spawn(work);
        }
    }

    pub(crate) fn load_artist(&mut self, id: nikgob_core::model::ArtistId) {
        self.mesh.detail_seq = self.mesh.detail_seq.wrapping_add(1);
        let Some(artist) = self.lib.get_artist(id).ok().flatten() else {
            return;
        };
        let releases = self.lib.releases_of_artist(id).unwrap_or_default();
        let tracks = self.ranked_artist_tracks(id);
        let top = &tracks[..tracks.len().min(5)];
        let liked = self.lib.is_liked(id).unwrap_or(false);
        let loc = self.locale();
        let detail = self.res.artist_detail_in(&artist, top, &releases, liked, loc);
        let mut old = None;
        self.publish(|s| {
            old = std::mem::replace(&mut s.artist, Some(detail));
        });
        if let Some(old) = old {
            self.drop_off_loop(old);
        }
        self.kick_photos(Some(id));
        // The discography loader also serves cached results offline.
        self.load_discography(id, false);
    }

    /// Plays an artist's tracks (`Command::PlayArtist`), including unified
    /// streaming popular tracks when the artist page is open with stream rows
    /// and the player is online without the downloaded-only filter.
    pub(crate) fn play_artist(&mut self, id: nikgob_core::model::ArtistId, shuffle: bool) {
        let rows = self
            .log_err(
                nikgob_core::i18n::LibOp::Artist.label_in(self.locale()),
                self.lib.tracks_of_artist(id, 0, 500),
            )
            .unwrap_or_default();
        let origin = self
            .lib
            .get_artist(id)
            .ok()
            .flatten()
            .map_or(nikgob_view::QueueOrigin::None, |a| nikgob_view::QueueOrigin::Artist(a.name));
        let local_ids = self.playable(&rows, None);
        let mut ids = Vec::new();
        let mut seen = std::collections::HashSet::new();
        if !self.effective_offline() && !self.library_only_downloaded() {
            let popular: Option<Vec<nikgob_view::SearchPick>> = self
                .state
                .read()
                .artist
                .as_ref()
                .filter(|a| {
                    a.card.id == id
                        && a.popular_tracks
                            .iter()
                            .any(|t| matches!(t, nikgob_view::SearchTrack::Stream(_)))
                })
                .map(|a| a.popular_tracks.iter().map(nikgob_view::SearchTrack::pick).collect());
            if let Some(picks) = popular {
                for pick in picks {
                    let tid = match pick {
                        nikgob_view::SearchPick::Library(t) => Some(t),
                        nikgob_view::SearchPick::Stream(r) => self
                            .streaming
                            .known
                            .get(&r)
                            .cloned()
                            .and_then(|t| self.upsert_streams(std::slice::from_ref(&t)).first().copied()),
                    };
                    if let Some(t) = tid
                        && seen.insert(t)
                    {
                        ids.push(t);
                    }
                }
            }
        }
        for t in local_ids {
            if seen.insert(t) {
                ids.push(t);
            }
        }
        self.play_list(
            ids,
            None,
            shuffle,
            nikgob_view::ListKind::Mix,
            origin,
            EventContext::Artist,
            Some(format!("artist:{id}")),
        );
    }

    /// Retargets active playback (`self.playing`), queue entries, lyrics caches,
    /// and stream failure state after live track merges `(from, into)`.
    pub(crate) fn retarget_merged_tracks(&mut self, merged: &[(TrackId, TrackId)]) -> bool {
        if merged.is_empty() {
            return false;
        }
        let mut changed = false;
        for &(from, into) in merged {
            if from == into {
                continue;
            }
            if self.queue.retarget(from, into) {
                changed = true;
            }
            if let Some(playing) = self.playing.as_mut()
                && playing.track == from
            {
                playing.track = into;
                changed = true;
            }
            if let Some(svc) = self.import.as_mut() {
                svc.lyrics_cache.remove(&from);
                svc.lyrics_cache.remove(&into);
            }
            self.streaming.failures.remove(&from);
        }
        if changed {
            self.preload_next();
            self.publish_now_playing();
            self.publish_player();
        }
        changed
    }

    /// Reconciles same-release stream/local duplicates on the live database
    /// (for example after Mesh catalog sync) and retargets any merged track ids
    /// in the active queue and player. Returns the number of merged pairs.
    pub(crate) fn reconcile_same_release_live(&mut self) -> usize {
        let merged = match self.lib.reconcile_same_release_duplicates_merged() {
            Ok(pairs) => pairs,
            Err(e) => {
                log::warn!("library: live same-release reconciliation failed: {e}");
                return 0;
            }
        };
        let n = merged.len();
        if n > 0 {
            log::info!("library: live same-release reconciliation merged {n} duplicate track(s)");
            self.retarget_merged_tracks(&merged);
        }
        n
    }

    /// What a playlist plays from `start` (see [`Self::playable`]).
    pub(crate) fn playlist_tracks(&mut self, id: PlaylistId, start: Option<TrackId>) -> (Vec<TrackId>, String) {
        if id == LIKED_PLAYLIST {
            let liked_name = nikgob_core::i18n::nav_in(self.locale()).liked.to_owned();
            if !self.library_only_downloaded() && !self.effective_offline() {
                let ids = self.lib.liked_track_ids().unwrap_or_default();
                return (ids, liked_name);
            }
            let rows = self.lib.liked_tracks(0, u32::MAX).unwrap_or_default();
            return (self.playable(&rows, start), liked_name);
        }
        let entries = self.lib.playlist_entries(id, 0, u32::MAX).unwrap_or_default();
        let name = self
            .lib
            .get_playlist(id)
            .ok()
            .flatten()
            .map_or_else(String::new, |p| p.name);
        let rows: Vec<nikgob_library::TrackRow> = entries.into_iter().map(|e| e.track).collect();
        (self.playable(&rows, start), name)
    }

    pub(crate) fn load_playlist(&mut self, id: PlaylistId) {
        self.mesh.detail_seq = self.mesh.detail_seq.wrapping_add(1);
        let rows: Vec<nikgob_library::TrackRow> = if id == LIKED_PLAYLIST {
            self.lib.liked_tracks(0, u32::MAX).unwrap_or_default()
        } else {
            self.lib
                .playlist_entries(id, 0, u32::MAX)
                .unwrap_or_default()
                .into_iter()
                .map(|e| e.track)
                .collect()
        };
        let summary = self
            .lib
            .list_playlists()
            .unwrap_or_default()
            .into_iter()
            .find(|p| p.id.unwrap_or(LIKED_PLAYLIST) == id);
        let Some(summary) = summary else { return };
        let sync = self.playlist_sync_view(id);
        let loc = self.locale();
        let mut detail = self.res.playlist_detail_in(&summary, &rows, loc);
        detail.sync = sync;
        let mut old = None;
        self.publish(|s| {
            old = std::mem::replace(&mut s.playlist, Some(detail));
        });
        if let Some(old) = old {
            self.drop_off_loop(old);
        }
    }

    /// What the home and a world's page are built for now.
    pub(crate) fn visit(&self) -> home_v2::Visit {
        let playing = self.queue.current().map(|e| e.track);
        let mut visit = home_v2::Visit::now(playing, &self.state.read().prefs);
        visit.local_only |= self.effective_offline();
        visit.sound = Some(self.analysis.index().clone());
        visit.profiles = self.snapshot().map(|s| s.profiles.clone());
        visit.epoch = self.home_epoch();
        visit
    }
}

impl Worker {
    /// A world's page ([`Command::LoadWorld`]).
    pub(crate) fn load_world(&mut self, key: &str) {
        self.mesh.detail_seq = self.mesh.detail_seq.wrapping_add(1);
        let visit = self.visit();
        let Some(w) = home_v2::world(&self.lib, &visit, key) else {
            self.publish(|s| s.world = None);
            return;
        };
        let (_, releases) = if visit.local_only { (Vec::new(), Vec::new()) } else { self.discover_rows() };
        let new_album = home_v2::world_release(&w.world, &releases).map(|i| releases[i].clone());
        let loc = self.locale();
        let mut view = self.res.world_view_in(&w, new_album, loc);
        view.mixes = self.world_mix_cards(&view.world);
        let stage = view.world.release;
        self.publish(|s| s.world = Some(view));
        self.kick_hd_covers(stage);
    }

    /// Liking an album saves it; when album likes like the tracks too
    /// ([`nikgob_view::Prefs::album_like_tracks`]), it likes all its tracks,
    /// and unliking unlikes them all.
    pub(crate) fn like_release(&mut self, id: nikgob_core::model::ReleaseId, on: bool) {
        let before = self.library_tracks();
        if !self.state.read().prefs.album_like_tracks {
            self.save_release(id, on, before);
            return;
        }
        let Some(tracks) = self.log_err(nikgob_core::i18n::LibOp::Like.label_in(self.locale()), self.lib.like_release(id, on)) else { return };
        let _ = self.lib.record_track_events_batch(
            &tracks,
            if on { EventType::Like } else { EventType::Unlike },
            None,
            None,
            EventContext::Album,
            &nikgob_core::model::EventMeta::default(),
        );
        for &t in &tracks {
            self.push_like(t, on);
        }
        // An album like downloads the whole album (one wishlist item),
        // including missing stream-only tracks on partially downloaded albums.
        let all_tracks: Vec<TrackId> = self
            .lib
            .tracks_of_release_all(id)
            .unwrap_or_default()
            .into_iter()
            .map(|r| r.id)
            .collect();
        let wished = on && self.wish_for_album(id, &all_tracks, nikgob_core::model::WishlistOrigin::Like);
        if !on {
            self.wish_drop_album(id);
            for &t in &tracks {
                self.wish_drop_unstarted(t);
            }
        }
        self.publish_wishlist();
        self.wish_tick();
        let n = tracks.len() as u64;
        let loc = self.locale();
        let text = if on {
            nikgob_core::i18n::library_toasts::fmt_album_liked_in(loc, n, wished, self.can_download())
        } else {
            nikgob_core::i18n::library_toasts::fmt_album_unliked_in(loc, n)
        };
        let undo = Some(self.undo_action(Command::Like(LikeTarget::Release(id), !on)));
        if on {
            self.toast_ok(text, undo);
        } else {
            self.toast_info(text, undo);
        }
        self.publish_liked_state(&tracks, Some(id), None, on);
        self.patch_home(move |home| release_liked_on_home(home, id, on));
        self.after_like_change(before, vec![id]);
    }

    /// An album saved (or unsaved) alone: its tracks keep their likes; a
    /// saved album still downloads whole, as a like of it always did.
    fn save_release(&mut self, id: nikgob_core::model::ReleaseId, on: bool, before: Held) {
        if self.log_err(nikgob_core::i18n::LibOp::Like.label_in(self.locale()), self.lib.like_release(id, on)).is_none() {
            return;
        }
        let wished = if on {
            let tracks: Vec<TrackId> = self
                .lib
                .tracks_of_release_all(id)
                .unwrap_or_default()
                .into_iter()
                .map(|r| r.id)
                .collect();
            self.wish_for_album(id, &tracks, nikgob_core::model::WishlistOrigin::Like)
        } else {
            self.wish_drop_album(id);
            false
        };
        self.publish_wishlist();
        self.wish_tick();
        let toasts = nikgob_core::i18n::library_toasts_in(self.locale());
        let text = match (on, wished) {
            (true, true) if self.can_download() => toasts.album_saved_downloading,
            (true, true) => toasts.album_saved_waiting_torrents,
            (true, false) => toasts.album_saved,
            (false, _) => toasts.album_unsaved,
        };
        let undo = Some(self.undo_action(Command::Like(LikeTarget::Release(id), !on)));
        if on {
            self.toast_ok(text, undo);
        } else {
            self.toast_info(text, undo);
        }
        self.publish_liked_state(&[], Some(id), None, on);
        self.patch_home(move |home| release_liked_on_home(home, id, on));
        self.after_like_change(before, vec![id]);
    }

    /// A like of a single's song saves (or unsaves) the single as well,
    /// when [`nikgob_view::Prefs::single_like_saves`] asks for it.
    pub(crate) fn single_follows_like(&mut self, track: TrackId, on: bool) -> Option<()> {
        if !self.state.read().prefs.single_like_saves {
            return None;
        }
        let release = self.lib.get_track(track).ok().flatten()?.release_id?;
        let r = self.lib.get_release(release).ok().flatten()?;
        let rows = self.lib.tracks_of_release_all(release).unwrap_or_default();
        let single = r.release_type == nikgob_core::model::ReleaseType::Single || (rows.len() == 1 && r.total_tracks.unwrap_or(1) <= 1);
        if !single || self.lib.is_liked(LikeTarget::Release(release)).unwrap_or(false) == on {
            return None;
        }
        // Saved with its song: no choice of the whole single (its other
        // songs, an instrumental, stay out of the user's songs).
        self.log_err(nikgob_core::i18n::LibOp::Like.label_in(self.locale()), self.lib.save_release_with_song(release, on))
    }

    /// Track likes changed: album hearts and "Любимые" follow.
    pub(crate) fn after_like_change(&mut self, before: Held, releases: Vec<nikgob_core::model::ReleaseId>) {
        self.refresh_stream_page();
        self.library_edited(before, releases);
        let (release, playlist) = {
            let s = self.state.read();
            (s.release.as_ref().map(|r| r.card.id), s.playlist.as_ref().map(|p| p.card.id))
        };
        if let Some(r) = release {
            self.load_release(r);
        }
        if playlist == Some(LIKED_PLAYLIST) {
            self.load_playlist(LIKED_PLAYLIST);
        }
    }

    pub(crate) fn release_track_ids(&self, id: nikgob_core::model::ReleaseId) -> Vec<TrackId> {
        self.lib
            .tracks_of_release(id)
            .unwrap_or_default()
            .iter()
            .map(|r| r.id)
            .collect()
    }

    pub(crate) fn set_playlist_cover_mode(&mut self, id: PlaylistId, mode: nikgob_view::PlaylistCoverMode) {
        let stored = match mode {
            nikgob_view::PlaylistCoverMode::Smart => None,
            nikgob_view::PlaylistCoverMode::Collage => Some(playlist_cover::COLLAGE_COVER),
            // A picture comes through `SetPlaylistCover`.
            nikgob_view::PlaylistCoverMode::Custom => return,
        };
        let previous = self.lib.get_playlist(id).ok().flatten().and_then(|p| p.cover);
        if self.log_err(nikgob_core::i18n::LibOp::Cover.label_in(self.locale()), self.lib.set_playlist_cover(id, stored)).is_some() {
            // The custom picture it leaves: ours to delete only when it is a
            // copy in `.musiclib/covers` (never a file of the user's).
            if let Some(old) = previous.filter(|c| playlist_cover::mode_of(Some(c)) == nikgob_view::PlaylistCoverMode::Custom) {
                let old = self.res.path(&old);
                let covers = self.res.path(".musiclib/covers");
                if old.parent() == Some(covers.as_path()) && old.is_file() {
                    let _ = std::fs::remove_file(&old);
                }
            }
            self.library_edited(Held::Same, Vec::new());
            self.load_playlist(id);
        }
    }

    /// How many tracks the library holds now, to tell whether an edit of
    /// likes or playlists changed what is in it ([`Self::library_edited`]).
    pub(crate) fn library_tracks(&self) -> Held {
        Held::Tracks(self.lib.count_tracks(nikgob_library::TrackFilter::All).ok())
    }

    /// The tracks an album plays as its page is set to open
    /// ([`Self::release_tracks_for`]).
    pub(crate) fn release_tracks(&mut self, id: nikgob_core::model::ReleaseId) -> Vec<TrackId> {
        self.release_tracks_for(id, None, None).0
    }

    /// How albums show and play, as the settings say.
    pub(crate) fn album_rules(&self) -> nikgob_library::AlbumRules {
        let p = &self.state.read().prefs;
        nikgob_library::AlbumRules { mode: p.album_mode, other_versions: p.album_other_versions }
    }

    /// The tracks an album plays, in its order, and whether that is all of
    /// it ([`nikgob_library::ReleaseListing::plays`]): of an album only some
    /// songs of which are the user's, those songs («Мои треки») unless the
    /// whole album is asked for (`scope` `Some(true)`, «Слушать весь
    /// альбом»), the settings open it whole or `start` is a song outside
    /// them; of an album added to the library all of it but the other
    /// versions it does not play. The ones that only stream too, under
    /// «Только скачанное» as well (a song without a file is looked up when
    /// it comes up, and one not found is skipped with a notice).
    pub(crate) fn release_tracks_for(
        &mut self,
        id: nikgob_core::model::ReleaseId,
        scope: Option<bool>,
        start: Option<TrackId>,
    ) -> (Vec<TrackId>, bool) {
        let Some(listing) = self.log_err(nikgob_core::i18n::LibOp::Album.label_in(self.locale()), self.lib.release_listing(id)).flatten() else {
            return (Vec::new(), true);
        };
        listing.plays(self.album_rules(), scope, start)
    }

    /// «В библиотеку» / «Убрать из библиотеки» of a song
    /// ([`Command::TrackInLibrary`]), with «Отменить». Nothing downloads:
    /// it is no like.
    /// `on`: «В библиотеку» / «Убрать из библиотеки», with «Отменить» that
    /// puts back exactly what was there (the mark and the song's choice on
    /// its album); `restore`: that «Отменить».
    pub(crate) fn track_in_library(&mut self, track: TrackId, on: Option<bool>, restore: Option<nikgob_library::TrackLibraryWas>) {
        let before = self.library_tracks();
        if let Some(on) = on {
            let Some((now, was)) = self.log_err(nikgob_core::i18n::LibOp::Library.label_in(self.locale()), self.lib.set_track_in_library(track, on)) else { return };
            let toasts = nikgob_core::i18n::library_toasts_in(self.locale());
            let text = match (on, now) {
                (true, _) => toasts.track_in_library,
                (false, false) => toasts.track_out_of_library,
                // A like or a playlist keeps it.
                (false, true) => toasts.track_stays_in_library,
            };
            let undo = (on || !now)
                .then(|| self.undo_action(Command::TrackLibraryRestore { track, put: was.put, choice: was.choice }));
            if on {
                self.toast_ok(text, undo);
            } else {
                self.toast_info(text, undo);
            }
        } else if let Some(was) = restore
            && self.log_err(nikgob_core::i18n::LibOp::Library.label_in(self.locale()), self.lib.restore_track_in_library(track, was)).is_none()
        {
            return;
        }
        let in_lib = self.lib.track_in_library(track).ok().flatten().unwrap_or(false);
        self.publish_track_in_library(track, in_lib);
        let release = self.lib.get_track(track).ok().flatten().and_then(|t| t.release_id);
        self.library_edited(before, release.into_iter().collect());
        if let Some(r) = release {
            self.album_changed(r);
        }
        self.publish_player();
    }

    /// «Добавить в библиотеку» (the songs left out of it by
    /// hand too; «Отменить» puts back the choice as it was) or back to the
    /// songs chosen one by one; nothing downloads.
    pub(crate) fn add_whole_album(&mut self, id: nikgob_core::model::ReleaseId, on: bool) {
        let before = self.library_tracks();
        if on {
            let Some(undo) = self.log_err(nikgob_core::i18n::LibOp::Album.label_in(self.locale()), self.lib.add_release_whole(id)) else { return };
            let back = undo.map(|u| self.undo_action(Command::UndoWholeAlbum { id, mine: u.mine, excluded: u.excluded }));
            self.toast_ok(nikgob_core::i18n::library_toasts_in(self.locale()).album_in_library, back);
        } else {
            if self.log_err(nikgob_core::i18n::LibOp::Album.label_in(self.locale()), self.lib.set_release_whole(id, false)).is_none() {
                return;
            }
            let back = self.undo_action(Command::AddWholeAlbum { id, on: true });
            self.toast_info(nikgob_core::i18n::library_toasts_in(self.locale()).album_mine_only, Some(back));
        }
        self.library_edited(before, vec![id]);
        self.album_changed(id);
    }

    /// A song of an album into the user's songs of it, or out of them, with
    /// «Отменить» (the choice stored before comes back). In: a choice that
    /// left it out goes, and while it still is not one of them it is added.
    /// Out: a choice that added it goes, and while it still is one of them
    /// it is left out (its file, like and playlists stay).
    pub(crate) fn album_track_mine(&mut self, release: nikgob_core::model::ReleaseId, track: TrackId, mine: bool) {
        let before = self.library_tracks();
        let Some(was) = self.log_err(nikgob_core::i18n::LibOp::Album.label_in(self.locale()), self.lib.track_choice(release, track)) else { return };
        let is_mine = |lib: &nikgob_library::Library| {
            lib.release_listing(release).ok().flatten().is_some_and(|l| l.wanted.contains(&track))
        };
        let step = if was == Some(!mine) { None } else { Some(mine) };
        if self.log_err(nikgob_core::i18n::LibOp::Album.label_in(self.locale()), self.lib.set_track_choice(release, track, step)).is_none() {
            return;
        }
        if step.is_none() && is_mine(&self.lib) != mine {
            let _ = self.log_err(nikgob_core::i18n::LibOp::Album.label_in(self.locale()), self.lib.set_track_choice(release, track, Some(mine)));
        }
        let title = self.lib.get_track(track).ok().flatten().map(|t| t.title).unwrap_or_default();
        let loc = self.locale();
        let text = if mine {
            nikgob_core::i18n::library_toasts::fmt_album_track_mine_in(loc, &title)
        } else {
            nikgob_core::i18n::library_toasts::fmt_album_track_not_mine_in(loc, &title)
        };
        let undo = Some(self.undo_action(Command::AlbumTrackChoice { release, track, choice: was }));
        if mine {
            self.toast_ok(text, undo);
        } else {
            self.toast_info(text, undo);
        }
        self.library_edited(before, vec![release]);
        self.album_changed(release);
    }

    /// What the user chose of an album changed: its open page, and Главная
    /// (its shelves count the user's songs).
    pub(crate) fn album_changed(&mut self, id: nikgob_core::model::ReleaseId) {
        self.home_input_changed();
        if self.state.read().release.as_ref().is_some_and(|r| r.card.id == id) {
            self.load_release(id);
        }
    }

    /// Plays an album ([`Command::PlayRelease`]; `scope` `Some(true)`:
    /// [`Command::PlayReleaseWhole`], `Some(false)`:
    /// [`Command::PlayReleaseMine`]).
    pub(crate) fn play_release(&mut self, id: nikgob_core::model::ReleaseId, mut start: Option<TrackId>, shuffle: bool, scope: Option<bool>) {
        let (mut ids, whole) = self.release_tracks_for(id, scope, start);
        let offline = self.effective_offline();
        if offline {
            let picked = start;
            ids = self.filter_offline_tracks(&ids);
            if ids.is_empty() {
                self.toast_err(nikgob_core::i18n::mobile_in(self.locale()).offline_cannot_play_toast, None);
                return;
            }
            if let Some(s) = picked
                && !ids.contains(&s)
            {
                start = None;
                self.toast_info(nikgob_core::i18n::mobile_in(self.locale()).offline_skipped_toast, None);
            }
        }
        if ids.is_empty() && !whole {
            // Nothing of it to play (none of its songs the user's): the
            // queue that plays stays, no tracklist joins it.
            self.toast_nothing_to_play();
            return;
        }
        let origin = self
            .lib
            .get_release(id)
            .ok()
            .flatten()
            .map_or(nikgob_view::QueueOrigin::None, |r| nikgob_view::QueueOrigin::Album(r.title));
        self.turn.lap("album read");
        self.play_list(ids, start, shuffle, nikgob_view::ListKind::Album, origin, EventContext::Album, Some(format!("release:{id}")));
        // An album known in part plays at once; the rest of its tracklist
        // joins the queue when the services tell it.
        self.album_queue = Some((id, self.queue.generation(), whole));
        if !offline {
            self.complete_tracklist(id);
        }
        self.turn.lap("tracklist");
    }

    /// Library's own «Только скачанное» filter (kept separate from Home's
    /// `mixes_downloaded_only` so toggling the Home chip never silently strips
    /// streaming tracks from a playlist or artist queue).
    pub(crate) fn library_only_downloaded(&self) -> bool {
        self.state.read().prefs.library_only_downloaded
    }

    /// What a list of tracks (a playlist, an artist's songs) plays: all of
    /// it; under Library's «Только скачанное» only its downloaded songs —
    /// unless the user explicitly tapped a streaming track while online, in
    /// which case the full list queues so the playlist isn't silently gutted;
    /// when offline, only tracks with local or disk-cached audio.
    pub(crate) fn playable(&self, rows: &[nikgob_library::TrackRow], start: Option<TrackId>) -> Vec<TrackId> {
        if self.effective_offline() {
            return rows
                .iter()
                .filter(|r| r.is_downloaded() || self.track_playable_offline(r.id))
                .map(|r| r.id)
                .collect();
        }
        if self.library_only_downloaded() {
            let tapped_stream = start.is_some_and(|s| rows.iter().any(|r| r.id == s && !r.is_downloaded()));
            if !tapped_stream {
                return rows
                    .iter()
                    .filter(|r| r.is_downloaded() || Some(r.id) == start)
                    .map(|r| r.id)
                    .collect();
            }
        }
        rows.iter().map(|r| r.id).collect()
    }

    /// The releases of `tracks`, once each.

    pub(crate) fn releases_of(&self, tracks: &[TrackId]) -> Vec<nikgob_core::model::ReleaseId> {
        let mut ids: Vec<_> =
            tracks.iter().filter_map(|t| self.lib.get_track(*t).ok().flatten()?.release_id).collect();
        ids.sort_unstable();
        ids.dedup();
        ids
    }

    /// Likes or playlists were edited. When the library holds the same
    /// tracks as `before` (a local song liked, a playlist renamed…), only
    /// what such an edit changes there is read again and published: the
    /// playlist cards, the cards of `releases` and the page of «Треки»
    /// (their hearts). When it
    /// does not (a stream song liked or added to a playlist joins the
    /// library, one unliked leaves it), or the library was never loaded,
    /// all of it is read again.
    pub(crate) fn library_edited(&mut self, before: Held, releases: Vec<nikgob_core::model::ReleaseId>) {
        self.home_input_changed();
        let same = match before {
            Held::Same => true,
            Held::Tracks(Some(n)) => self.library_tracks() == Held::Tracks(Some(n)),
            Held::Tracks(None) => false,
        };
        // A load on its way would put back what is patched here.
        if !same || !self.state.read().library.loaded || self.library_load_pending() {
            self.load_library();
            return;
        }
        self.stream_analysis_changed();
        self.recs_library_changed();
        let (playlists, liked_albums) = self.shelf();
        let rows: Vec<_> =
            releases.iter().filter_map(|id| self.lib.get_release_row(*id).ok().flatten()).collect();
        let res = &mut self.res;
        let cards: std::collections::HashMap<nikgob_core::model::ReleaseId, nikgob_view::ReleaseCard> =
            rows.iter().map(|r| { let c = res.release(r); (c.id, c) }).collect();
        let liked = !cards.is_empty();
        let mut old_playlists = Vec::new();
        let mut old_liked = Vec::new();
        let mut old_cards = Vec::new();
        self.publish(|s| {
            old_playlists = std::mem::replace(&mut s.library.playlists, playlists);
            old_liked = std::mem::replace(&mut s.library.liked_albums, liked_albums);
            if !cards.is_empty() {
                let l = &mut s.library;
                for list in [&mut l.releases, &mut l.recently_added, &mut l.often_played] {
                    for c in list.iter_mut() {
                        if let Some(new) = cards.get(&c.id) {
                            old_cards.push(std::mem::replace(c, new.clone()));
                        }
                    }
                }
            }
        });
        self.drop_off_loop((old_playlists, old_liked, old_cards, cards));
        // Likes: the hearts of «Треки» too.
        if liked {
            let (offset, sort) = {
                let s = self.state.read();
                (s.library.tracks_offset, s.library.track_sort)
            };
            self.load_tracks(offset, 200, sort);
        }
    }

    /// Updates `liked` flags already shown across player, queue, library, detail pages, and search without reloading everything.
    pub(crate) fn publish_liked_state(
        &mut self,
        tracks: &[TrackId],
        release: Option<nikgob_core::model::ReleaseId>,
        artist: Option<nikgob_core::model::ArtistId>,
        on: bool,
    ) {
        let mut track_ids: Vec<TrackId> = tracks.to_vec();
        for &t in tracks {
            if let Ok(twins) = self.lib.recording_twins(t) {
                track_ids.extend(twins);
            }
        }
        track_ids.sort_unstable();
        track_ids.dedup();
        let stream_in_lib: std::collections::HashMap<TrackId, bool> = if !on && !track_ids.is_empty() {
            track_ids
                .iter()
                .map(|&id| (id, self.lib.track_in_library(id).ok().flatten().unwrap_or(false)))
                .collect()
        } else {
            std::collections::HashMap::new()
        };
        let has_tracks = !track_ids.is_empty();
        let single_track = (track_ids.len() == 1).then(|| track_ids[0]);
        let has_release = release.is_some();
        let has_artist = artist.is_some();
        self.publish(|s| {
            let match_track = |id: TrackId| match single_track {
                Some(one) => id == one,
                None => track_ids.binary_search(&id).is_ok(),
            };
            let fix = |t: &mut nikgob_view::TrackRow| {
                if match_track(t.id) {
                    t.liked = on;
                }
            };
            let fix_stream = |t: &mut nikgob_view::StreamTrackRow| {
                if let Some(id) = t.track
                    && match_track(id)
                {
                    t.liked = on;
                    t.in_library = if on { true } else { *stream_in_lib.get(&id).unwrap_or(&false) };
                }
            };
            let fix_release = |r: &mut nikgob_view::ReleaseCard| {
                if release == Some(r.id) {
                    r.liked = on;
                }
            };
            let fix_artist = |a: &mut nikgob_view::ArtistCard| {
                if artist == Some(a.id) {
                    a.liked = on;
                }
            };
            if has_tracks {
                if let Some(c) = s.player.current.as_mut() {
                    fix(c);
                }
                if let Some(c) = s.queue.current.as_mut() {
                    fix(c);
                }
                s.queue.next.iter_mut().for_each(|e| fix(&mut e.track));
                s.queue.prev.iter_mut().for_each(|e| fix(&mut e.track));
                s.library.tracks.iter_mut().for_each(fix);
                if let Some(p) = s.playlist.as_mut() {
                    p.tracks.iter_mut().for_each(fix);
                }
                for day in &mut s.library.downloaded {
                    day.tracks.iter_mut().for_each(fix);
                }
                if let Some((_, hits)) = s.library.track_hits.as_mut() {
                    hits.iter_mut().for_each(fix);
                }
                s.home.listen_again.iter_mut().for_each(fix);
                s.home.mix.iter_mut().for_each(fix);
                s.home.discover.iter_mut().for_each(fix_stream);
                if let Some(parked) = s.parked.as_mut()
                    && let Some(c) = parked.current.as_mut()
                {
                    fix(c);
                }
            }
            if let Some(r) = s.release.as_mut() {
                if has_tracks {
                    r.tracks.iter_mut().for_each(fix);
                }
                if has_release {
                    if release == Some(r.card.id) {
                        r.liked = on;
                    }
                    fix_release(&mut r.card);
                }
            }
            if let Some(a) = s.artist.as_mut() {
                if has_tracks {
                    a.top_tracks.iter_mut().for_each(fix);
                    for t in &mut a.popular_tracks {
                        match t {
                            nikgob_view::SearchTrack::Library(r) => fix(r),
                            nikgob_view::SearchTrack::Stream(r) => fix_stream(r),
                        }
                    }
                }
                if has_release {
                    a.albums.iter_mut().for_each(fix_release);
                    a.singles_eps.iter_mut().for_each(fix_release);
                }
                if has_artist && artist == Some(a.card.id) {
                    a.liked = on;
                    a.card.liked = on;
                }
            }
            if has_release {
                s.library.releases.iter_mut().for_each(fix_release);
                s.library.recently_added.iter_mut().for_each(fix_release);
                s.library.often_played.iter_mut().for_each(fix_release);
                s.library.liked_albums.iter_mut().for_each(|(_, r)| fix_release(r));
                s.home.long_unplayed.iter_mut().for_each(fix_release);
                s.home.recently_added.iter_mut().for_each(fix_release);
                s.home.from_library.iter_mut().for_each(|a| fix_release(&mut a.card));
                for card in &mut s.home.continue_listening {
                    if let nikgob_view::ContinueCard::Release(r) = card {
                        fix_release(r);
                    }
                }
            }
            if has_artist {
                s.library.artists.iter_mut().for_each(fix_artist);
                s.home.artist_mixes.iter_mut().for_each(fix_artist);
            }
            if has_release || has_artist {
                for shortcut in &mut s.home.shortcuts {
                    match shortcut {
                        nikgob_view::Shortcut::Release(c) if has_release => fix_release(c),
                        nikgob_view::Shortcut::Artist(c) if has_artist => fix_artist(c),
                        _ => {}
                    }
                }
            }
            if let Some(w) = s.world.as_mut() {
                if has_release {
                    w.albums.iter_mut().for_each(|a| fix_release(&mut a.card));
                }
                if has_tracks {
                    w.liked.iter_mut().for_each(fix);
                }
            }
            if let Some(sp) = s.stream_page.as_mut() {
                if has_tracks {
                    sp.tracks.iter_mut().for_each(fix_stream);
                }
                if has_release && sp.release == release {
                    sp.liked = on;
                }
                if has_artist && sp.artist == artist {
                    sp.liked = on;
                }
            }
            patch_search_liked(&mut s.search, &fix, &fix_stream, &fix_release, &fix_artist);
        });
    }

    fn publish_track_in_library(&mut self, track: TrackId, in_library: bool) {
        self.publish(|s| {
            let fix = |t: &mut nikgob_view::StreamTrackRow| {
                if t.track == Some(track) {
                    t.in_library = in_library;
                }
            };
            if let Some(a) = s.artist.as_mut() {
                for t in &mut a.popular_tracks {
                    if let nikgob_view::SearchTrack::Stream(r) = t {
                        fix(r);
                    }
                }
            }
            if let Some(sp) = s.stream_page.as_mut() {
                sp.tracks.iter_mut().for_each(&fix);
            }
            for sec in &mut s.search.streams {
                sec.tracks.iter_mut().for_each(&fix);
            }
            for t in &mut s.search.answer.tracks {
                if let nikgob_view::SearchTrack::Stream(r) = t {
                    fix(r);
                }
            }
            if let Some(nikgob_view::TopResult::Track(nikgob_view::SearchTrack::Stream(r))) = s.search.answer.top.as_mut() {
                fix(r);
            }
        });
    }

    /// Updates `liked` flags already shown without reloading everything.
    pub(crate) fn refresh_liked(&mut self, target: LikeTarget, on: bool, before: Held) {
        let (tracks, release, artist) = match target {
            LikeTarget::Track(t) => (vec![t], None, None),
            LikeTarget::Release(id) => (Vec::new(), Some(id), None),
            LikeTarget::Artist(id) => (Vec::new(), None, Some(id)),
        };
        self.publish_liked_state(&tracks, release, artist, on);
        // The home's cards: kept for a page on its way too.
        match target {
            LikeTarget::Release(id) => self.patch_home(move |home| release_liked_on_home(home, id, on)),
            LikeTarget::Artist(id) => self.patch_home(move |home| {
                home.artist_mixes.iter_mut().filter(|a| a.id == id).for_each(|a| a.liked = on);
            }),
            _ => self.home_input_changed(),
        }
        if let LikeTarget::Track(t) = target {
            let releases = self.releases_of(&[t]);
            self.after_like_change(before, releases);
        } else if self.library_load_pending() {
            // The load on its way may have read the hearts before.
            self.load_library();
        }
    }
}

fn patch_search_liked(
    search: &mut nikgob_view::SearchView,
    fix: &impl Fn(&mut nikgob_view::TrackRow),
    fix_stream: &impl Fn(&mut nikgob_view::StreamTrackRow),
    fix_release: &impl Fn(&mut nikgob_view::ReleaseCard),
    fix_artist: &impl Fn(&mut nikgob_view::ArtistCard),
) {
    search.tracks.iter_mut().for_each(fix);
    search.releases.iter_mut().for_each(fix_release);
    search.artists.iter_mut().for_each(fix_artist);
    for sec in &mut search.streams {
        sec.tracks.iter_mut().for_each(fix_stream);
    }
    for t in &mut search.answer.tracks {
        match t {
            nikgob_view::SearchTrack::Library(r) => fix(r),
            nikgob_view::SearchTrack::Stream(r) => fix_stream(r),
        }
    }
    for a in &mut search.answer.albums {
        if let nikgob_view::SearchAlbum::Library(r) = a {
            fix_release(r);
        }
    }
    for a in &mut search.answer.artists {
        if let nikgob_view::SearchArtist::Library(c) = a {
            fix_artist(c);
        }
    }
    if let Some(top) = search.answer.top.as_mut() {
        match top {
            nikgob_view::TopResult::Track(nikgob_view::SearchTrack::Library(r)) => fix(r),
            nikgob_view::TopResult::Track(nikgob_view::SearchTrack::Stream(r)) => fix_stream(r),
            nikgob_view::TopResult::Album(nikgob_view::SearchAlbum::Library(r)) => fix_release(r),
            nikgob_view::TopResult::Artist(nikgob_view::SearchArtist::Library(c)) => fix_artist(c),
            _ => {}
        }
    }
}

impl Worker {
    /// Copies the picture next to the library data and points the playlist at it.
    pub(crate) fn set_playlist_cover(&mut self, id: PlaylistId, path: PathBuf) {
        const COVERS: &str = ".musiclib/covers";
        let dir = self.res.path(COVERS);
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().to_lowercase())
            .filter(|e| !e.is_empty() && e.len() <= 5 && e.chars().all(|c| c.is_ascii_alphanumeric()))
            .unwrap_or_else(|| "jpg".into());
        // A fresh name per cover: the UI caches images by URI, so reusing one
        // file name would keep showing the previous picture.
        let name = format!("playlist-{id}-{}.{ext}", nikgob_library::now_ms());
        let dest = dir.join(&name);
        let copied = std::fs::create_dir_all(&dir).and_then(|()| std::fs::copy(&path, &dest));
        if let Err(e) = copied {
            log::warn!("playlist cover {}: {e}", path.display());
            self.toast_err(nikgob_core::i18n::errors_in(self.locale()).cover_load_failed, None);
            return;
        }
        let previous = self.lib.get_playlist(id).ok().flatten().and_then(|p| p.cover);
        // Relative to the library folder, so the cover survives moving it and
        // the playlist export stays valid on other devices.
        let stored = format!("{COVERS}/{name}");
        if self.log_err(nikgob_core::i18n::LibOp::Cover.label_in(self.locale()), self.lib.set_playlist_cover(id, Some(&stored))).is_some() {
            if let Some(old) = previous {
                let old = self.res.path(&old);
                let ours = old
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with(&format!("playlist-{id}")));
                if ours && old.parent() == Some(dir.as_path()) && old != dest {
                    let _ = std::fs::remove_file(old);
                }
            }
            self.res.invalidate();
            self.load_library();
            self.load_playlist(id);
        }
    }
}

/// The hearts of album `id` on the home page's cards say `on`.
fn release_liked_on_home(home: &mut nikgob_view::HomeView, id: nikgob_core::model::ReleaseId, on: bool) {
    for r in [&mut home.long_unplayed, &mut home.recently_added] {
        r.iter_mut().filter(|c| c.id == id).for_each(|c| c.liked = on);
    }
    for a in &mut home.from_library {
        if a.card.id == id {
            a.card.liked = on;
        }
    }
    for shortcut in &mut home.shortcuts {
        if let nikgob_view::Shortcut::Release(c) = shortcut
            && c.id == id
        {
            c.liked = on;
        }
    }
    for c in &mut home.continue_listening {
        if let nikgob_view::ContinueCard::Release(c) = c
            && c.id == id
        {
            c.liked = on;
        }
    }
}
