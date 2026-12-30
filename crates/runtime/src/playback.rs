use super::*;

use nikgob_core::model::{EndReason, Event, EventMeta, EventOrigin, EventType, PlaylistId, SourceId, SourceKind};
use nikgob_core::streaming::Service as StreamKind;
use nikgob_view::LIKED_PLAYLIST;

/// Remaining playback duration threshold below which a deferred remote next
/// track becomes eligible for gapless handover.
const REMOTE_NEXT_REMAINING: Duration = Duration::from_secs(35);
/// Elapsed playback position after which a deferred remote next track becomes
/// eligible for gapless handover even on long tracks.
const REMOTE_NEXT_AFTER: Duration = Duration::from_secs(15);
/// Safety-net timeout before an unconfirmed audible-transport `pause()` or
/// `resume()` reconciles `Worker::status` to the requested state.
const TRANSPORT_RECONCILE: Duration = Duration::from_millis(1000);

/// An unconfirmed audible-transport play/pause transition waiting on the audio
/// engine's DAC-timed `Paused`/`Resumed` event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PendingTransport {
    Pause,
    Resume,
}

/// Tracks pending audible-transport transitions separately from `Worker::status`
/// so rapid `TogglePlay`/`Play`/`Pause` commands always flip from the user's
/// latest intent while `status` remains locked to audible sound.
#[derive(Default)]
pub(crate) struct TransportSync {
    pending: Option<(PendingTransport, Instant)>,
}

impl TransportSync {
    pub(crate) fn clear(&mut self) {
        self.pending = None;
    }

    pub(crate) fn request(&mut self, target: PendingTransport) {
        self.pending = Some((target, Instant::now()));
    }

    pub(crate) fn pending(&self) -> Option<PendingTransport> {
        self.pending.map(|(target, _)| target)
    }

    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.pending.map(|(_, since)| since + TRANSPORT_RECONCILE)
    }

    pub(crate) fn expired(&self, now: Instant) -> Option<PendingTransport> {
        let (target, since) = self.pending?;
        (now.saturating_duration_since(since) >= TRANSPORT_RECONCILE).then_some(target)
    }
}


#[path = "playback_events.rs"]
mod playback_events;
pub(crate) use playback_events::{EventWriter, Heard, teaches_live_recs};
pub(super) use playback_events::Follow;
#[cfg(test)]
pub(super) use playback_events::{SLEW_MAX, follow};
use playback_events::{POSITION_SNAP, follow_at};

#[path = "playback_publish.rs"]
mod playback_publish;
#[cfg(test)]
pub(super) use playback_publish::playback_error_toast;

impl Worker {
    // ---------------------------------------------------------------- playback

    pub(crate) fn position_now(&self) -> Duration {
        self.position_at_instant(Instant::now())
    }

    /// Where we take playback to be at `now`, going from the last anchor at
    /// [`Self::rate`].
    pub(crate) fn position_at_instant(&self, now: Instant) -> Duration {
        if self.status == Status::Playing {
            self.position + now.saturating_duration_since(self.position_at).mul_f64(self.rate)
        } else {
            self.position
        }
    }

    /// Publishes only where playback is and how fast the view should move
    /// it (a position report, many a second: none of the rest changed).
    /// Bumps `clock_revision` instead of `revision` so UI layout/cover caches
    /// are not invalidated on periodic ticks, and avoids waking a paused or
    /// hidden window.
    pub(super) fn publish_clock(&mut self) {
        // The view shows another device's zone.
        if self.connect.remote() {
            return;
        }
        let now = Instant::now();
        let (position, rate) = (self.position_at_instant(now), self.rate);
        let wake = self.status == Status::Playing && self.window_visible();
        self.publish_clock_only(
            |s| {
                s.player.position = position;
                s.player.at = now;
                s.player.rate = rate as f32;
            },
            wake,
        );
    }

    /// What to hand the engine for `e`: its best source that is usable and
    /// not in `skip` ([`Self::pick_source`]), with its gain and speed.
    /// Returns the source too; says in the log why nothing plays.
    pub(crate) fn request_skipping(
        &mut self,
        e: Entry,
        skip: &[SourceId],
    ) -> Option<(PlayRequest, SourceId, SourceKind)> {
        let src = self.pick_source(e, skip)?;
        self.turn.lap("source");
        let req = self.request_from(e, &src);
        self.turn.lap("gain");
        Some((req, src.id, src.kind))
    }

    /// Whether `service` already holds cached audio on disk for `locator`
    /// without touching the network.
    pub(crate) fn stream_cached(&self, service: StreamKind, locator: &str) -> bool {
        self.streams
            .iter()
            .find(|s| s.service() == service)
            .is_some_and(|s| s.has_cached_audio(locator))
    }

    /// True if `track` can play without internet access: a local file on disk
    /// (own or from a linked twin recording), an already-pulled Connect file on
    /// disk, or a stream source cached on disk.
    pub(crate) fn track_playable_offline(&self, track: TrackId) -> bool {
        if self.connect.has_file(track) {
            return true;
        }
        if self
            .lib
            .sources_of_track(track)
            .unwrap_or_default()
            .iter()
            .filter(|s| s.trashed_at.is_none())
            .any(|s| match s.kind.service() {
                None => s.available,
                Some(service) => self.stream_cached(service, &s.locator),
            })
        {
            return true;
        }
        self.lib.recording_local_source(track).ok().flatten().is_some()
    }

    /// Filters `tracks` to those playable offline (local files or cached streams).
    pub(crate) fn filter_offline_tracks(&self, tracks: &[TrackId]) -> Vec<TrackId> {
        tracks
            .iter()
            .copied()
            .filter(|&t| self.track_playable_offline(t))
            .collect()
    }

    /// The best source of `e` that is usable and not in `skip` (local >
    /// Spotify > YouTube, then quality). A stream source needs its service
    /// registered. A stream copy set aside earlier (its video refused once,
    /// its service leaving it out of an answer) is tried again when nothing
    /// else plays: a YouTube video unless it was refused in the last hours
    /// (`REFUSED_TTL`), another service's copy once the song cannot be
    /// looked up anywhere either. A listing that gives no full audio (a
    /// SoundCloud preview, a DRM-only stream) is never played. Says in the
    /// log why nothing plays.
    pub(crate) fn pick_source(&mut self, e: Entry, skip: &[SourceId]) -> Option<nikgob_core::model::Source> {
        let mut sources = match self.lib.sources_of_track(e.track) {
            Ok(s) => s,
            Err(err) => {
                log::warn!("{}: its sources could not be read: {err}", e.track);
                return None;
            }
        };
        let all = sources.len();
        sources.retain(|s| s.trashed_at.is_none() && !skip.contains(&s.id));
        sources.sort_by_key(|s| (!s.available, s.kind.priority(), std::cmp::Reverse(s.quality_score)));
        let refused = self.refused_videos();
        // A stream needs its service on and able to play sound for this
        // account (Spotify not connected, or before its playback login:
        // the library's Spotify tracks play from YouTube Music), and not
        // paused by a rate limit unless its audio is on disk.
        let mut lookup: Option<bool> = None;
        let mut usable = |w: &mut Self, s: &nikgob_core::model::Source| match s.kind.service() {
            None => s.available,
            Some(service) => {
                let ok = s.available
                    || if s.kind == SourceKind::Youtube {
                        !refused.contains(&s.locator)
                    } else {
                        w.lib.source_set_aside(s.id).unwrap_or(false)
                            && !*lookup.get_or_insert_with(|| w.can_look_up(e.track))
                    };
                ok && w.has_audio(service) && !w.waits_for_pause(service, &s.locator)
            }
        };
        // Own real local file first, else a linked twin's real local file,
        // else own temporary local file, else cached file pulled from an
        // online mesh/Connect peer, else streaming services.
        let saved = nikgob_core::model::score::SAVED_STREAM;
        if let Some(local) = sources
            .iter()
            .find(|s| s.kind == SourceKind::LocalFile && s.available && s.quality_score > saved)
            .cloned()
        {
            return Some(local);
        }
        let twin_local = self
            .lib
            .recording_local_source(e.track)
            .ok()
            .flatten()
            .filter(|s| !skip.contains(&s.id));
        if let Some(twin) = twin_local.as_ref().filter(|s| s.quality_score > saved) {
            return Some(twin.clone());
        }
        if let Some(local) = sources.iter().find(|s| s.kind == SourceKind::LocalFile && s.available).cloned() {
            return Some(local);
        }
        if let Some(src) = self.connect_source(e.track, skip) {
            return Some(src);
        }
        if self.effective_offline() {
            if let Some(twin) = twin_local {
                return Some(twin);
            }
            if let Some(cached) = sources
                .iter()
                .find(|s| s.kind.service().is_some_and(|svc| self.stream_cached(svc, &s.locator)))
                .cloned()
            {
                return Some(cached);
            }
            log::warn!("{}: nothing to play offline (no local or cached source)", e.track);
            return None;
        }
        let Some(src) = sources.iter().find(|s| usable(self, s)).cloned().or(twin_local) else {
            let why = if all == 0 {
                "it has no source".to_owned()
            } else if sources.is_empty() {
                format!("all its {all} sources were tried or trashed")
            } else if sources.iter().all(|s| !s.available && s.kind.service().is_none()) {
                "its files are missing".to_owned()
            } else if let Some(s) = sources.iter().find(|s| s.kind.service().is_some_and(|k| self.pause_left(k).is_some())) {
                format!("{} asks to wait", s.kind.as_str())
            } else {
                let services: Vec<&str> = sources.iter().filter_map(|s| s.kind.service()).map(|s| s.as_str()).collect();
                let off = if self.service(StreamKind::Youtube).is_none() { ", YouTube Music switched off" } else { "" };
                format!(
                    "no audio from {} now ({} sources set aside{off})",
                    services.join(", "),
                    sources.iter().filter(|s| !s.available).count()
                )
            };
            log::warn!("{}: nothing to play: {why}", e.track);
            return None;
        };
        if !src.available {
            log::info!("{}: trying its {} copy {} set aside earlier", e.track, src.kind.as_str(), src.locator);
        }
        Some(src)
    }

    /// The request of `e` from `src`: a file's gain read from its tags
    /// (once per file, [`convert::FactsCache`]; off the loop when that is
    /// slow, [`Self::file_gain`]), the length, the speed.
    pub(super) fn request_from(&mut self, e: Entry, src: &nikgob_core::model::Source) -> PlayRequest {
        let duration = self
            .lib
            .get_track(e.track)
            .ok()
            .flatten()
            .and_then(|t| t.duration_ms)
            .map(|ms| Duration::from_millis(u64::from(ms)));
        let (source, gain_db) = match src.kind.service() {
            None => {
                let path = self.res.path(&src.locator);
                let gain = self.file_gain(e.id, &path);
                (PlaySource::File(path), gain)
            }
            Some(service) => (
                PlaySource::Stream {
                    service,
                    id: src.locator.clone(),
                },
                0.0,
            ),
        };
        let (speed, keep_timbre) = self.fx_of(e.track);
        let stems = self.karaoke_stems_for_request(e, src);
        PlayRequest {
            id: e.id,
            source,
            gain_db,
            duration,
            speed,
            keep_timbre,
            stems,
        }
    }

    /// The version `track` plays as now, and whether it keeps its timbre.
    fn fx_of(&self, track: TrackId) -> (nikgob_view::SpeedVariant, bool) {
        let st = self.state.read();
        let variant = st.speeds.of(track);
        (variant, st.prefs.keep_timbre && variant != nikgob_view::SpeedVariant::Normal)
    }

    /// `Command::SetTrackSpeed`: remembered with the track, heard at once
    /// if it plays.
    pub(crate) fn set_track_speed(&mut self, track: TrackId, variant: nikgob_view::SpeedVariant) {
        // A speed of the listener's own that a ready version has is that
        // version, and one out of range is the nearest the engine takes.
        let variant = match variant {
            nikgob_view::SpeedVariant::Custom(percent) => nikgob_view::SpeedVariant::at(percent),
            ready => ready,
        };
        // The slider says the same speed again while it is held: nothing
        // to save and nothing to restart.
        if self.state.read().speeds.chosen.get(&track).copied().unwrap_or_default() == variant {
            return;
        }
        let key = (variant != nikgob_view::SpeedVariant::Normal).then(|| variant.key());
        if let Err(e) = self.lib.set_track_fx(track, key.as_deref()) {
            log::warn!("{track}: its speed could not be saved: {e}");
            return;
        }
        let mut chosen = (*self.state.read().speeds.chosen).clone();
        let mut names = (*self.state.read().speed_names).clone();
        if key.is_some() {
            chosen.insert(track, variant);
            if !names.contains_key(&track)
                && let Some(n) = speed_name(&self.lib, track)
            {
                names.insert(track, n);
            }
        } else {
            chosen.remove(&track);
            names.remove(&track);
        }
        self.publish(|s| {
            s.speeds.chosen = Arc::new(chosen);
            s.speed_names = Arc::new(names);
        });
        self.apply_speed(Some(track));
    }

    /// `Command::ResetTrackSpeed`: as recorded again, and «Отменить»
    /// brings its speed back.
    pub(crate) fn reset_track_speed(&mut self, track: TrackId) {
        let Some(was) = self.state.read().speeds.chosen.get(&track).copied() else { return };
        let title = self.state.read().speed_names.get(&track).map(|n| n.title.clone());
        self.set_track_speed(track, nikgob_view::SpeedVariant::Normal);
        let loc = self.locale();
        let text = match title {
            Some(t) => nikgob_core::i18n::misc_toasts::fmt_speed_as_recorded_in(loc, &t),
            None => nikgob_core::i18n::misc_toasts_in(loc).speed_reset.to_owned(),
        };
        let undo = self.undo_action(Command::SetTrackSpeed { track, variant: was });
        self.toast_info(text, Some(undo));
    }

    /// The speed of `changed` (or of everything: the settings) changed: the
    /// playing track goes on as its version now is, from where it is, and
    /// the preloaded next track, if it is concerned, takes its version in
    /// the engine. It is not handed over anew: near the end of the playing
    /// track the engine is already producing it, and a second copy would
    /// play after the first.
    pub(crate) fn apply_speed(&mut self, changed: Option<TrackId>) {
        if let Some(e) = self.playing {
            let fx = self.fx_of(e.track);
            if fx != self.playing_fx {
                self.playback.set_speed(e.id, fx.0, fx.1);
                self.playing_fx = fx;
                // The position is the track's own time: it stays, and
                // moves at the new pace from here.
                let now = Instant::now();
                self.position = self.position_at_instant(now);
                self.position_at = now;
                self.speed = f64::from(fx.0.speed());
                self.rate = if self.status == Status::Playing { self.speed } else { 0.0 };
                self.publish_player();
                self.discord_update();
                self.prefer_ahead_again();
            }
        }
        let playing = self.playing.map(|e| e.id);
        if let Some(n) = self.queue.peek_auto_next()
            && Some(n.id) != playing
            && changed.is_none_or(|t| n.track == t)
        {
            let fx = self.fx_of(n.track);
            self.playback.set_speed(n.id, fx.0, fx.1);
        }
    }

    /// [`Self::request_skipping`] with nothing skipped.
    pub(crate) fn request(&mut self, e: Entry) -> Option<PlayRequest> {
        self.request_skipping(e, &[]).map(|(req, ..)| req)
    }

    /// Whether this backend emits audible-timed `Paused`/`Resumed`/`Started`/`TrackChanged`
    /// events so UI transport state should track audible sound rather than
    /// flipping optimistically when commands are sent.
    pub(crate) fn audible_transport(&self) -> bool {
        self.playback.available() && self.playback.audible_transport()
    }

    /// Whether the user's latest play/pause intent is paused, accounting for
    /// any audible-transport transition still awaiting confirmation.
    pub(crate) fn desired_paused(&self) -> bool {
        match self.transport.pending() {
            Some(PendingTransport::Pause) => true,
            Some(PendingTransport::Resume) => false,
            None => self.status == Status::Paused,
        }
    }

    /// Hands `req` (for the playing entry `e`) to the engine. A stream (or any
    /// track on an audible-transport backend) reads Buffering until the engine
    /// reports its audible start.
    pub(super) fn play_request(&mut self, e: Entry, req: PlayRequest, source: SourceId, kind: SourceKind) {
        self.transport.clear();
        self.playing_fx = (req.speed, req.keep_timbre);
        self.speed = f64::from(req.speed.speed());
        self.sleep_before_play();
        self.playing_duration = req.duration;
        self.playback.play(req);
        self.restarted = Some(e.id);
        self.playing = Some(e);
        self.playing_source = Some((source, kind));
        if kind == SourceKind::Youtube {
            self.youtube_plays();
        }
        self.status = if kind.is_local() && !self.audible_transport() {
            Status::Playing
        } else {
            Status::Buffering
        };
    }

    /// The source playing `e` did not open: tries its next source. Returns
    /// false when there is none left.
    pub(crate) fn try_next_source(&mut self, e: Entry) -> bool {
        if let Some((failed, _)) = self.playing_source.take() {
            self.tried.push(failed);
        }
        let skip = self.tried.clone();
        let Some((req, source, kind)) = self.request_skipping(e, &skip) else {
            if self.effective_offline() {
                return false;
            }
            // Last chance: the same song on YouTube Music.
            return self.wait_for_youtube(e);
        };
        log::info!("playing {} from its next source ({kind})", e.track);
        let had_stems = req.stems.is_some();
        self.play_request(e, req, source, kind);
        self.karaoke_on_track_changed(e, had_stems);
        self.position = Duration::ZERO;
        self.position_at = Instant::now();
        self.rate = if self.status == Status::Playing { self.speed } else { 0.0 };
        self.jumped_at = Instant::now();
        self.seek_to_failover(e);
        self.preload_next();
        self.publish_player();
        true
    }

    /// The entry `e` just started on another source after its last one
    /// failed mid-track: on from where that one stopped.
    pub(crate) fn seek_to_failover(&mut self, e: Entry) {
        let Some((_, at)) = self.failover.filter(|(id, _)| *id == e.id) else { return };
        log::info!("{}: going on at {} s", e.track, at.as_secs());
        self.playback.seek(at);
        self.position = at;
        self.karaoke.set_live_pos(at);
        self.position_at = Instant::now();
        self.rate = if self.status == Status::Playing { self.speed } else { 0.0 };
        self.jumped_at = Instant::now();
        self.publish_player();
    }

    /// A new list (an album, a playlist, a mix, a radio, a search result)
    /// is about to replace the queue: shuffle turns on or off as the
    /// setting of its `kind` says («Перемешивание»); a list of no kind (the
    /// library's tracks, a search, a radio) keeps the button as it is.
    pub(crate) fn new_list(&mut self, kind: Option<nikgob_view::ListKind>) {
        let rule = kind.map_or(nikgob_view::ListShuffle::Button, |k| self.state.read().prefs.list_shuffle.of(k));
        self.queue.new_list(rule, kind);
        // An API request said shuffled or not: so before the list is made.
        if let Some(on) = self.api.next_shuffle.take() {
            self.queue.shuffle = on;
        }
    }

    /// Writes the prefs a command changed without writing them itself, or
    /// whose last write failed ([`Self::prefs_unsaved`]). A failure that
    /// goes on is not said again.
    pub(crate) fn save_prefs_due(&mut self) {
        if self.prefs_unsaved {
            self.save_prefs_async(!self.prefs_failing);
        }
    }

    /// Synchronously flushes any pending or in-flight prefs write on shutdown.
    pub(crate) fn flush_prefs_now(&mut self) {
        if self.prefs_unsaved || self.prefs_writing {
            self.write_prefs_now(!self.prefs_failing);
        }
    }

    /// The kind of the library playlist `id` for [`Self::new_list`]: one of
    /// a service (followed, synced or imported from it) is a ready one;
    /// «Любимые» and those made here are the user's own.
    pub(crate) fn playlist_kind(&self, id: PlaylistId) -> nikgob_view::ListKind {
        if id != LIKED_PLAYLIST && self.lib.playlist_remote(id).ok().flatten().is_some() {
            nikgob_view::ListKind::ReadyPlaylist
        } else {
            nikgob_view::ListKind::OwnPlaylist
        }
    }

    /// «Перемешивать радио и автовоспроизведение»: a radio's, autoplay's
    /// and the daylist's picks play shuffled while shuffle is on.
    pub(crate) fn shuffle_radio(&self) -> bool {
        self.state.read().prefs.shuffle_radio
    }

    /// A list of tracks of the library's pages (downloaded, «Слушать
    /// снова», worlds, cards) from `start`, or from the first (a random one
    /// under shuffle) when the user picked none; shuffle stays as the
    /// button is.
    pub(crate) fn play_tracks(&mut self, tracks: &[TrackId], start: Option<usize>, origin: nikgob_view::QueueOrigin) {
        if self.effective_offline() {
            if tracks.is_empty() {
                return;
            }
            let mut kept = Vec::with_capacity(tracks.len());
            let mut mapped_start: Option<usize> = None;
            let mut skipped_picked = false;
            for (idx, &t) in tracks.iter().enumerate() {
                if self.track_playable_offline(t) {
                    if let Some(want) = start
                        && mapped_start.is_none()
                        && idx >= want
                    {
                        mapped_start = Some(kept.len());
                        if idx > want {
                            skipped_picked = true;
                        }
                    }
                    kept.push(t);
                }
            }
            if kept.is_empty() {
                self.toast_err(nikgob_core::i18n::mobile_in(self.locale()).offline_cannot_play_toast, None);
                return;
            }
            if start.is_some() && mapped_start.is_none() {
                mapped_start = Some(0);
                skipped_picked = true;
            }
            if skipped_picked {
                self.toast_info(nikgob_core::i18n::mobile_in(self.locale()).offline_skipped_toast, None);
            }
            self.user_switch(EventOrigin::Manual);
            self.new_list(None);
            self.queue.set_from(&kept, mapped_start, origin);
            self.play_context = EventContext::Library;
            self.play_context_id = None;
            if let Some(e) = self.queue.current() {
                self.start(e);
            }
            return;
        }
        self.user_switch(EventOrigin::Manual);
        self.new_list(None);
        self.queue.set_from(tracks, start, origin);
        self.play_context = EventContext::Library;
        self.play_context_id = None;
        if let Some(e) = self.queue.current() {
            self.start(e);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn play_list(
        &mut self,
        ids: Vec<TrackId>,
        start: Option<TrackId>,
        shuffle: bool,
        kind: nikgob_view::ListKind,
        origin: nikgob_view::QueueOrigin,
        ctx: EventContext,
        context_id: Option<String>,
    ) {
        if ids.is_empty() {
            if self.effective_offline() {
                self.toast_err(nikgob_core::i18n::mobile_in(self.locale()).offline_cannot_play_toast, None);
            } else {
                self.toast_nothing_to_play();
            }
            return;
        }
        let start_idx = start.and_then(|s| ids.iter().position(|&t| t == s));
        self.user_switch(EventOrigin::Manual);
        self.turn.lap("switch");
        // «Перемешать» turns shuffle on; a plain play shuffles or not as
        // the setting of the list's kind says (shuffled: from a random
        // track unless one was picked).
        self.new_list(Some(kind));
        if shuffle {
            self.queue.shuffle = true;
        }
        self.queue.set_from(&ids, start_idx, origin);
        self.turn.lap("queue");
        // The new queue's own context, never the one before it (a mix's,
        // a playlist's) carried over.
        self.play_context = ctx;
        self.play_context_id = context_id;
        if let Some(e) = self.queue.current() {
            self.start(e);
        }
    }

    pub(crate) fn start(&mut self, e: Entry) {
        self.stream_retried = None;
        self.official_player_tried = None;
        self.bump_play_intent();
        self.resume_at = None;
        // A place the user moved to while `e` waited for a lookup (or its
        // clip's song) is where it starts; anything else starts at 0:00.
        let waited = self.playing.is_some_and(|p| p.id == e.id) && self.playing_source.is_none();
        self.failover = self.failover.filter(|(id, _)| waited && *id == e.id);
        let mut e = e;
        let offline = self.effective_offline();
        let allow_pull = !offline || !self.mesh.online_owners().is_empty();
        let mut offline_skipped = 0usize;
        // Skip forward over unplayable items rather than stall. With repeat on,
        // `skip_forward` wraps around, so the walk is bounded by the queue
        // length (otherwise a queue without a single playable file recurses
        // until the stack overflows).
        for attempt in 0..=self.queue.len() {
            if self.async_failures.0 == self.queue.generation()
                && self.async_failures.1.contains(&e.id)
            {
                break;
            }
            self.tried.clear();
            // Disliked, where the app picked it: the next one.
            if self.skips_disliked(e) {
                log::info!("skipping the disliked {}", e.track);
                match self.queue.skip_forward() {
                    Some(n) if n.id != e.id => {
                        e = n;
                        continue;
                    }
                    _ => break,
                }
            }
            // A clip the radio or a mix queued: its song first, if it comes.
            if !offline && self.wait_for_clip_song(e) {
                return;
            }
            // From YouTube Music while Spotify plays: a moment for its
            // Spotify copy first.
            if !offline && self.wait_for_preferred(e) {
                return;
            }
            // If this device has no local file yet, prefer streaming the real
            // library copy on demand from an online owner peer (e.g. Raspberry Pi)
            // before falling back to YouTube / Spotify.
            if allow_pull {
                let has_local = self
                    .lib
                    .sources_of_track(e.track)
                    .unwrap_or_default()
                    .iter()
                    .any(|s| s.kind == SourceKind::LocalFile && s.available && s.trashed_at.is_none())
                    || self.lib.recording_local_source(e.track).ok().flatten().is_some();
                if !has_local && self.has_mesh_peer_file(e.track) && self.wait_for_pull(e) {
                    return;
                }
            }
            if let Some((req, source, kind)) = self.request_skipping(e, &[]) {
                if offline && offline_skipped > 0 {
                    self.toast_info(nikgob_core::i18n::mobile_in(self.locale()).offline_skipped_toast, None);
                }
                self.start_with(e, req, source, kind);
                return;
            }
            // Its file is on its way from the device that sent the queue.
            if allow_pull && self.wait_for_pull(e) {
                return;
            }
            // Its service asks to wait: what plays now goes first, or the
            // player waits on it (never a run down the queue).
            if !offline && self.hold_for_pause(e) {
                return;
            }
            // Nothing plays now, but YouTube Music may have it: wait for it.
            if !offline && self.wait_for_youtube(e) {
                return;
            }
            log::warn!("no playable source for {}", e.track);
            if offline {
                offline_skipped += 1;
            } else if attempt == 0 {
                // A stream track's last way to the sound is YouTube Music:
                // when it is off, that is the reason, not a missing file.
                let streamed = self
                    .lib
                    .sources_of_track(e.track)
                    .unwrap_or_default()
                    .iter()
                    .any(|s| s.trashed_at.is_none() && s.kind.service().is_some());
                let text = if streamed && self.service(StreamKind::Youtube).is_none() {
                    self.off_text(StreamKind::Youtube)
                } else {
                    nikgob_core::i18n::errors_in(self.locale()).no_file_for_track.to_owned()
                };
                self.toast_err(text, None);
            }
            match self.queue.skip_forward() {
                Some(n) if n.id != e.id => e = n,
                _ => break,
            }
        }
        if offline && offline_skipped > 0 {
            self.toast_err(nikgob_core::i18n::mobile_in(self.locale()).offline_cannot_play_toast, None);
        }
        self.stop();
    }

    /// Plays `e` from `req` and records the start (with the service that
    /// actually plays, for a stream).
    pub(crate) fn start_with(&mut self, e: Entry, req: PlayRequest, source: SourceId, kind: SourceKind) {
        let had_stems = req.stems.is_some();
        self.play_request(e, req, source, kind);
        self.karaoke_on_track_changed(e, had_stems);
        self.turn.lap("play");
        self.position = Duration::ZERO;
        self.position_at = Instant::now();
        self.rate = if self.status == Status::Playing { self.speed } else { 0.0 };
        self.jumped_at = Instant::now();
        // A stream a service's pause cut midway goes on from there, and a
        // track moved along while it waited from where it was moved to.
        if let Some(at) = self.take_held_position(e.id) {
            self.failover = Some((e.id, at));
        }
        self.seek_to_failover(e);
        self.record_start(e, (!kind.is_local()).then_some(kind));
        self.preload_next();
        self.turn.lap("next");
        let offline = self.effective_offline();
        if !offline {
            // From YouTube Music while Spotify plays: its Spotify copy is
            // looked up for the next time (before the lookups ahead: one at a time).
            self.spotify_copy_for(e, kind);
            // What only YouTube Music may have is looked up ahead, gapless or not.
            self.resolve_ahead();
        }
        self.turn.lap("ahead");
        self.publish_now_playing();
        self.discord_update();
        self.turn.lap("now playing");
        if !offline {
            self.likes_if_stale();
        }
        self.turn.lap("likes");
        // The next files of a queue another device sent, fetched ahead.
        if !offline || !self.mesh.online_owners().is_empty() {
            self.connect_prefetch();
        }
    }

    pub(crate) fn preload_next(&mut self) {
        self.prepare_next(true);
        // The next streams' album covers, known before they start.
        if !self.effective_offline() {
            self.complete_next();
        }
    }

    /// Whether a remote/streaming next track should wait before being handed
    /// to the engine for gapless opening: deferred while Track #1 is not yet
    /// playing (e.g. `Status::Buffering`) and while Track #1 has played less
    /// than [`REMOTE_NEXT_AFTER`] with more than [`REMOTE_NEXT_REMAINING`]
    /// left. Tracks with unknown duration are not deferred once playing.
    fn should_defer_remote_next(&self) -> bool {
        self.playing.is_some()
            && defer_remote_next(self.status, self.playing_duration, self.position_now(), self.speed)
    }

    /// Re-evaluates a previously deferred remote next-track handover once
    /// Track #1 starts playing, advances, seeks, changes speed, or learns its
    /// duration. No-op when nothing is deferred.
    pub(crate) fn maybe_prepare_deferred_next(&mut self) {
        if self.deferred_next && !self.should_defer_remote_next() {
            self.prepare_next(true);
        }
    }

    /// [`Self::preload_next`]; `ahead`: a file whose tags were not read yet
    /// is read on another thread first.
    pub(crate) fn prepare_next(&mut self, ahead: bool) {
        self.deferred_next = false;
        // Gapless off: nothing is prepared, the next track starts after `Ended`.
        // Nor when the sleep timer ends with the playing track.
        let next = if self.state.read().prefs.gapless && !self.sleep_ends_with_playing() { self.queue.peek_auto_next() } else { None };
        // The engine holds this entry already: it keeps exactly what it was
        // handed, whatever has come since (a Spotify copy, a file). It may
        // have taken it over already, and a swap would record a source that
        // does not play, or open a second one.
        if next.is_some_and(|n| self.playback.holds_next(n.id)) {
            self.reading_ahead = None;
            self.karaoke_sync_next();
            return;
        }
        // Disliked, where the app picked it: do not hand over ahead (so
        // `start` skips it consistently when the current track ends).
        let next = next.filter(|n| !self.skips_disliked(*n));
        // A clip the app queued starts once its song is known (see
        // `streams::clips::QueueClips`): not handed over ahead.
        let next = next.filter(|n| !self.clip_not_ready(*n));
        // A stream a service's pause cut midway starts where it stopped,
        // through a start of its own (a gapless step would start it over).
        let next = next.filter(|n| !self.has_held_position(n.id));
        // Its Spotify copy is being looked up: handed over once that answer
        // is in, or a moment before the join (see `streams::prefer`).
        let next = next.filter(|n| !self.prefer_pending(*n));
        let Some((next, src)) = next.and_then(|n| Some((n, self.pick_source(n, &[])?))) else {
            self.reading_ahead = None;
            self.playback.set_next(None);
            self.karaoke_sync_next();
            return;
        };
        // While an audible-transport track is still opening (Buffering), defer
        // preloading the next track until `Started`/`TrackChanged` confirms
        // playback so rapid Next/Previous skips don't churn decoder opens on
        // superseded entries.
        if self.audible_transport() && self.status == Status::Buffering {
            self.deferred_next = true;
            self.reading_ahead = None;
            self.playback.set_next(None);
            return;
        }
        // Remote streams are deferred while Track #1 is buffering or still early
        // in playback so Track #2 does not compete for bandwidth or waste a
        // remote open on quick skips. Local files stay immediate for gapless.
        if src.kind.service().is_some() && self.effective_low_bandwidth() {
            self.reading_ahead = None;
            self.playback.set_next(None);
            return;
        }
        if src.kind.service().is_some() && self.should_defer_remote_next() {
            self.deferred_next = true;
            self.reading_ahead = None;
            self.playback.set_next(None);
            return;
        }
        // A file whose tags were not read yet is read off the loop; the
        // engine gets the next track when they are.
        if ahead && src.kind.service().is_none() {
            let path = self.res.path(&src.locator);
            if self.res.facts().get(&path).is_none() && self.read_facts_ahead(path) {
                self.playback.set_next(None);
                return;
            }
        }
        // Prepared here: a read still on its way prepares nothing again.
        self.reading_ahead = None;
        let req = self.request_from(next, &src);
        self.playback.set_next_from(req, src.id, src.kind);
        self.karaoke_sync_next();
    }

    /// Reads the tags of `path` (the next track's file) on a thread of its
    /// own, then prepares the next track (whatever it is by then, never
    /// reading ahead again). False when no thread could start (it is read
    /// here then).
    fn read_facts_ahead(&mut self, path: PathBuf) -> bool {
        if self.reading_ahead.as_ref() == Some(&path) {
            return true;
        }
        if !self.read_facts_off_loop(&path) {
            return false;
        }
        self.reading_ahead = Some(path);
        true
    }

    pub(crate) fn clear_async_failures(&mut self) {
        self.async_failures.1.clear();
    }

    /// Advances past an entry that failed asynchronously (decoder error,
    /// missing stream resolve, failed Connect pull), stopping playback once
    /// failures cycle back to an already-failed entry in the same queue.
    pub(crate) fn skip_after_async_failure(&mut self, failed_id: u64, paused: bool) {
        let gen_id = self.queue.generation();
        if self.async_failures.0 != gen_id {
            self.async_failures.0 = gen_id;
            self.async_failures.1.clear();
        }
        self.async_failures.1.insert(failed_id);
        // Prune IDs removed via RemoveFromQueue so queue edits cannot trigger
        // a premature stop before trying remaining entries.
        let live: std::collections::HashSet<u64> = self
            .queue
            .history()
            .iter()
            .chain(self.queue.current().iter())
            .chain(self.queue.upcoming().iter())
            .map(|e| e.id)
            .collect();
        self.async_failures.1.retain(|id| live.contains(id));
        if self.async_failures.1.len() >= self.queue.len().max(1) {
            log::warn!(
                "stopping after {} consecutive playback failures across queue",
                self.async_failures.1.len()
            );
            self.stop();
            return;
        }
        match self.queue.skip_forward() {
            Some(n) if n.id != failed_id && !self.async_failures.1.contains(&n.id) && paused => {
                self.start_kept_paused(n);
            }
            Some(n) if n.id != failed_id && !self.async_failures.1.contains(&n.id) => {
                self.start(n);
            }
            _ => {
                log::warn!("stopping after playback failures wrapped back to an already-failed entry");
                self.stop();
            }
        }
    }

    pub(crate) fn toggle_play(&mut self) {
        self.clear_async_failures();
        if self.status == Status::Stopped && self.transport.pending().is_none() {
            if let Some(e) = self.queue.current() {
                self.start(e);
            }
            return;
        }
        if self.desired_paused() {
            self.resume();
        } else {
            self.pause();
        }
    }

    pub(crate) fn commit_paused(&mut self, position: Duration) {
        self.heard_tick();
        self.position = position;
        self.position_at = Instant::now();
        self.rate = 0.0;
        self.status = Status::Paused;
        self.publish_transport();
        self.scrobble_poll();
        self.discord_update();
    }

    pub(crate) fn commit_resumed(&mut self, position: Duration) {
        self.heard_tick();
        self.position = position;
        self.position_at = Instant::now();
        self.rate = self.speed;
        self.status = Status::Playing;
        self.publish_transport();
        self.scrobble_poll();
        self.discord_update();
        self.maybe_prepare_deferred_next();
    }

    /// Reconciles an unconfirmed audible-transport `pause()`/`resume()` after
    /// [`TRANSPORT_RECONCILE`] so device errors or dropped events cannot wedge UI state.
    pub(crate) fn reconcile_transport(&mut self) {
        let Some(target) = self.transport.expired(Instant::now()) else { return };
        self.transport.clear();
        if self.playing.is_none() || self.status == Status::Stopped {
            return;
        }
        match target {
            PendingTransport::Pause if self.status != Status::Paused => {
                log::warn!(
                    "audible pause unconfirmed after {} ms; reconciling to Paused",
                    TRANSPORT_RECONCILE.as_millis()
                );
                self.playback.pause();
                let pos = self.position_now();
                self.commit_paused(pos);
            }
            PendingTransport::Resume if self.status == Status::Paused => {
                log::warn!(
                    "audible resume unconfirmed after {} ms; reconciling to Playing",
                    TRANSPORT_RECONCILE.as_millis()
                );
                self.playback.resume();
                let pos = self.position;
                self.commit_resumed(pos);
            }
            _ => {}
        }
    }

    pub(crate) fn pause(&mut self) {
        // Waiting out a service's pause: it stays paused now.
        self.cancel_pause_wake();
        if self.status == Status::Paused {
            // Cancel an in-flight audible resume before the engine renders again.
            if self.transport.pending() == Some(PendingTransport::Resume) {
                self.transport.clear();
                self.playback.pause();
            }
            return;
        }
        if !matches!(self.status, Status::Playing | Status::Buffering) {
            self.transport.clear();
            return;
        }
        if self.status == Status::Playing
            && self.audible_transport()
            && self.playing.is_some()
            && self.playing_source.is_some()
        {
            if self.transport.pending() != Some(PendingTransport::Pause) {
                self.transport.request(PendingTransport::Pause);
                self.playback.pause();
            }
            return;
        }
        self.transport.clear();
        self.playback.pause();
        let pos = self.position_now();
        self.commit_paused(pos);
    }

    pub(crate) fn resume(&mut self) {
        self.clear_async_failures();
        match self.status {
            Status::Paused if self.playing.is_none() => {
                self.transport.clear();
                self.start_restored();
            }
            Status::Paused => {
                if self.playing_source.is_none() {
                    // Resuming a lookup/pull wait that was paused before audio opened.
                    self.transport.clear();
                    self.status = Status::Buffering;
                    self.rate = 0.0;
                    self.publish_transport();
                    return;
                }
                if self.audible_transport() {
                    self.sleep_before_play();
                    if self.restarted.is_some() {
                        // Paused while still opening (before `Started`/`TrackChanged`):
                        // return to `Buffering` until the first audible frame arrives.
                        self.transport.clear();
                        self.status = Status::Buffering;
                        self.rate = 0.0;
                        self.playback.resume();
                        self.publish_transport();
                    } else if self.transport.pending() != Some(PendingTransport::Resume) {
                        self.transport.request(PendingTransport::Resume);
                        self.playback.resume();
                    }
                    return;
                }
                self.transport.clear();
                self.sleep_before_play();
                self.playback.resume();
                let pos = self.position;
                self.commit_resumed(pos);
            }
            Status::Playing => {
                // Cancel an in-flight audible pause before it finishes draining.
                if self.transport.pending() == Some(PendingTransport::Pause) {
                    self.transport.clear();
                    self.sleep_before_play();
                    self.playback.resume();
                }
            }
            Status::Stopped => {
                self.transport.clear();
                if let Some(e) = self.queue.current() {
                    self.start(e);
                }
            }
            Status::Buffering => {}
        }
    }

    pub(crate) fn stop(&mut self) {
        self.clear_async_failures();
        self.restarted = None;
        self.stream_retried = None;
        self.official_player_tried = None;
        self.transport.clear();
        self.playback.stop();
        self.deferred_next = false;
        self.playing = None;
        self.playing_source = None;
        self.failover = None;
        self.status = Status::Stopped;
        self.position = Duration::ZERO;
        self.rate = 0.0;
        self.karaoke_on_stop();
        self.scrobble_stopped();
        self.discord_update();
        self.publish_now_playing();
    }

    /// The skipped track stops and the player waits, buffering, for what
    /// the radio is picking ([`Self::radio_holds`]).
    pub(crate) fn wait_for_radio(&mut self) {
        // Nothing current: the first pick that comes is (repeat is off,
        // or «Дальше» would have wrapped).
        let _ = self.queue.advance_auto();
        self.stop();
        self.status = Status::Buffering;
        self.publish_player();
    }

    pub(crate) fn seek(&mut self, p: Duration) {
        if self.playing.is_some() || self.resume_at.is_some() {
            self.session_saved.mark_dirty();
        }
        if self.playing.is_none() {
            // The restored track: play will start from here.
            if self.resume_at.is_some() {
                if let Some(c) = self.queue.current() {
                    self.drop_held_position(c.id);
                }
                self.resume_at = Some(p);
                self.position = p;
                self.publish_transport();
            }
            return;
        }
        let from = self.position_now();
        match self.playing {
            // Waiting for a lookup (or a clip's song): nothing is open to
            // seek in; it starts from here (see `seek_to_failover`).
            Some(e) if self.playing_source.is_none() => self.failover = Some((e.id, p)),
            _ => self.playback.seek(p),
        }
        self.position = p;
        self.karaoke_on_seek(p);
        self.position_at = Instant::now();
        self.rate = if self.status == Status::Playing { self.speed } else { 0.0 };
        self.jumped_at = Instant::now();
        if let Some(e) = self.playing {
            let actor = self.hand_actor();
            self.record_playback_event(
                e.track,
                EventType::Seek,
                None,
                Some(p.as_millis() as u32),
                self.play_context,
                EventMeta { actor, ..EventMeta::default() },
            );
            if self.queue_teaches() && teaches_live_recs(actor) {
                self.recs_seeked(e.track, from.as_millis() as u32, p.as_millis() as u32);
            }
        }
        self.publish_transport();
        self.discord_update();
        // Nearer the end now: the next track's wait for its Spotify copy is
        // counted again.
        self.prefer_ahead_again();
        self.maybe_prepare_deferred_next();
    }

}

fn defer_remote_next(status: Status, duration: Option<Duration>, position: Duration, speed: f64) -> bool {
    status != Status::Playing
        || (position < REMOTE_NEXT_AFTER
            && duration.is_some_and(|total| {
                total.saturating_sub(position).div_f64(speed.max(0.25)) > REMOTE_NEXT_REMAINING
            }))
}


#[cfg(test)]
#[path = "playback_tests.rs"]
mod event_writer_tests;
