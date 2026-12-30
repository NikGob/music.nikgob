use super::*;

impl Worker {
    /// Advances queue & player state after the audio engine took over
    /// preloaded entry `to` gaplessly.
    fn advance_gapless(&mut self, to: u64, at_pos: Option<Duration>) {
        self.clear_async_failures();
        self.restarted = None;
        self.stream_retried = None;
        self.official_player_tried = None;
        let handed = self.playback.take_next(to);
        let sleep_boundary = self.sleep_ends_with_playing();
        self.record_end(false, EndReason::Ended);
        if let Some(e) = self.queue.advance_auto() {
            self.playing = Some(e);
            self.tried.clear();
            let taken = handed.filter(|(req, ..)| req.id == e.id).or_else(|| self.request_skipping(e, &[]));
            let had_stems = taken.as_ref().is_some_and(|(req, ..)| req.stems.is_some());
            self.playing_fx = taken
                .as_ref()
                .map_or((nikgob_view::SpeedVariant::Normal, false), |(req, ..)| (req.speed, req.keep_timbre));
            self.speed = f64::from(self.playing_fx.0.speed());
            self.playing_duration = taken.as_ref().and_then(|(req, ..)| req.duration);
            self.playing_source = taken.map(|(_, source, kind)| (source, kind));
            self.position = at_pos.unwrap_or(Duration::ZERO);
            self.karaoke.set_live_pos(self.position);
            self.position_at = Instant::now();
            self.rate = self.speed;
            let kind = self.playing_source.map(|(_, k)| k).filter(|k| !k.is_local());
            self.record_start(e, kind);
            self.karaoke_on_track_changed(e, had_stems);
            self.preload_next();
            self.publish_now_playing();
            self.discord_update();
            if sleep_boundary {
                self.sleep_crossed();
            }
        }
    }

    fn after_buffering_work(&mut self) {
        if let Some(e) = self.playing {
            if !self.track_settle_pending(e.track) {
                self.complete_playing(e.track);
                self.complete_next();
            }
            if let Some((_, kind)) = self.playing_source {
                self.spotify_copy_for(e, kind);
            }
            self.resolve_ahead();
        }
        self.radio_ask_deferred();
    }

    /// Audible start position for item `id`: failover position if present,
    /// else on an audible-transport backend preserve any seek applied while
    /// opening (e.g. `start_restored`), else `Duration::ZERO`.
    fn start_position_for(&mut self, id: u64) -> Duration {
        if let Some((failed, at)) = self.failover.take()
            && failed == id
        {
            return at;
        }
        if self.audible_transport() {
            let audible = self.playback.position();
            if !audible.is_zero() {
                return audible;
            }
            if !self.position.is_zero() && self.jumped_at.elapsed() < POSITION_SETTLE {
                return self.position;
            }
        }
        Duration::ZERO
    }

    pub(crate) fn playback_event(&mut self, ev: PlaybackEvent) {
        // How long a position report waited to be taken (a busy worker can
        // hold it for a while): the sound went on meanwhile.
        let (ev, late) = match ev {
            PlaybackEvent::PositionAt { id, position, at } => (PlaybackEvent::Position { id, position }, at.elapsed().min(POSITION_SNAP)),
            ev => (ev, Duration::ZERO),
        };
        self.api_audio_event(&ev);
        match ev {
            PlaybackEvent::Started { id } => {
                if self.restarted == Some(id) {
                    self.restarted = None;
                }
                if self.playing.map(|e| e.id) == Some(id) {
                    if self.status == Status::Paused && self.transport.pending() != Some(PendingTransport::Resume) {
                        // User paused while the track was still opening: keep it paused.
                        if let Some((failed, at)) = self.failover.take()
                            && failed == id
                        {
                            self.position = at;
                            self.position_at = Instant::now();
                        }
                        return;
                    }
                    let was_buffering = self.status == Status::Buffering;
                    let entered_playing = was_buffering || self.status == Status::Paused;
                    if entered_playing {
                        self.transport.clear();
                        self.heard_tick();
                        self.status = Status::Playing;
                    }
                    self.position = self.start_position_for(id);
                    self.karaoke.set_live_pos(self.position);
                    self.position_at = Instant::now();
                    self.rate = self.speed;
                    // Wake UI immediately before running post-buffering metadata/preload work.
                    self.publish_transport();
                    if entered_playing {
                        self.after_buffering_work();
                    }
                    self.scrobble_poll();
                    self.discord_update();
                    if was_buffering && self.deferred_next {
                        self.prepare_next(true);
                    } else {
                        self.maybe_prepare_deferred_next();
                    }
                }
            }
            PlaybackEvent::TrackChanged { from, to } => {
                // `play()` over a playing item also reports a change: that one
                // we started ourselves. Only clear `restarted` when it matches
                // `to`, so a stale event from before `play()` cannot wipe it.
                if self.restarted == Some(to) {
                    self.restarted = None;
                    let _ = self.playback.take_next(to);
                    if self.status == Status::Paused && self.transport.pending() != Some(PendingTransport::Resume) {
                        return;
                    }
                    let was_buffering = self.status == Status::Buffering;
                    let entered_playing = was_buffering || self.status == Status::Paused;
                    if entered_playing && self.playing.map(|e| e.id) == Some(to) {
                        self.transport.clear();
                        self.heard_tick();
                        self.status = Status::Playing;
                        self.position = self.start_position_for(to);
                        self.karaoke.set_live_pos(self.position);
                        self.position_at = Instant::now();
                        self.rate = self.speed;
                        self.publish_transport();
                        self.after_buffering_work();
                        self.scrobble_poll();
                        self.discord_update();
                        if was_buffering && self.deferred_next {
                            self.prepare_next(true);
                        } else {
                            self.maybe_prepare_deferred_next();
                        }
                    }
                    return;
                }
                if self.queue.peek_auto_next().map(|e| e.id) == Some(to) {
                    self.advance_gapless(to, None);
                    return;
                }
                // The engine finished what we think is playing and rolled into
                // an outdated preloaded track (e.g. repeat/shuffle/queue
                // changed inside the ring-buffer lead). Never leave the UI
                // frozen at the end of `from`: advance to what is queued now.
                if let Some(ended) = from
                    && self.playing.map(|e| e.id) == Some(ended)
                {
                    log::info!("backend moved from {ended} to stale preloaded {to}; switching to current queue");
                    self.playback.let_go(to);
                    self.clear_async_failures();
                    self.record_end(false, EndReason::Ended);
                    if self.sleep_ended(ended) {
                        return;
                    }
                    match self.queue.advance_auto() {
                        Some(e) => self.start(e),
                        None => {
                            self.stop();
                            self.radio_ran_out();
                        }
                    }
                    return;
                }
                log::debug!("backend changed to {to} (from {from:?}), not the queued next");
            }
            PlaybackEvent::Position { id, position } => {
                // Safety net: if a gapless transition report was missed or
                // dropped and the engine is already reporting progress on the
                // queued next track, catch the queue and UI up immediately.
                if self.playing.map(|e| e.id) != Some(id)
                    && self.restarted.is_none()
                    && self.status == Status::Playing
                    && self.queue.peek_auto_next().map(|e| e.id) == Some(id)
                {
                    log::warn!("position arrived for queued next {id} before TrackChanged; catching up");
                    self.advance_gapless(id, Some(position));
                    return;
                }
                // The engine plays it: a start report that never came (or
                // was taken for another item) must not leave the player in
                // Buffering, where the view freezes the position and the
                // lyrics stop following the words. Ignore an immediate echo of
                // `self.position` (e.g. `Command::Seek` while still opening).
                if self.playing.map(|e| e.id) == Some(id)
                    && self.status == Status::Buffering
                    && position > Duration::ZERO
                    && position != self.position
                {
                    log::info!("item {id} plays without a start report; playing now");
                    self.restarted = None;
                    self.transport.clear();
                    self.heard_tick();
                    self.status = Status::Playing;
                    self.position = position;
                    self.karaoke.set_live_pos(position);
                    self.position_at = Instant::now();
                    self.rate = self.speed;
                    self.publish_transport();
                    self.after_buffering_work();
                    self.scrobble_poll();
                    self.discord_update();
                    if self.deferred_next {
                        self.prepare_next(true);
                    } else {
                        self.maybe_prepare_deferred_next();
                    }
                    return;
                }
                if self.playing.map(|e| e.id) == Some(id) {
                    // Only reset the async failure streak once playback has
                    // actually sustained audible progress, so tracks that fail
                    // immediately after opening cannot bypass the loop guard.
                    if self.status == Status::Playing && position >= Duration::from_secs(3) {
                        self.clear_async_failures();
                    }
                    let stalled = self.reported == Some((id, position));
                    self.reported = Some((id, position));
                    if self.status != Status::Playing {
                        self.position = position;
                        self.karaoke.set_live_pos(position);
                        self.position_at = Instant::now();
                        self.rate = 0.0;
                        return;
                    }
                    // The view extrapolates from its last publish and stops at
                    // the track's end, so it follows what is heard: a small
                    // difference is made up by running a little faster or
                    // slower (never backwards); a far one (a repeat-one loop,
                    // a seek we did not hear about, a long stall) is jumped.
                    let now = Instant::now();
                    let ours = self.position_at_instant(now);
                    // Where the sound is now (a stalled one stands still).
                    let heard = if stalled { position } else { position + late.mul_f64(self.speed) };
                    self.karaoke.set_live_pos(heard);
                    match follow_at(ours, heard, stalled, self.rate, self.speed) {
                        Follow::Keep => {}
                        Follow::Snap => {
                            if self.jumped_at.elapsed() < POSITION_SETTLE {
                                return;
                            }
                            self.position = heard;
                            self.position_at = now;
                            self.rate = if stalled { 0.0 } else { self.speed };
                            self.publish_transport();
                        }
                        Follow::Rate(rate) => {
                            self.position = ours;
                            self.position_at = now;
                            self.rate = rate;
                            self.publish_clock();
                        }
                    }
                    self.maybe_prepare_deferred_next();
                }
            }
            PlaybackEvent::Paused => {
                if !self.audible_transport() {
                    return;
                }
                if self.playing.is_none() || self.playing_source.is_none() || self.status == Status::Stopped {
                    self.transport.clear();
                    return;
                }
                if self.status == Status::Buffering && !self.desired_paused() {
                    // Late `Paused` from a superseded track while a new track opens.
                    return;
                }
                let audible_pos = self.playback.position();
                if self.status == Status::Paused {
                    if self.transport.pending().is_none() && self.position != audible_pos {
                        self.position = audible_pos;
                        self.position_at = Instant::now();
                        self.rate = 0.0;
                        self.publish_transport();
                    }
                    return;
                }
                if self.transport.pending() == Some(PendingTransport::Pause) {
                    self.transport.clear();
                } else {
                    // Engine paused briefly after a rapid Pause->Resume; mirror
                    // audible silence while awaiting `Resumed` (or watchdog).
                    self.transport.request(PendingTransport::Resume);
                }
                self.commit_paused(audible_pos);
            }
            PlaybackEvent::Resumed => {
                if !self.audible_transport() {
                    return;
                }
                if self.playing.is_none() || self.playing_source.is_none() || self.status == Status::Stopped {
                    self.transport.clear();
                    return;
                }
                if self.status == Status::Buffering {
                    // Wait for audible `Started`/`TrackChanged` for the opening track.
                    return;
                }
                if self.status == Status::Playing {
                    if self.transport.pending() == Some(PendingTransport::Resume) {
                        self.transport.clear();
                    }
                    return;
                }
                let audible_pos = self.playback.position();
                if self.transport.pending() == Some(PendingTransport::Resume) {
                    self.transport.clear();
                } else if self.desired_paused() {
                    // Engine resumed briefly before a rapid Resume->Pause took effect.
                    self.transport.request(PendingTransport::Pause);
                }
                self.commit_resumed(audible_pos);
            }
            // Taken as a position above.
            PlaybackEvent::PositionAt { .. } => {}
            PlaybackEvent::PausedElsewhere { id } => {
                if self.playing.map(|e| e.id) == Some(id) {
                    log::info!("item {id} was paused from elsewhere; paused here");
                    self.pause();
                }
            }
            PlaybackEvent::Speed { id, speed } => {
                let speed = f64::from(speed);
                if self.playing.map(|e| e.id) == Some(id) && speed.is_finite() && speed > 0.0 && speed != self.speed {
                    let now = Instant::now();
                    self.position = self.position_at_instant(now);
                    self.position_at = now;
                    self.speed = speed;
                    self.rate = if self.status == Status::Playing { speed } else { 0.0 };
                    self.publish_transport();
                    self.prefer_ahead_again();
                    self.maybe_prepare_deferred_next();
                }
            }
            PlaybackEvent::DeviceError { generation, message } => {
                log::error!("audio output: {message}");
                // A switch whose device did not open: the old one plays on.
                self.playback.drop_device(generation);
                // The same message while one is up only starts it over.
                self.toast_err(nikgob_core::i18n::errors_in(self.locale()).audio_output_failed, None);
            }
            PlaybackEvent::DeviceReady { generation } => self.device_ready(generation),
            PlaybackEvent::Duration { id, duration } => {
                // The library's length wins; the engine's is for a track
                // without one (a stream whose service did not say).
                let Some(e) = self.playing.filter(|e| e.id == id) else { return };
                let ms = u32::try_from(duration.as_millis()).unwrap_or(u32::MAX);
                if ms > 0 {
                    self.scrobble_on_duration_known(e.track, ms);
                    if self.lib.fill_duration(e.track, ms).unwrap_or(false) {
                        self.playing_duration = Some(Duration::from_millis(u64::from(ms)));
                        log::debug!(target: "nikgob_runtime::streams", "{}: its length {ms} ms is the heard one", e.track);
                        self.publish_now_playing();
                        self.maybe_prepare_deferred_next();
                    }
                }
            }
            PlaybackEvent::Quality { id, label } => {
                log::debug!(target: "nikgob_runtime::streams", "item {id} plays as {}", label.text_in(self.locale()));
                self.qualities.retain(|(i, _)| *i != id);
                if self.qualities.len() >= 4 {
                    self.qualities.remove(0);
                }
                self.qualities.push((id, label));
                if self.playing.map(|e| e.id) == Some(id) {
                    // A copy set aside earlier plays after all: it counts again.
                    if let Some((source, kind)) = self.playing_source.filter(|(_, k)| !k.is_local())
                        && self.lib.get_source(source).ok().flatten().is_some_and(|s| !s.available)
                    {
                        log::info!("{kind} copy {source} plays again");
                        if let Err(e) = self.lib.set_source_available(source, true) {
                            log::warn!("{source}: {e}");
                        }
                    }
                    self.publish_now_playing();
                }
            }
            PlaybackEvent::Ended { id } => {
                self.playback.let_go(id);
                if self.playing.map(|e| e.id) == Some(id) {
                    self.clear_async_failures();
                    self.record_end(false, EndReason::Ended);
                    if self.sleep_ended(id) {
                        return;
                    }
                    // Repeat-one with no preload (or preload failed): restart.
                    match self.queue.advance_auto() {
                        Some(e) => self.start(e),
                        None => {
                            self.stop();
                            // A radio still picking its next tracks plays on.
                            self.radio_ran_out();
                        }
                    }
                }
            }
            PlaybackEvent::Error { id, message } => {
                log::error!("playback error on {id}: {message}");
                self.playback.let_go(id);
                let playing = self.playing.filter(|e| e.id == id);
                if playing.is_none() && self.queue.peek_auto_next().is_some_and(|n| n.id == id) {
                    // The preloaded next track: it is tried again (with
                    // all its sources) when its turn comes.
                    return;
                }
                if playing.is_none() {
                    // A track no longer playing (stopped, skipped, replaced
                    // while its stream still answered): not this one's
                    // failure, no skip, no word, no mark on its source.
                    log::info!("error of item {id}, which no longer plays: {message}");
                    return;
                }
                if let Some(e) = playing
                    && let Some((source, kind)) = self.playing_source
                    && kind == SourceKind::Soundcloud
                    && message.contains(OFFICIAL_PLAYER_ROUTE)
                    && self.official_player_tried != Some(e.id)
                {
                    // Only DRM streams: the backend plays the same source
                    // through SoundCloud's own player now.
                    self.official_player_tried = Some(e.id);
                    let skip = self.tried.clone();
                    if let Some((req, again, kind)) = self.request_skipping(e, &skip).filter(|(_, s, _)| *s == source) {
                        log::info!("{}: SoundCloud has it only with DRM, playing it through SoundCloud's player", e.track);
                        let had_stems = req.stems.is_some();
                        self.play_request(e, req, again, kind);
                        self.karaoke_on_track_changed(e, had_stems);
                        self.seek_to_failover(e);
                        return;
                    }
                }
                if let Some(e) = playing
                    && let Some((source, kind)) = self.playing_source
                    && kind == SourceKind::Youtube
                    && youtube_refused_midway(&message)
                    && !self.position.is_zero()
                    && self.stream_retried != Some(e.id)
                {
                    // YouTube refused the stream's URLs after it played a
                    // while (the ~15 s 403): a new stream asks the player
                    // afresh and goes on from here, once.
                    self.stream_retried = Some(e.id);
                    self.failover = Some((e.id, self.position));
                    let skip = self.tried.clone();
                    if let Some((req, again, kind)) = self.request_skipping(e, &skip).filter(|(_, s, _)| *s == source) {
                        log::info!("{}: YouTube refused the stream midway, opening it again", e.track);
                        let had_stems = req.stems.is_some();
                        self.play_request(e, req, again, kind);
                        self.karaoke_on_track_changed(e, had_stems);
                        self.seek_to_failover(e);
                        return;
                    }
                }
                if let Some(e) = playing
                    && let Some((source, kind)) = self.playing_source
                    && kind.service().is_some()
                    && message.contains("rate limited")
                {
                    // The service paused (as the stream opened, or as it
                    // asked for its URL again): not this track's failure,
                    // and no lesson (see `streams::held`). It goes on from
                    // where it stopped: on another copy that plays now, or
                    // whenever its entry starts again.
                    let at = self.position;
                    if !at.is_zero() {
                        self.failover = Some((e.id, at));
                    }
                    self.tried.push(source);
                    let skip = self.tried.clone();
                    if let Some((req, again, other)) = self.request_skipping(e, &skip) {
                        log::info!("{}: {kind} asks to wait; its {other} copy plays", e.track);
                        let had_stems = req.stems.is_some();
                        self.playing_source = None;
                        self.play_request(e, req, again, other);
                        self.karaoke_on_track_changed(e, had_stems);
                        self.position = Duration::ZERO;
                        self.position_at = Instant::now();
                        self.rate = if self.status == Status::Playing { self.speed } else { 0.0 };
                        self.jumped_at = Instant::now();
                        self.seek_to_failover(e);
                        self.preload_next();
                        self.publish_player();
                        return;
                    }
                    let ended = std::mem::replace(&mut self.ended, true);
                    self.playing_source = None;
                    self.hold_position(e.id, at);
                    if self.hold_for_pause(e) {
                        return;
                    }
                    self.drop_held_position(e.id);
                    self.ended = ended;
                    self.playing_source = Some((source, kind));
                }
                if let Some(e) = playing
                    && let Some((source, kind)) = self.playing_source
                    && !self.stream_failed(e.track, source, &message)
                    && kind == SourceKind::Youtube
                {
                    // YouTube's failure, not the video's: its other copies
                    // would hang the same way.
                    let copies = self.lib.sources_of_track(e.track).unwrap_or_default();
                    self.tried
                        .extend(copies.iter().filter(|s| s.kind == SourceKind::Youtube).map(|s| s.id));
                }
                // Where the engine had got to (what it last reported, not
                // the extrapolation: a stream that runs dry stands still).
                if let Some(e) = playing
                    && !self.position.is_zero()
                {
                    self.failover = Some((e.id, self.position));
                }
                if let Some(e) = playing
                    && self.try_next_source(e)
                {
                    return;
                }
                let title = playing
                    .and_then(|e| self.lib.get_track(e.track).ok().flatten())
                    .map(|t| t.title);
                let why = playing.and_then(|e| self.streaming.failures.remove(&e.track));
                let (msg, action) = playback_error_toast(self.locale(), title, why);
                match action {
                    Some((label, link)) => self.toast_open(nikgob_view::ToastKind::Error, msg, label, link),
                    None => self.toast_err(msg, None),
                }
                if playing.is_some() {
                    self.skip_after_async_failure(id, false);
                }
            }
            PlaybackEvent::StemError { id, message } => {
                log::warn!("karaoke stems error on {id}: {message}");
                self.karaoke_on_stem_error(id, message);
            }
        }
    }

    /// What the playing stream is: what it said once opened, else what its
    /// service usually streams. `None` for a local file.
    fn audio_quality(&self) -> Option<String> {
        let service = self.playing_source.and_then(|(_, k)| k.service())?;
        let id = self.playing?.id;
        let known = self.qualities.iter().find(|(i, _)| *i == id).map(|(_, q)| q.text_in(self.locale()));
        Some(known.unwrap_or_else(|| service.nominal_quality().words_in(self.locale())))
    }

    pub(crate) fn publish_player(&mut self) {
        self.publish_player_with(|_| {});
    }

    fn publish_player_with(&mut self, update: impl FnOnce(&mut nikgob_view::ViewState)) {
        // A radio picks more when its queue runs low.
        self.radio_top_up();
        // The view shows another device's zone: this one is the parked view.
        if self.connect.remote() {
            self.publish_parked();
            return;
        }
        let radio = self.radio_view();
        let status = self.status;
        let now = Instant::now();
        let position = self.position_at_instant(now);
        let rate = if status == Status::Playing { self.rate as f32 } else { 0.0 };
        let speed = self.speed as f32;
        let (volume, muted) = (self.volume, self.muted);
        let (shuffle, repeat) = (self.queue.shuffle, self.queue.repeat);
        let origin = self.queue.origin.clone();
        let page = self.context_page_id().and_then(context_page);
        let upcoming: Vec<Entry> = self.queue.upcoming().iter().take(200).copied().collect();
        let history = self.queue.history();
        let history: Vec<Entry> = history[history.len().saturating_sub(HISTORY_SHOWN)..].to_vec();
        let current_entry = self.queue.current().map(|e| e.id);
        let audio_service = self.playing_source.and_then(|(_, k)| k.service());
        let audio_quality = self.audio_quality();
        let soloist = audio_service == Some(StreamKind::Spotify) && self.soloist_ready();
        // The rows of both lists in one query, before the lock.
        let ids: Vec<TrackId> = upcoming.iter().chain(&history).map(|e| e.track).collect();
        let found = self.lib.get_track_rows(&ids).unwrap_or_default();
        let loc = self.locale();
        let why = &self.recs.why;
        let current_why = current_entry.and_then(|e| why.get(&e)).map(|w| w.get(loc).clone());
        let res = &mut self.res;
        let mut rows = |list: &[Entry]| -> Vec<nikgob_view::QueueEntry> {
            list.iter()
                .filter_map(|e| {
                    found.get(&e.track).map(|r| nikgob_view::QueueEntry {
                        entry: e.id,
                        track: res.track_in(r, loc),
                        why: why.get(&e.id).map(|w| w.get(loc).clone()),
                    })
                })
                .collect()
        };
        let next = rows(&upcoming);
        let prev = rows(&history);
        let mut old_next = Vec::new();
        let mut old_prev = Vec::new();
        let mut old_quality = None;
        let mut old_why = None;
        let mut old_radio = None;
        self.publish(|s| {
            update(s);
            let p = &mut s.player;
            p.status = status;
            p.audio_service = audio_service;
            old_quality = std::mem::replace(&mut p.audio_quality, audio_quality);
            p.soloist = soloist;
            p.position = position;
            p.at = now;
            p.rate = rate;
            p.speed = speed;
            p.volume = volume;
            p.muted = muted;
            p.shuffle = shuffle;
            p.repeat = repeat;
            p.set_context(origin, page, loc);
            old_next = std::mem::replace(&mut s.queue.next, next);
            old_prev = std::mem::replace(&mut s.queue.prev, prev);
            s.queue.current_entry = current_entry;
            old_why = std::mem::replace(&mut s.queue.current_why, current_why);
            old_radio = std::mem::replace(&mut s.queue.radio, radio);
        });
        drop(old_quality);
        drop(old_why);
        drop(old_radio);
        if !old_next.is_empty() || !old_prev.is_empty() {
            self.drop_off_loop((old_next, old_prev));
        }
    }

    /// The id of what the queue was started from (see
    /// [`Self::play_context_id`]); after a restart, the one the last run
    /// left, while its queue plays.
    pub(crate) fn context_page_id(&self) -> Option<&str> {
        let restored = self.restored_page.as_ref().filter(|(g, _)| *g == self.queue.generation());
        self.play_context_id.as_deref().or(restored.map(|(_, id)| id.as_str()))
    }

    /// Fast O(1) transport state publish (pause, resume, seek, buffering→playing,
    /// speed) without querying SQLite or rebuilding up to 250 queue rows.
    pub(crate) fn publish_transport(&mut self) {
        if self.connect.remote() {
            self.publish_parked();
            return;
        }
        let status = self.status;
        let now = Instant::now();
        let position = self.position_at_instant(now);
        let rate = if status == Status::Playing { self.rate as f32 } else { 0.0 };
        let speed = self.speed as f32;
        let (volume, muted) = (self.volume, self.muted);
        let audio_service = self.playing_source.and_then(|(_, k)| k.service());
        let audio_quality = self.audio_quality();
        let soloist = audio_service == Some(StreamKind::Spotify) && self.soloist_ready();
        self.publish(|s| {
            let p = &mut s.player;
            p.status = status;
            p.audio_service = audio_service;
            p.audio_quality = audio_quality;
            p.soloist = soloist;
            p.position = position;
            p.at = now;
            p.rate = rate;
            p.speed = speed;
            p.volume = volume;
            p.muted = muted;
        });
    }

    /// Volume and mute only: nothing else of the player or the queue changes.
    pub(crate) fn publish_volume(&mut self) {
        if self.connect.remote() {
            return;
        }
        let (volume, muted) = (self.volume, self.muted);
        self.publish(|s| {
            s.player.volume = volume;
            s.player.muted = muted;
        });
    }

    pub(crate) fn publish_now_playing(&mut self) {
        // The view shows another device's zone: this one is the parked view.
        if self.connect.remote() {
            self.publish_parked();
            return;
        }
        let shown = self.playing.or_else(|| self.resume_at.and(self.queue.current()));
        let current = shown
            .and_then(|e| self.lib.get_track_row(e.track).ok().flatten());
        // The source that plays (a Spotify track may sound from YouTube),
        // else the track's best one.
        let playing = self
            .playing_source
            .filter(|_| self.playing.is_some() && self.playing == shown)
            .and_then(|(id, _)| self.lib.get_source(id).ok().flatten());
        let src = playing.or_else(|| {
            shown.and_then(|e| {
                let active = self.lib.active_source(e.track).ok().flatten();
                let saved = nikgob_core::model::score::SAVED_STREAM;
                if active
                    .as_ref()
                    .is_some_and(|s| s.kind == SourceKind::LocalFile && s.quality_score > saved)
                {
                    return active;
                }
                self.lib
                    .recording_local_source(e.track)
                    .ok()
                    .flatten()
                    .filter(|s| s.quality_score > saved)
                    .or(active)
            })
        });
        let audio_quality = self.audio_quality();
        let changed = self.state.read().player.current.as_ref().map(|r| r.id)
            != current.as_ref().map(|r| r.id);
        let loc = self.state.read().prefs.resolved_locale();
        let row = current.as_ref().map(|r| self.res.track_in(r, loc));
        let mut info = self.res.info_in(current.as_ref(), src.as_ref(), loc);
        if !changed
            && let Some(s) = src.as_ref().filter(|s| s.kind.is_local())
            && let Some(tags) = self.res.facts().get(&self.res.path(&s.locator)).and_then(|f| f.tags)
        {
            info.tags.extend(crate::import::extra_tags_in(&tags, loc));
        }
        if audio_quality.is_some() {
            // «Качество» of a stream: what it gives.
            if let (Some(d), Some(q)) = (info.sound.as_mut(), audio_quality.as_ref()) {
                d.facts.insert(0, (nikgob_core::i18n::player_in(loc).fact_stream.into(), q.clone()));
            }
            info.quality = audio_quality;
        }
        self.playing_duration = row.as_ref().and_then(|r| r.duration);
        self.publish_player_with(|s| {
            s.player.duration = row.as_ref().and_then(|r| r.duration);
            s.player.current = row.clone();
            s.queue.current = row;
            s.info = info;
        });
        if changed {
            if let Some(t) = current.as_ref().map(|r| r.id) {
                self.schedule_track_settle(t);
                self.track_details(t);
            } else {
                self.clear_track_settle();
            }
        }
        // The info window of another track follows the library too.
        self.refresh_track_info();
    }
}

/// A playback error that is YouTube refusing a stream's URLs (every client
/// asked, HTTP 403), not the video's own refusal or a lost connection.
fn youtube_refused_midway(message: &str) -> bool {
    let m = message.to_lowercase();
    (m.contains("refused") || m.contains("http 403")) && !streams::resolve::video_refused(message)
}


/// Formats a playback failure toast and optional settings button for `loc`.
pub(crate) fn playback_error_toast(
    loc: nikgob_core::i18n::Locale,
    title: Option<String>,
    why: Option<(String, Option<nikgob_view::SettingLink>)>,
) -> (String, Option<(&'static str, nikgob_view::Link)>) {
    let err = nikgob_core::i18n::errors_in(loc);
    match (title, why) {
        (Some(t), Some((why, Some(link)))) => (
            format!("{t}: {why}"),
            Some((err.sign_in, nikgob_view::Link::Setting(link))),
        ),
        (Some(t), Some((why, None))) => (format!("{t}: {why}"), None),
        _ => (err.playback_failed.to_owned(), None),
    }
}

