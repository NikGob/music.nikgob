use super::*;

use nikgob_core::model::{EndReason, EventMeta, EventOrigin, EventType, LikeTarget};
use nikgob_view::LIKED_PLAYLIST;

impl Worker {
    // ---------------------------------------------------------------- commands

    /// [`Self::command_now`]; what it adds to the queue plays as whoever
    /// added it when that is not whose the queue is (a guest's song in the
    /// owner's queue is the guest's, the owner's in an assistant's queue the
    /// owner's).
    pub(crate) fn command(&mut self, c: Command) {
        if !adds_to_queue(&c) {
            return self.command_now(c);
        }
        let before: std::collections::HashSet<u64> = self.queue.upcoming().iter().map(|e| e.id).collect();
        self.command_now(c);
        let by = self.api_actor();
        if by != self.queue_actor {
            let added: Vec<u64> = self.queue.upcoming().iter().map(|e| e.id).filter(|id| !before.contains(id)).collect();
            for id in added {
                self.entry_actor.insert(id, by);
            }
        }
    }

    fn command_now(&mut self, c: Command) {
        if !self.services.is_empty() {
            let mut handled = false;
            {
                let mut st = self.state.write();
                for svc in &mut self.services {
                    if svc.handle(&c, &mut st) {
                        self.revision += 1;
                        st.revision = self.revision;
                        handled = true;
                        break;
                    }
                }
            }
            if handled {
                (self.wake)();
                return;
            }
        }
        // The user edits the queue: an entry waiting out a service's pause
        // no longer starts by itself.
        if edits_queue(&c) {
            self.cancel_pause_wake();
        }
        // A guest (either a Guest API token/device or a local device set to
        // MeshScope::Guest) may listen and control playback/queue, never mutate
        // the owner's library, playlists, taste, tags, or downloads.
        if self.is_guest() && guest_blocked(&c) {
            log::info!("guest: ignoring mutation command {}", head_of(&c));
            return;
        }
        match c {
            Command::TogglePlay => self.toggle_play(),
            Command::Play => self.resume(),
            Command::Pause => self.pause(),
            Command::Next => {
                self.clear_async_failures();
                self.record_end(true, EndReason::UserNext);
                self.turn.lap("end recorded");
                match self.queue.skip_forward() {
                    Some(e) => self.start(e),
                    // The radio replaced its tail: its picks play when
                    // they come.
                    None if !self.effective_offline() && self.radio_holds() => self.wait_for_radio(),
                    None => self.stop(),
                }
            }
            Command::Previous => {
                if self.position_now() > Duration::from_secs(3) || self.queue.current().is_none() {
                    self.seek(Duration::ZERO);
                } else if let Some(e) = self.queue.previous() {
                    self.user_pick(EventOrigin::Manual, e.id);
                    self.start(e);
                }
            }
            Command::Seek(p) => self.seek(p),
            Command::SleepTimer(choice) => self.sleep_set(choice),
            // The app opens and resets the developer profile itself.
            Command::DevProfile(_) => {}
            Command::PickLyricsSource(t, src) => self.pick_lyrics_source(t, src),
            Command::PickCaptionLanguage(t, lang) => self.pick_caption_language(t, lang),
            Command::SearchLyricsAgain(t) => self.search_lyrics_again(t),
            Command::CraftLyrics { track, source, target, deep } => self.craft_lyrics(track, source, target, deep),
            Command::ClearCraft => self.clear_craft(),
            Command::CancelCraft => self.cancel_craft(),
            Command::ShowLyricsAs(t, sync) => self.show_lyrics_as(t, sync),
            Command::SaveLyrics { track, source } => self.save_lyrics(track, source),
            Command::SaveOwnLyrics { track, lines, timed } => self.save_own_lyrics(track, lines, timed),
            Command::DropOwnLyrics(track) => self.drop_own_lyrics(track),
            Command::RestoreOwnLyrics(track) => self.restore_own_lyrics(track),
            Command::AlignModel { key, download } => self.align_model(&key, download),
            Command::SeekBy(ms) => {
                // Seconds as the listener counts them: more of the track
                // when it plays faster.
                let ms = (ms as f64 * self.speed).round() as i64;
                let p = self.position_now().as_millis() as i64 + ms;
                self.seek(Duration::from_millis(p.max(0) as u64));
            }
            Command::SetTrackSpeed { track, variant } => self.set_track_speed(track, variant),
            Command::ResetTrackSpeed(track) => self.reset_track_speed(track),
            Command::SetVolume(v) => {
                let max = self.state.read().prefs.volume_boost.max_volume();
                let v = if v.is_finite() { v.clamp(0.0, max) } else { self.volume };
                if v == self.volume && !self.muted {
                    return;
                }
                self.heard_tick();
                self.volume = v;
                self.muted = false;
                self.playback.set_volume(self.volume);
                self.publish_volume();
            }
            Command::ToggleMute => {
                self.heard_tick();
                self.muted = !self.muted;
                self.playback
                    .set_volume(if self.muted { 0.0 } else { self.volume });
                self.publish_volume();
            }
            Command::ToggleShuffle => {
                let on = !self.queue.shuffle;
                // The button changes the queue only: the rules of the
                // kinds of lists are the settings' («Перемешивание»).
                self.queue.set_shuffle(on);
                self.refresh_playing_gain();
                self.preload_next();
                self.publish_player();
            }
            Command::CycleRepeat => {
                self.queue.repeat = self.queue.repeat.next();
                self.autoplay_on_repeat_changed();
                self.preload_next();
                self.publish_player();
            }
            Command::PlayRelease { id, start, shuffle } => self.play_release(id, start, shuffle, None),
            Command::PlayReleaseWhole { id, start, shuffle } => self.play_release(id, start, shuffle, Some(true)),
            Command::PlayReleaseMine { id, start, shuffle } => self.play_release(id, start, shuffle, Some(false)),
            Command::PlayPlaylist { id, start, shuffle } => {
                let (ids, name) = self.playlist_tracks(id, start);
                let origin = if id == LIKED_PLAYLIST {
                    nikgob_view::QueueOrigin::Liked
                } else {
                    nikgob_view::QueueOrigin::Playlist(name)
                };
                let kind = self.playlist_kind(id);
                self.play_list(ids, start, shuffle, kind, origin, EventContext::Playlist, Some(format!("playlist:{id}")));
            }
            Command::PlayArtist { id, shuffle } => self.play_artist(id, shuffle),
            Command::PlayTracks {
                tracks,
                start,
                context,
            } => self.play_tracks(&tracks, Some(start), context),
            Command::PlayLibraryTracks {
                start,
                sort,
                filter,
                shuffle,
            } => self.play_library_tracks(start, sort, filter.as_deref(), shuffle),
            Command::PlayAll { tracks, context } => self.play_tracks(&tracks, None, context),
            Command::PlayNext(mut t) => {
                if self.effective_offline() {
                    t = self.filter_offline_tracks(&t);
                    if t.is_empty() {
                        self.toast_err(nikgob_core::i18n::mobile_in(self.locale()).offline_cannot_play_toast, None);
                        return;
                    }
                }
                self.queue.play_next(&t);
                self.preload_next();
                self.publish_player();
                let msg = nikgob_core::i18n::player_in(self.locale()).queued_next;
                self.toast_ok(msg, None);
            }
            Command::Enqueue(mut t) => {
                if self.effective_offline() {
                    t = self.filter_offline_tracks(&t);
                    if t.is_empty() {
                        self.toast_err(nikgob_core::i18n::mobile_in(self.locale()).offline_cannot_play_toast, None);
                        return;
                    }
                }
                self.queue.enqueue(&t);
                self.preload_next();
                self.publish_player();
                let msg = nikgob_core::i18n::player_in(self.locale()).added_to_queue;
                self.toast_ok(msg, None);
            }
            Command::PlayReleaseNext(id) => {
                let mut ids = self.release_tracks(id);
                if self.effective_offline() {
                    ids = self.filter_offline_tracks(&ids);
                    if ids.is_empty() {
                        self.toast_err(nikgob_core::i18n::mobile_in(self.locale()).offline_cannot_play_toast, None);
                        return;
                    }
                }
                if ids.is_empty() {
                    return;
                }
                self.queue.play_next(&ids);
                self.preload_next();
                self.publish_player();
                let title = self.lib.get_release(id).ok().flatten().map(|r| r.title).unwrap_or_default();
                let msg = nikgob_core::i18n::PlayerStrings::next_up_quoted_in(self.locale(), &title);
                self.toast_ok(msg, None);
            }
            Command::EnqueueRelease(id) => {
                let ids = self.release_tracks(id);
                self.command(Command::Enqueue(ids));
            }
            Command::AddAlbumToPlaylist(playlist, id) => {
                let ids = self.release_tracks(id);
                if ids.is_empty() {
                    return;
                }
                self.command(Command::AddToPlaylist(playlist, ids));
            }
            Command::PlayPlaylistNext(id) => {
                let (ids, name) = self.playlist_tracks(id, None);
                if ids.is_empty() {
                    if self.effective_offline() {
                        self.toast_err(nikgob_core::i18n::mobile_in(self.locale()).offline_cannot_play_toast, None);
                    }
                    return;
                }
                self.queue.play_next(&ids);
                self.preload_next();
                self.publish_player();
                let msg = nikgob_core::i18n::PlayerStrings::next_up_quoted_in(self.locale(), &name);
                self.toast_ok(msg, None);
            }
            Command::EnqueuePlaylist(id) => {
                let (ids, _) = self.playlist_tracks(id, None);
                if ids.is_empty() {
                    if self.effective_offline() {
                        self.toast_err(nikgob_core::i18n::mobile_in(self.locale()).offline_cannot_play_toast, None);
                    }
                    return;
                }
                self.command(Command::Enqueue(ids));
            }
            Command::PlayArtistNext(id) => {
                let rows = self
                    .log_err(nikgob_core::i18n::LibOp::Artist.label_in(self.locale()), self.lib.tracks_of_artist(id, 0, 2000))
                    .unwrap_or_default();
                let ids = self.playable(&rows, None);
                if ids.is_empty() {
                    if self.effective_offline() {
                        self.toast_err(nikgob_core::i18n::mobile_in(self.locale()).offline_cannot_play_toast, None);
                    }
                    return;
                }
                self.queue.play_next(&ids);
                self.preload_next();
                self.publish_player();
                let name = self.lib.get_artist(id).ok().flatten().map(|a| a.name).unwrap_or_default();
                let loc = self.locale();
                let msg = if name.is_empty() {
                    nikgob_core::i18n::player_in(loc).queued_next.to_owned()
                } else {
                    nikgob_core::i18n::PlayerStrings::next_up_in(loc, &name)
                };
                self.toast_ok(msg, None);
            }
            Command::EnqueueArtist(id) => {
                let rows = self
                    .log_err(nikgob_core::i18n::LibOp::Artist.label_in(self.locale()), self.lib.tracks_of_artist(id, 0, 2000))
                    .unwrap_or_default();
                let ids = self.playable(&rows, None);
                self.command(Command::Enqueue(ids));
            }
            Command::PlayQueueEntry(entry) => {
                if let Some(e) = self.queue.jump(entry) {
                    self.user_pick(EventOrigin::Manual, e.id);
                    self.start(e);
                }
            }
            Command::RemoveFromQueue(entry) => {
                let track = self.queue.upcoming().iter().find(|e| e.id == entry).map(|e| e.track);
                self.sleep_removing(entry);
                self.queue.remove(entry);
                self.async_failures.1.remove(&entry);
                if let Some(t) = track {
                    self.radio_removed(entry, t);
                }
                self.preload_next();
                self.publish_player();
            }
            Command::MoveInQueue { entry, anchor, after } => {
                self.queue.move_next_to(entry, anchor, after);
                self.preload_next();
                self.publish_player();
            }
            Command::ClearQueue => {
                let before: Vec<TrackId> = self.queue.history().iter().map(|e| e.track).collect();
                let after: Vec<TrackId> = self.queue.upcoming().iter().map(|e| e.track).collect();
                let playing = self.queue.current().map(|e| e.id);
                self.autoplay_clear_suspended();
                self.queue.clear_upcoming();
                self.preload_next();
                self.publish_player();
                if !before.is_empty() || !after.is_empty() {
                    self.cleared_queue = Some((playing, before, after));
                    let msg = nikgob_core::i18n::player_in(self.locale()).queue_cleared;
                    let undo = self.undo_action(Command::UndoClearQueue);
                    self.toast_info(msg, Some(undo));
                }
            }
            Command::UndoClearQueue => {
                // Only onto the queue it was taken from: another list since
                // then is not this one's to fill.
                if let Some((playing, before, after)) = self.cleared_queue.take()
                    && self.queue.current().map(|e| e.id) == playing
                {
                    self.queue.restore_around(&before, &after);
                    self.preload_next();
                    self.publish_player();
                }
            }
            Command::SaveTracksAsPlaylist { name, tracks } => {
                let before = self.library_tracks();
                if let Some(p) = self.log_err(nikgob_core::i18n::LibOp::Playlist.label_in(self.locale()), self.lib.create_playlist(&name)) {
                    let _ = self.log_err(nikgob_core::i18n::LibOp::Playlist.label_in(self.locale()), self.lib.playlist_add_many(p.id, &tracks));
                    let msg = nikgob_core::i18n::dispatch_toasts::fmt_playlist_saved_in(self.locale(), &name);
                    self.toast_ok(msg, None);
                    self.library_edited(before, Vec::new());
                }
            }
            Command::HideHomeCard => {
                self.publish(|s| s.prefs.home_card = false);
                self.save_prefs();
                self.load_home();
                let strings = nikgob_core::i18n::dispatch_toasts_in(self.locale());
                self.push_toast(
                    nikgob_view::ToastKind::Info,
                    strings.home_card_hidden.into(),
                    Some((strings.home_card_restore.into(), Command::SetPref(nikgob_view::PrefPatch::HomeCard(true)))),
                    None,
                    true,
                );
            }
            Command::SaveQueueAsPlaylist(name) => {
                let tracks = self.queue.tracks();
                let before = self.library_tracks();
                if let Some(p) = self.log_err(nikgob_core::i18n::LibOp::Playlist.label_in(self.locale()), self.lib.create_playlist(&name)) {
                    let _ = self.log_err(nikgob_core::i18n::LibOp::Playlist.label_in(self.locale()), self.lib.playlist_add_many(p.id, &tracks));
                    let msg = nikgob_core::i18n::dispatch_toasts::fmt_playlist_saved_in(self.locale(), &name);
                    self.toast_ok(msg, None);
                    self.library_edited(before, Vec::new());
                }
            }
            // A guest's like would fetch files and write to the owner's
            // services: the API never lets one through, and it stops here too.
            Command::Like(..) if self.is_guest() => {
                log::info!("api: a guest's like is not kept");
            }
            Command::Like(LikeTarget::Release(id), on) => self.like_release(id, on),
            Command::Like(target, on) => {
                let before = self.library_tracks();
                let r = if on {
                    self.lib.like(target)
                } else {
                    self.lib.unlike(target)
                };
                if self.log_err(nikgob_core::i18n::LibOp::Like.label_in(self.locale()), r).is_some() {
                    let mut wished = false;
                    if let LikeTarget::Track(t) = target {
                        if on {
                            self.liked_undislikes(t);
                            self.new_liked(t);
                            self.recs_liked(t);
                        }
                        // The like's actor: the voice assistant's «нравится»
                        // is its own in the history, as its plays are.
                        let actor = self.api_actor();
                        let _ = self.lib.record_event_with(
                            t,
                            if on { EventType::Like } else { EventType::Unlike },
                            None,
                            None,
                            EventContext::Other,
                            EventMeta { actor, ..EventMeta::default() },
                        );
                        wished = self.track_liked(t, on);
                    }
                    // A like that downloads says so (a like of a track
                    // without a file puts it into «Хочу скачать»).
                    let strings = nikgob_core::i18n::dispatch_toasts_in(self.locale());
                    let text = match (on, wished) {
                        (true, true) if self.can_download() => strings.liked_background,
                        (true, true) => strings.liked_when_torrents,
                        (true, false) => strings.liked_added,
                        (false, _) => strings.liked_removed,
                    };
                    let undo = Some(self.undo_action(Command::Like(target, !on)));
                    if on {
                        self.toast_ok(text, undo);
                    } else {
                        self.toast_info(text, undo);
                    }
                    // Its album's cards are read again below.
                    if let LikeTarget::Track(t) = target {
                        let _ = self.single_follows_like(t, on);
                    }
                    self.refresh_liked(target, on, before);
                }
            }
            Command::CreatePlaylist(name) => {
                if self.log_err(nikgob_core::i18n::LibOp::Playlist.label_in(self.locale()), self.lib.create_playlist(&name)).is_some() {
                    self.library_edited(Held::Same, Vec::new());
                }
            }
            Command::RenamePlaylist(id, name) => {
                if self.log_err(nikgob_core::i18n::LibOp::Playlist.label_in(self.locale()), self.lib.rename_playlist(id, &name)).is_some() {
                    self.library_edited(Held::Same, Vec::new());
                    self.load_playlist(id);
                }
            }
            Command::DeletePlaylist(id) => {
                let before = self.library_tracks();
                if self.log_err(nikgob_core::i18n::LibOp::Playlist.label_in(self.locale()), self.lib.delete_playlist(id)).is_some() {
                    self.toast_ok(nikgob_core::i18n::dispatch_toasts_in(self.locale()).playlist_deleted, None);
                    self.library_edited(before, Vec::new());
                }
            }
            Command::AddToPlaylist(id, tracks) => {
                let before = self.library_tracks();
                // Only what it does not have yet: never a track twice.
                let (mut added, mut already) = (0, 0);
                if id == LIKED_PLAYLIST {
                    let mut seen = std::collections::HashSet::new();
                    let mut liked_ids = Vec::new();
                    for t in tracks.iter().filter(|t| seen.insert(**t)) {
                        if self.lib.is_liked(*t).unwrap_or(false) {
                            already += 1;
                        } else if self.lib.like(*t).is_ok() {
                            added += 1;
                            self.track_liked(*t, true);
                            liked_ids.push(*t);
                        }
                    }
                    if !liked_ids.is_empty() {
                        self.publish_liked_state(&liked_ids, None, None, true);
                    }
                } else if let Some(n) = self.log_err(nikgob_core::i18n::LibOp::Playlist.label_in(self.locale()), self.lib.playlist_add_missing(id, &tracks)) {
                    (added, already) = n;
                }
                let loc = self.locale();
                let name = if id == LIKED_PLAYLIST {
                    nikgob_core::i18n::nav_in(loc).liked.to_owned()
                } else {
                    self.lib
                        .get_playlist(id)
                        .ok()
                        .flatten()
                        .map_or_else(String::new, |p| p.name)
                };
                let msg = nikgob_core::i18n::dispatch_toasts::fmt_added_to_in(loc, &name, added, already);
                if added == 0 && already > 0 {
                    self.toast_info(msg, None);
                } else {
                    self.toast_ok(msg, None);
                }
                let releases = if id == LIKED_PLAYLIST { self.releases_of(&tracks) } else { Vec::new() };
                self.library_edited(before, releases);
                self.playlist_edited(id);
            }
            Command::RemoveFromPlaylist(id, track) => {
                let before = self.library_tracks();
                // The way back, in its toast.
                let mut undo = None;
                let loc = self.locale();
                if id == LIKED_PLAYLIST {
                    if self.log_err(nikgob_core::i18n::LibOp::Like.label_in(self.locale()), self.lib.unlike(track)).is_some() {
                        self.publish_liked_state(&[track], None, None, false);
                        // As `Command::ToggleLike` unliking does: the
                        // services hear of it, a single follows its song,
                        // and the open pages show it.
                        self.track_liked(track, false);
                        let _ = self.single_follows_like(track, false);
                        self.refresh_stream_page();
                        let text = nikgob_core::i18n::dispatch_toasts_in(loc).liked_removed.to_owned();
                        undo = Some((text, Command::Like(LikeTarget::Track(track), true)));
                    }
                } else if let Ok(entries) = self.lib.playlist_entries(id, 0, u32::MAX)
                    && let Some(at) = entries.iter().position(|e| e.track.id == track)
                    && self.log_err(nikgob_core::i18n::LibOp::Playlist.label_in(self.locale()), self.lib.playlist_remove(entries[at].entry.id)).is_some()
                {
                    let name = self.lib.get_playlist(id).ok().flatten().map_or_else(String::new, |p| p.name);
                    let text = nikgob_core::i18n::dispatch_toasts::fmt_removed_from_in(loc, &name);
                    undo = Some((text, Command::RestoreToPlaylist { playlist: id, track, at }));
                }
                self.load_playlist(id);
                let releases = if id == LIKED_PLAYLIST { self.releases_of(&[track]) } else { Vec::new() };
                self.library_edited(before, releases);
                self.playlist_edited(id);
                // The album of the song, when it is open, shows its heart.
                let open_release = self.state.read().release.as_ref().map(|r| r.card.id);
                if id == LIKED_PLAYLIST
                    && let Some(release) = self.lib.get_track(track).ok().flatten().and_then(|t| t.release_id)
                    && open_release == Some(release)
                {
                    self.load_release(release);
                }
                if let Some((text, cmd)) = undo {
                    let undo = self.undo_action(cmd);
                    self.toast_info(text, Some(undo));
                }
            }
            Command::RestoreToPlaylist { playlist, track, at } => {
                let before = self.library_tracks();
                if self.log_err(nikgob_core::i18n::LibOp::Playlist.label_in(self.locale()), self.lib.playlist_insert(playlist, track, at)).is_some() {
                    self.load_playlist(playlist);
                    self.library_edited(before, Vec::new());
                    self.playlist_edited(playlist);
                }
            }
            Command::MoveInPlaylist {
                playlist,
                track,
                to,
            } => {
                if let Ok(entries) = self.lib.playlist_entries(playlist, 0, u32::MAX)
                    && let Some(e) = entries.iter().find(|e| e.track.id == track)
                {
                    let _ = self.log_err(nikgob_core::i18n::LibOp::Playlist.label_in(self.locale()), self.lib.playlist_move(e.entry.id, to));
                }
                self.load_playlist(playlist);
            }
            Command::TrashTrack(t) => {
                let what = nikgob_core::i18n::dispatch_toasts_in(self.locale()).kind_track;
                self.delete_tracks(vec![t], what);
            }
            Command::UndoTrash(t) => self.restore_tracks(vec![t]),
            Command::TrashRelease(id) => {
                let ids = self.release_track_ids(id);
                let what = nikgob_core::i18n::dispatch_toasts_in(self.locale()).kind_album;
                self.delete_tracks(ids, what);
            }
            Command::AddWholeAlbum { id, on } => self.add_whole_album(id, on),
            Command::UndoWholeAlbum { id, mine, excluded } => {
                let before = self.library_tracks();
                let undo = nikgob_library::WholeUndo { mine, excluded };
                if self.log_err(nikgob_core::i18n::LibOp::Album.label_in(self.locale()), self.lib.undo_release_whole(id, &undo)).is_some() {
                    self.library_edited(before, vec![id]);
                    self.album_changed(id);
                }
            }
            Command::AlbumVersions { id, on } => {
                // On is kept for the album (karaoke plays only so); off
                // only against the setting.
                let versions = self.album_rules().versions_choice(on);
                if self.log_err(nikgob_core::i18n::LibOp::Album.label_in(self.locale()), self.lib.set_release_versions(id, versions)).is_some() {
                    self.album_changed(id);
                }
            }
            Command::TrackInLibrary { track, on } => self.track_in_library(track, Some(on), None),
            Command::TrackLibraryRestore { track, put, choice } => {
                self.track_in_library(track, None, Some(nikgob_library::TrackLibraryWas { put, choice }));
            }
            Command::AlbumTrackMine { release, track, mine } => self.album_track_mine(release, track, mine),
            Command::AlbumTrackChoice { release, track, choice } => {
                let before = self.library_tracks();
                if self.log_err(nikgob_core::i18n::LibOp::Album.label_in(self.locale()), self.lib.set_track_choice(release, track, choice)).is_some() {
                    self.library_edited(before, vec![release]);
                    self.album_changed(release);
                }
            }
            Command::RestoreTracks(ids) => self.restore_tracks(ids),
            Command::DeleteForever(ids) => self.purge_tracks(ids),
            Command::DeleteReleaseForever(id) => {
                let ids = self.release_track_ids(id);
                self.purge_tracks(ids);
            }
            Command::EmptyTrash => self.empty_trash(),
            Command::LoadTrash => self.load_trash(),
            Command::LoadDownloaded => self.load_downloaded(0, import::DOWNLOADED_PAGE),
            Command::LoadMoreDownloaded => self.load_downloaded(self.downloaded_shown(), import::DOWNLOADED_PAGE),
            Command::SetPlaylistCoverMode(id, mode) => self.set_playlist_cover_mode(id, mode),
            Command::ImportFiles(paths) => self.import_paths(paths),
            Command::ImportFolder(dir) => {
                if dir.as_os_str().is_empty() {
                    log::warn!("import: ignoring empty folder path");
                } else if self.is_managed_import_root(&dir) {
                    log::warn!("import: refusing to import managed directory {}", dir.display());
                } else {
                    self.import_paths(vec![dir]);
                }
            }
            Command::MergeEditions(id) => self.merge_editions(id),
            Command::KeepEditionsApart(id) => self.keep_editions_apart(id),
            Command::ConfirmChoice { id, option } if id & api::API_CONFIRM_ID != 0 => self.api_confirm(id, option),
            Command::ConfirmChoice { id, option } if id & replica::REPLICA_ID != 0 => self.replica_choice(id, option),
            Command::ConfirmChoice { id, option } if id & streams::WISH_ID != 0 => {
                self.wish_confirm(id, option);
            }
            Command::ConfirmChoice { id, option } if id & IMPORT_ID != 0 => {
                self.confirm_choice(id, option);
            }
            Command::ConfirmChoice { id, .. } if id & quality::QUALITY_ID != 0 => {
                // A fakes card is answered song by song (`ConfirmPicked`),
                // never as a whole.
                log::warn!("quality: a whole fakes card answered, ignored");
            }
            Command::ConfirmPicked { id, sources, accept } if id & quality::QUALITY_ID != 0 => {
                self.quality_picked(sources, accept);
            }
            Command::ConfirmChoice { id, option } if id & same_audio::SAME_AUDIO_ID != 0 => {
                self.same_audio_choice(id, option);
            }
            Command::ConfirmPicked { .. } => {
                log::warn!("picked songs of an unknown card");
            }
            Command::WrongFile(track) => self.wrong_file(track, None),
            Command::UndoWrongFile(track) => self.undo_wrong_file(track),
            Command::FindBetter(track) => {
                if !self.stream_only_downloads {
                    self.find_better(track);
                }
            }
            Command::TrackInfo(track) => self.track_info(track),
            Command::FindBetterAlbum(release) => {
                if !self.stream_only_downloads {
                    self.find_better_album(release);
                }
            }
            Command::UndoBetterAlbum(release) => {
                if !self.stream_only_downloads {
                    self.undo_better_album(release);
                }
            }
            Command::RefreshReleaseCover(release) => self.refresh_release_cover(release),
            Command::RefreshStreamAlbumCover(album) => self.refresh_stream_album_cover(album),
            Command::FakeToMp3(track) => self.fake_to_mp3(track),
            Command::UndoFakeToMp3(pairs) => self.undo_fake_to_mp3(pairs),
            Command::RecordingApart(track) => self.recording_apart(track),
            Command::RestoreConvertedFlac => self.restore_converted_flac(),
            Command::LoadLibrary => {
                self.storage_changed();
                self.quality.kick();
                self.load_library();
            }
            Command::DownloadsShown(shown) => self.torrents.shown = shown,
            Command::LoadTracks {
                offset,
                limit,
                sort,
            } => self.load_tracks(offset, limit, sort),
            Command::FilterTracks(q) => self.filter_tracks(&q),
            Command::SortReleases(sort) => {
                self.publish(|s| s.library.release_sort = sort);
                self.load_library();
            }
            Command::LoadRelease(id) => self.load_release(id),
            Command::LoadArtist(id) => self.load_artist(id),
            Command::LoadWorld(key) => self.load_world(&key),
            Command::LoadPlaylist(id) => {
                self.load_playlist(id);
                if !self.effective_offline() {
                    self.sync_on_open(id);
                }
            }
            Command::LoadHome => self.load_home(),
            Command::LoadStats(period) => self.load_stats(period),
            Command::LoadHistory => self.load_history(),
            Command::SetNetworkOnline(online) => {
                let was_offline = self.effective_offline();
                let next_net = !online;
                if self.state.read().network_offline != next_net {
                    self.publish(|s| s.network_offline = next_net);
                }
                if was_offline != self.effective_offline() {
                    self.offline_state_changed();
                }
            }
            Command::SetNetworkMetered(metered) => {
                let was_low = self.effective_low_bandwidth();
                if self.state.read().network_metered != metered {
                    self.publish(|s| s.network_metered = metered);
                }
                if was_low != self.effective_low_bandwidth() {
                    self.low_bandwidth_state_changed();
                }
            }
            Command::MeshPicturesSynced => self.on_mesh_pictures_synced(),
            Command::HomeMore(row) => self.home_more(row),
            Command::HomeMoreFeed => self.home_more_feed(),
            Command::Search(q) => self.search(q),
            Command::SearchPlaylistTracks(q) => self.search_playlist_tracks(q),
            Command::SetPrefs(p) => self.set_prefs(p),
            Command::SetPref(patch) => {
                let mut p = self.state.read().prefs.clone();
                patch.apply(&mut p);
                self.set_prefs(Box::new(p));
                if let nikgob_view::PrefPatch::HideMix(m) = patch {
                    self.mix_hidden(m);
                }
            }
            Command::MoveMastersDir(dir) => {
                if !self.stream_only_downloads {
                    self.move_masters_dir(dir);
                }
            }
            Command::SetIndexer { url, api_key } => {
                if !self.stream_only_downloads {
                    self.set_indexer(url, api_key);
                }
            }
            Command::SetSoulseek(form) => {
                if !self.stream_only_downloads {
                    self.set_soulseek(form);
                }
            }
            Command::SetSoulseekShare { share, upload_limit_kbps } => {
                if !self.stream_only_downloads {
                    self.set_soulseek_share(share, upload_limit_kbps);
                }
            }
            Command::SetSoulseekSlots(n) => {
                if !self.stream_only_downloads {
                    self.set_soulseek_slots(n);
                }
            }
            Command::CheckIndexer { url, api_key } => {
                if !self.stream_only_downloads {
                    self.check_indexer(url, api_key);
                }
            }
            Command::DismissToast(id) => {
                self.publish(|s| s.toasts.retain(|t| t.id != id));
            }
            Command::OpenTagEditor(t) => self.open_tag_editor(t),
            Command::LookupTags { track, query } => self.lookup_tags(track, query),
            Command::SaveTags { track, tags } => self.save_tags(track, tags),
            Command::CloseTagEditor => self.publish(|s| s.tag_editor = Default::default()),
            Command::SetPlaylistCover(id, path) => self.set_playlist_cover(id, path),
            Command::SetMetadata { contact, acoustid_key } => self.set_metadata(contact, acoustid_key),
            Command::SetLastfmKey(key) => self.set_lastfm_key(&key),
            Command::SetLastfmSecret(secret) => self.set_lastfm_secret(&secret),
            Command::LastfmAuthStart => self.lastfm_auth_start(),
            Command::LastfmAuthFinish => self.lastfm_auth_finish(),
            Command::LastfmLogout => self.lastfm_logout(),
            Command::SetListenbrainzToken(token) => self.set_listenbrainz_token(&token),
            Command::OpenUrl(url) => self.open_url(url),
            Command::OpenSourcesConfig => {
                if !self.stream_only_downloads {
                    self.open_sources_config();
                }
            }
            Command::RealCovers(urls) => self.real_covers_wanted(urls),
            Command::SearchTorrents(q) => {
                if !self.stream_only_downloads {
                    self.search_torrents(q);
                }
            }
            c @ (Command::DownloadTorrent { .. }
            | Command::ListTorrentFiles(_)
            | Command::CloseTorrentFiles
            | Command::CleanSeeding
            | Command::AddTorrentFile(_)
            | Command::AddMagnet(_)
            | Command::PauseJob(..)
            | Command::CancelJob(_)) => self.torrent_command(c),
            Command::ConfirmChoice { .. } => {
                log::warn!("confirm choice for an unknown item");
            }
            Command::SaveTrackFromYoutube(track) => self.save_track_from_youtube(track),
            Command::SaveReleaseFromYoutube(release) => self.save_release_from_youtube(release),
            Command::SaveStreamFromYoutube(tracks) => self.save_stream_from_youtube(&tracks),
            c @ (Command::StreamLogin { .. }
            | Command::StreamLogout(_)
            | Command::RetryStreamAudio(_)
            | Command::Soloist(_)
            | Command::SetStreamSecrets { .. }
            | Command::SetSearchSources(_)
            | Command::LoadStream(_)
            | Command::PlayStreamTracks { .. }
            | Command::PlaySearch { .. }
            | Command::PlayStreamAlbum { .. }
            | Command::PlayStreamPlaylist { .. }
            | Command::PlayStreamNext(_)
            | Command::EnqueueStream(_)
            | Command::PlayStreamAlbumNext(_)
            | Command::EnqueueStreamAlbum(_)
            | Command::PlayStreamPlaylistNext(_)
            | Command::EnqueueStreamPlaylist(_)
            | Command::PlayStreamArtist(_)
            | Command::PlayStreamArtistNext(_)
            | Command::EnqueueStreamArtist(_)
            | Command::LikeStream { .. }
            | Command::StreamInLibrary { .. }
            | Command::LikeStreamAlbum { .. }
            | Command::DownloadStream { .. }
            | Command::DownloadStreamAlbum(_)
            | Command::DownloadTracks(_)
            | Command::DownloadPlaylist(_)
            | Command::DownloadRelease(_)
            | Command::DownloadWholeRelease(_)
            | Command::FollowStreamPlaylist(_)
            | Command::AddStreamToPlaylist(..)
            | Command::AddStreamAlbumToPlaylist(..)
            | Command::Share(_)
            | Command::LoadWishlist
            | Command::WishlistDownload(_)
            | Command::WishlistDismiss(_)
            | Command::WishlistRestore(_)
            | Command::WishlistUndoDismiss { .. }
            | Command::WishlistRetry(_)
            | Command::WishlistRetryAll
            | Command::WishlistSaveFromYoutube(_)
            | Command::WishlistAttach { .. }
            | Command::ImportFromService(_)
            | Command::ImportExportFiles(_)
            | Command::PreviewExportFiles(_)
            | Command::CommitExportFiles { .. }
            | Command::CloseExportPreview
            | Command::ClearStreamCache
            | Command::WindowState { .. }
            | Command::PlayFromYoutube
            | Command::SetPlaylistSync { .. }
            | Command::LoadDiscography(_)
            | Command::FindSong { .. }
            | Command::CloseFindSong
            | Command::ReplaceTrack { .. }
            | Command::UndoReplace(_)) => {
                if let Some(c) = self.stream_command(c) {
                    log::warn!("unhandled {c:?}");
                }
            }
            c @ (Command::PlayMix { .. }
            | Command::StartRadio { .. }
            | Command::RecFeedback { .. }
            | Command::Dislike { .. }
            | Command::RefreshMix { .. }
            | Command::PlayBlend { .. }
            | Command::PlayWave { .. }
            | Command::SetWave(_)
            | Command::OtherVibe
            | Command::DownloadMix { .. }
            | Command::PlayMixNext { .. }
            | Command::EnqueueMix { .. }) => {
                if let Some(c) = self.recs_command(c) {
                    log::warn!("unhandled {c:?}");
                }
            }
            c @ (Command::SetDuck { .. } | Command::ClearDuck { .. }) => self.duck_command(c),
            Command::SetOutputDevice(device) => self.set_output_device(device),
            c @ (Command::SetApiEnabled(_)
            | Command::SetApiAccess(_)
            | Command::SetApiPort(_)
            | Command::ApiCreateToken(_)
            | Command::ApiRevokeToken(_)
            | Command::ApiRestoreToken(_)
            | Command::ApiSyncGuestTokens(_)
            | Command::ApiStatus { .. }
            | Command::ApiTokensUsed(_)
            | Command::ApiRun { .. }
            | Command::ApiShuffle(_)
            | Command::ApiShare { .. }
            | Command::ApiReadTags { .. }
            | Command::ApiRetag { .. }
            | Command::ApiTrash { .. }
            | Command::ApiSourceSearch { .. }
            | Command::ApiConfirmDownload { .. }
            | Command::ApiKnow(_)
            | Command::ApiCreatePlaylist { .. }
            | Command::McpPairRequest(_)
            | Command::ApproveMcpPair { .. }
            | Command::DenyMcpPair { .. }
            | Command::McpApprovalRequest(_)
            | Command::ApproveMcpAction { .. }
            | Command::DenyMcpAction { .. }) => self.api_command(c),
            c @ (Command::MeshSetEnabled(_)
            | Command::MeshPairNearby { .. }
            | Command::MeshCreateInvite { .. }
            | Command::MeshCancelInvite
            | Command::MeshJoin { .. }
            | Command::MeshAdmitJoinTicket { .. }
            | Command::MeshSyncRingKey
            | Command::MeshLeaveAndJoin { .. }
            | Command::MeshMergeInto { .. }
            | Command::MeshRotateKey
            | Command::MeshLeave
            | Command::ClearPendingMeshJoin { .. }
            | Command::MeshRename { .. }
            | Command::MeshForget { .. }
            | Command::MeshSetProfile { .. }
            | Command::MeshSetScope { .. }
            | Command::MeshCheckPeerUpdate(_)
            | Command::MeshInstallPeerUpdate(_)
            | Command::MeshSetPeerAutoUpdate { .. }
            | Command::MeshPeerUpdateResult { .. }
            | Command::MeshUpdate(_)
            | Command::MeshRestore { .. }
            | Command::MeshClearPairing
            | Command::MeshForgetFailed { .. }
            | Command::MeshSetKeepMasters(_)
            | Command::MeshSetPins { .. }
            | Command::MeshPauseTransfer { .. }
            | Command::MeshForgetAnswer { .. }
            | Command::MeshSetSync { .. }
            | Command::MeshSyncReport { .. }) => self.mesh_command(c),
            c @ (Command::OutputTransfer { .. }
            | Command::OutputAttach { .. }
            | Command::OutputPull { .. }
            | Command::OutputDetach
            | Command::OutputContinueHere
            | Command::OutputUndoTransfer
            | Command::ApiSnapshot { .. }
            | Command::ApiLoad { .. }
            | Command::ConnectRun { .. }
            | Command::ConnectReport(_)
            | Command::ApiTransfer { .. }) => self.connect_command(c),
            Command::ReplicaRechecked { card, ok, counts, failed } => self.replica_rechecked(card, ok, counts, failed),
            Command::ReplicaUndoTrash { ids } => self.replica_undo(ids),
            Command::ReplicaCopiesChanged => self.replica_soon(),
            Command::ReplicaFileKept => {
                self.storage_changed();
                self.quality.kick();
            }
            Command::PurgeLossless { masters, convert_tracks } => self.purge_lossless(masters, convert_tracks),
            Command::CleanStorage(what) => self.clean_storage(what),
            Command::RefreshStorage => self.refresh_storage(),
            Command::CheckForUpdates { manual } => self.check_for_updates(manual),
            Command::SetAutoUpdate(enabled) => self.set_auto_update(enabled),
            Command::InstallUpdateNow => self.install_update_now(),
            Command::StartUpdateDownload => self.start_update_download(),
            Command::InstallReadyUpdate => self.install_ready_update(),
            Command::DismissUpdate { skip_version } => self.dismiss_update(skip_version),
            Command::UpdateInstallFailed(reason) => self.update_install_failed(reason),
            Command::CloudBackupSetEnabled(on) => self.cloud_set_enabled(on),
            Command::CloudBackupSetProvider(p) => self.cloud_set_provider(p),
            Command::CloudBackupGDriveSignIn { client_id, client_secret } => self.cloud_gdrive_sign_in(client_id, client_secret),
            Command::CloudBackupGDriveCancelSignIn => self.cloud_gdrive_cancel_sign_in(),
            Command::CloudBackupGDriveDisconnect => self.cloud_gdrive_disconnect(),
            Command::CloudBackupSetRcloneRemote(r) => self.cloud_set_rclone_remote(r),
            Command::CloudBackupSetUploadLimit(kbps) => self.cloud_set_upload_limit(kbps),
            Command::CloudBackupSyncNow => self.cloud_backup_sync_now(),
            Command::CloudBackupCancel => self.cloud_backup_cancel(),
            Command::CloudBackupRestore { hash } => self.cloud_backup_restore(hash),
            Command::ApproveTvPair { code, remote, target_host } => self.approve_tv_pair(code, remote, target_host),
            Command::ClearTvPair => self.clear_tv_pair(),
            Command::SetLogUploadKey(key) => self.set_log_upload_key(key),
            Command::ExportLogsUpload => self.export_logs_upload(),
            Command::ExportLogsSave(target) => self.export_logs_save(target),
            Command::KaraokeToggle => self.karaoke_toggle(),
            Command::KaraokeSetVocal(level) => self.karaoke_set_vocal(level),
            Command::KaraokeSetSolo(solo) => self.karaoke_set_solo(solo),
            Command::KaraokeSetScope(scope) => self.karaoke_set_scope(scope),
            Command::KaraokeOff => self.karaoke_off(),
            Command::KaraokeRetryCurrent => self.karaoke_retry_current(),
            Command::KaraokeClearCache => self.karaoke_clear_cache(),
            Command::KaraokeSetSaved(saved) => self.karaoke_set_saved(saved),
            Command::KaraokePrepareTrack(track) => self.karaoke_prepare_track(track),
            Command::KaraokeUnloadModel => self.karaoke_unload_model(),
            Command::StemOffloadReport(report) => self.stem_offload_report(*report),
            Command::ApiKaraokePrepare { track, pref, audio_override, reply } => {
                self.api_karaoke_prepare(track, pref, audio_override, reply);
            }
            Command::ApiKaraokeStatus { track, pref, reply } => {
                self.api_karaoke_status(track, pref, reply);
            }
            Command::ApiKaraokeCancel(track) => self.api_karaoke_cancel(track),
            Command::ReplicaRecheck { .. } => log::warn!("replica: a recheck goes to the mesh, not to the worker"),
        }
    }

    /// Plays the full library track list matching `sort`, optional `filter`,
    /// and current offline / downloaded-only state without truncating to the
    /// UI's ~200-row scroll window.
    fn play_library_tracks(
        &mut self,
        start: Option<TrackId>,
        sort: nikgob_view::TrackSort,
        filter: Option<&str>,
        shuffle: bool,
    ) {
        let only_local = self.effective_offline() || self.state.read().prefs.library_only_downloaded;
        let ids: Vec<TrackId> = match filter.map(str::trim).filter(|q| !q.is_empty()) {
            Some(q) => self
                .log_err(nikgob_core::i18n::LibOp::TrackFilter.label_in(self.locale()), self.lib.search(q, 10_000))
                .map(|r| r.tracks)
                .unwrap_or_default()
                .into_iter()
                .filter(|t| t.is_downloaded() || !only_local)
                .map(|t| t.id)
                .collect(),
            None => {
                let key = match sort {
                    nikgob_view::TrackSort::Artist => nikgob_library::Sort::asc(nikgob_library::TrackSortKey::Artist),
                    nikgob_view::TrackSort::Title => nikgob_library::Sort::asc(nikgob_library::TrackSortKey::Title),
                    nikgob_view::TrackSort::Album => nikgob_library::Sort::asc(nikgob_library::TrackSortKey::Album),
                    nikgob_view::TrackSort::Added => nikgob_library::Sort::desc(nikgob_library::TrackSortKey::Added),
                    nikgob_view::TrackSort::Duration => nikgob_library::Sort::asc(nikgob_library::TrackSortKey::Duration),
                };
                self.log_err(
                    nikgob_core::i18n::LibOp::Tracks.label_in(self.locale()),
                    self.lib.track_ids_filtered(key, track_filter(only_local)),
                )
                .unwrap_or_default()
            }
        };
        if ids.is_empty() {
            if self.effective_offline() {
                self.toast_err(nikgob_core::i18n::mobile_in(self.locale()).offline_cannot_play_toast, None);
            } else {
                self.toast_nothing_to_play();
            }
            return;
        }
        let start_idx = start.and_then(|s| ids.iter().position(|&id| id == s));
        if shuffle {
            self.queue.shuffle = true;
        }
        self.play_tracks(&ids, start_idx, nikgob_view::QueueOrigin::Library);
    }

    /// A track was liked / unliked here: the services hear about it, and a
    /// new like of a track without a file starts its download.
    /// A like / unlike of a track: to its services, and to «Хочу скачать».
    /// True when the like put the track there.
    pub(crate) fn track_liked(&mut self, track: TrackId, on: bool) -> bool {
        self.push_like(track, on);
        let wished = if on {
            self.wish_for_like(track, nikgob_core::model::WishlistOrigin::Like)
        } else {
            self.wish_drop_unstarted(track);
            false
        };
        self.publish_wishlist();
        self.wish_tick();
        wished
    }

    /// True if `dir` is one of the player's own managed roots (`library_dir`,
    /// `trash_dir`, `downloads_dir`, `masters_dir`) or a subfolder inside them,
    /// which must never be imported recursively as a manual folder.
    fn is_managed_import_root(&self, dir: &std::path::Path) -> bool {
        let Some(svc) = &self.import else {
            return false;
        };
        let cfg = svc.config();
        let masters = cfg.masters_dir();
        let norm = |p: &std::path::Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let picked = norm(dir);
        [
            cfg.library_dir.as_path(),
            cfg.trash_dir.as_path(),
            cfg.downloads_dir.as_path(),
            masters.as_path(),
        ]
        .into_iter()
        .any(|managed| {
            let m = norm(managed);
            picked == m || picked.starts_with(&m)
        })
    }
}

/// Default-deny allowlist of commands permitted for Guest API actors and
/// devices with `mesh.this.scope == MeshScope::Guest`.
///
/// Any new [`Command`] variant is automatically denied for guests until
/// explicitly reviewed and added here.
pub(crate) fn guest_allowed(c: &Command) -> bool {
    match c {
        // Playback, transport, volume, ducking, and local queue management.
        Command::TogglePlay
        | Command::Play
        | Command::Pause
        | Command::Next
        | Command::Previous
        | Command::Seek(_)
        | Command::SeekBy(_)
        | Command::SleepTimer(_)
        | Command::SetVolume(_)
        | Command::ToggleMute
        | Command::ToggleShuffle
        | Command::CycleRepeat
        | Command::PlayRelease { .. }
        | Command::PlayReleaseWhole { .. }
        | Command::PlayReleaseMine { .. }
        | Command::PlayArtist { .. }
        | Command::PlayTracks { .. }
        | Command::PlayLibraryTracks { .. }
        | Command::PlayAll { .. }
        | Command::PlayNext(_)
        | Command::Enqueue(_)
        | Command::PlayReleaseNext(_)
        | Command::EnqueueRelease(_)
        | Command::PlayArtistNext(_)
        | Command::EnqueueArtist(_)
        | Command::PlayQueueEntry(_)
        | Command::RemoveFromQueue(_)
        | Command::MoveInQueue { .. }
        | Command::ClearQueue
        | Command::UndoClearQueue
        | Command::PlayStreamTracks { .. }
        | Command::PlaySearch { .. }
        | Command::PlayStreamAlbum { .. }
        | Command::PlayStreamPlaylist { .. }
        | Command::PlayStreamNext(_)
        | Command::EnqueueStream(_)
        | Command::PlayStreamAlbumNext(_)
        | Command::EnqueueStreamAlbum(_)
        | Command::PlayStreamPlaylistNext(_)
        | Command::EnqueueStreamPlaylist(_)
        | Command::PlayStreamArtist(_)
        | Command::PlayStreamArtistNext(_)
        | Command::EnqueueStreamArtist(_)
        | Command::SetDuck { .. }
        | Command::ClearDuck { .. }
        | Command::KaraokeToggle
        | Command::KaraokeSetVocal(_)
        | Command::KaraokeSetSolo(_)
        | Command::KaraokeSetScope(_)
        | Command::KaraokeOff
        | Command::KaraokeRetryCurrent
        | Command::ApiShuffle(_) => true,

        // Non-Liked playlists only (Liked Songs are private to the owner).
        Command::PlayPlaylist { id, .. }
        | Command::PlayPlaylistNext(id)
        | Command::EnqueuePlaylist(id)
        | Command::LoadPlaylist(id) => *id != LIKED_PLAYLIST,

        // Read-only browsing, search, and non-mutating UI helpers.
        // (`LoadDiscography` runs read-only without SQLite writes in Guest mode;
        // `OpenUrl` explicitly guards `LIKED_PLAYLIST` and `TvPair` in Guest mode.)
        Command::LoadLibrary
        | Command::LoadTracks { .. }
        | Command::FilterTracks(_)
        | Command::SortReleases(_)
        | Command::LoadRelease(_)
        | Command::LoadArtist(_)
        | Command::LoadWorld(_)
        | Command::LoadHome
        | Command::LoadDownloaded
        | Command::LoadMoreDownloaded
        | Command::HomeMore(_)
        | Command::HomeMoreFeed
        | Command::Search(_)
        | Command::SearchPlaylistTracks(_)
        | Command::SetSearchSources(_)
        | Command::LoadStream(_)
        | Command::LoadDiscography(_)
        | Command::TrackInfo(_)
        | Command::RealCovers(_)
        | Command::DismissToast(_)
        | Command::WindowState { .. }
        | Command::DownloadsShown(_)
        | Command::DevProfile(_)
        | Command::ClearStreamCache
        | Command::CloseTagEditor
        | Command::CloseTorrentFiles
        | Command::CloseExportPreview
        | Command::CloseFindSong
        | Command::ClearCraft
        | Command::CancelCraft
        | Command::ClearTvPair
        | Command::Share(_)
        | Command::OpenUrl(_) => true,

        // Safe Mesh ring recovery/exit actions for a Guest device.
        Command::MeshLeave
        | Command::MeshLeaveAndJoin { .. }
        | Command::MeshSyncRingKey
        | Command::MeshClearPairing
        | Command::ClearPendingMeshJoin { .. } => true,

        // Internal runtime / platform / service lifecycle events (must continue
        // working on a local Guest device; `ApiRun` re-checks each inner command).
        Command::SetNetworkOnline(_)
        | Command::SetNetworkMetered(_)
        | Command::MeshPicturesSynced
        | Command::MeshUpdate(_)
        | Command::MeshSyncReport { .. }
        | Command::MeshForgetFailed { .. }
        | Command::ApiStatus { .. }
        | Command::ApiTokensUsed(_)
        | Command::ApiRun { .. }
        | Command::ApiKnow(_)
        | Command::ApiShare { .. }
        | Command::ApiReadTags { .. }
        | Command::ConnectReport(_)
        | Command::StemOffloadReport(_)
        | Command::ReplicaRechecked { .. }
        | Command::ReplicaCopiesChanged
        | Command::ReplicaFileKept
        | Command::CheckForUpdates { .. }
        | Command::StartUpdateDownload
        | Command::InstallReadyUpdate
        | Command::DismissUpdate { .. }
        | Command::UpdateInstallFailed(_) => true,

        _ => false,
    }
}

/// Commands blocked for Guest actors and devices with `mesh.this.scope == MeshScope::Guest`.
pub(crate) fn guest_blocked(c: &Command) -> bool {
    !guest_allowed(c)
}

#[cfg(test)]
mod guest_tests {
    use super::*;
    use nikgob_core::model::{ArtistId, PlaylistId, ReleaseId};

    #[test]
    fn guest_blocks_mutations_and_admin_commands_by_default_while_allowing_playback_and_safe_navigation() {
        let t = TrackId::new();
        let r = ReleaseId::new();
        let a = ArtistId::new();
        let p = PlaylistId::new();

        // Library, playlists, taste, downloads, lyrics, speed, prefs, logs.
        assert!(guest_blocked(&Command::Like(LikeTarget::Track(t), true)));
        assert!(guest_blocked(&Command::CreatePlaylist("x".into())));
        assert!(guest_blocked(&Command::AddToPlaylist(p, vec![t])));
        assert!(guest_blocked(&Command::TrashTrack(t)));
        assert!(guest_blocked(&Command::TrashRelease(r)));
        assert!(guest_blocked(&Command::EmptyTrash));
        assert!(guest_blocked(&Command::Dislike { track: t, dislike: true, sure: true, relike: false }));
        assert!(guest_blocked(&Command::DownloadTracks(vec![t])));
        assert!(guest_blocked(&Command::DownloadPlaylist(p)));
        assert!(guest_blocked(&Command::SaveTrackFromYoutube(t)));
        assert!(guest_blocked(&Command::SaveReleaseFromYoutube(r)));
        assert!(guest_blocked(&Command::SaveOwnLyrics { track: t, lines: Vec::new(), timed: false }));
        assert!(guest_blocked(&Command::PlayWave { preset: None }));
        assert!(guest_blocked(&Command::PlayMix { id: nikgob_view::MixId::Daily }));
        assert!(guest_blocked(&Command::PlayPlaylist { id: LIKED_PLAYLIST, start: None, shuffle: false }));
        assert!(guest_blocked(&Command::PlayPlaylistNext(LIKED_PLAYLIST)));
        assert!(guest_blocked(&Command::EnqueuePlaylist(LIKED_PLAYLIST)));
        assert!(guest_blocked(&Command::LoadPlaylist(LIKED_PLAYLIST)));
        assert!(guest_blocked(&Command::LoadStats(nikgob_view::StatsPeriod::Month)));
        assert!(guest_blocked(&Command::LoadHistory));
        assert!(guest_blocked(&Command::LoadTrash));
        assert!(guest_blocked(&Command::SetTrackSpeed { track: t, variant: nikgob_view::SpeedVariant::Fast }));
        assert!(guest_blocked(&Command::SetOutputDevice(None)));
        assert!(guest_blocked(&Command::SetPref(nikgob_view::PrefPatch::Edit {
            before: Box::new(nikgob_view::Prefs::default()),
            after: Box::new(nikgob_view::Prefs::default()),
        })));

        // Privileged API, Mesh, Streaming auth, Cloud backup, TV pairing, Connect, Logs commands.
        assert!(guest_blocked(&Command::SetApiEnabled(true)));
        assert!(guest_blocked(&Command::SetApiAccess(nikgob_view::ApiAccess::Network)));
        assert!(guest_blocked(&Command::SetApiPort(47210)));
        assert!(guest_blocked(&Command::ApiCreateToken(nikgob_view::ApiNewToken {
            id: "id".into(),
            name: "pwn".into(),
            preset: nikgob_view::ApiPreset::Full,
            actor: nikgob_view::ApiActor::Owner,
            hash: "00".repeat(32),
        })));
        assert!(guest_blocked(&Command::ApiRevokeToken("id".into())));
        assert!(guest_blocked(&Command::ApproveMcpPair { id: "r1".into(), scope: nikgob_view::McpScope::Owner }));
        assert!(guest_blocked(&Command::ApproveMcpAction { id: "ap_1".into() }));
        assert!(guest_blocked(&Command::DenyMcpAction { id: "ap_1".into() }));
        assert!(!guest_blocked(&Command::PlayLibraryTracks {
            start: Some(t),
            sort: nikgob_view::TrackSort::Artist,
            filter: None,
            shuffle: false,
        }));
        assert!(!guest_blocked(&Command::SearchPlaylistTracks("kino".into())));
        assert!(guest_blocked(&Command::MeshSetScope { node_id: "self".into(), scope: nikgob_view::MeshScope::Owner }));
        assert!(guest_blocked(&Command::MeshForget { node_id: "peer".into() }));
        assert!(guest_blocked(&Command::MeshCreateInvite { scope: nikgob_view::MeshScope::Owner }));
        assert!(guest_blocked(&Command::MeshSetEnabled(false)));
        assert!(guest_blocked(&Command::MeshRename { node_id: None, name: "X".into() }));
        assert!(guest_blocked(&Command::MeshRotateKey));
        assert!(guest_blocked(&Command::MeshCheckPeerUpdate("pi".into())));
        assert!(guest_blocked(&Command::MeshInstallPeerUpdate("pi".into())));
        assert!(guest_blocked(&Command::MeshSetPeerAutoUpdate { node_id: "pi".into(), enabled: true }));
        assert!(guest_blocked(&Command::SetAutoUpdate(true)));
        assert!(guest_blocked(&Command::InstallUpdateNow));
        assert!(guest_blocked(&Command::MeshAdmitJoinTicket { ticket: "nkj1".into(), scope: nikgob_view::MeshScope::Guest }));
        assert!(guest_blocked(&Command::StreamLogin {
            service: nikgob_core::streaming::Service::Youtube,
            input: nikgob_core::streaming::LoginInput::Playback,
        }));
        assert!(guest_blocked(&Command::StreamLogout(nikgob_core::streaming::Service::Youtube)));
        assert!(guest_blocked(&Command::CloudBackupSetEnabled(true)));
        assert!(guest_blocked(&Command::CloudBackupSyncNow));
        assert!(guest_blocked(&Command::ApproveTvPair { code: "123456".into(), remote: false, target_host: None }));
        assert!(guest_blocked(&Command::OutputTransfer { node_id: Some("pc".into()) }));
        assert!(guest_blocked(&Command::ExportLogsUpload));
        assert!(guest_blocked(&Command::SetLogUploadKey("secret".into())));
        assert!(guest_blocked(&Command::KaraokeClearCache));
        assert!(guest_blocked(&Command::CleanStorage(nikgob_view::StorageCleanup::AllCaches)));
        assert!(guest_blocked(&Command::RefreshStorage));
        assert!(guest_blocked(&Command::KaraokeSetSaved(true)));
        assert!(guest_blocked(&Command::KaraokePrepareTrack(t)));
        assert!(guest_blocked(&Command::KaraokeUnloadModel));

        // Allowed playback, navigation, read-only discography, and safe Mesh recovery/exit.
        assert!(!guest_blocked(&Command::PlayPlaylist { id: p, start: None, shuffle: false }));
        assert!(!guest_blocked(&Command::LoadPlaylist(p)));
        assert!(!guest_blocked(&Command::PlayArtist { id: a, shuffle: false }));
        assert!(!guest_blocked(&Command::LoadDiscography(a)));
        assert!(!guest_blocked(&Command::TogglePlay));
        assert!(!guest_blocked(&Command::Next));
        assert!(!guest_blocked(&Command::SetVolume(0.5)));
        assert!(!guest_blocked(&Command::PlayNext(vec![t])));
        assert!(!guest_blocked(&Command::Search("kino".into())));
        assert!(!guest_blocked(&Command::LoadRelease(r)));
        assert!(!guest_blocked(&Command::OpenUrl("https://open.spotify.com/track/123".into())));
        assert!(!guest_blocked(&Command::MeshSyncRingKey));
        assert!(!guest_blocked(&Command::MeshLeaveAndJoin { ticket: "nkm1".into() }));
        assert!(guest_blocked(&Command::MeshMergeInto { ticket: "nkm1".into() }));
        assert!(!guest_blocked(&Command::MeshLeave));
        assert!(!guest_blocked(&Command::ClearPendingMeshJoin { seq: 1 }));
        assert!(!guest_blocked(&Command::MeshUpdate(Box::new(nikgob_view::MeshSnapshot::default()))));
        assert!(!guest_blocked(&Command::SetNetworkOnline(true)));
    }
}
