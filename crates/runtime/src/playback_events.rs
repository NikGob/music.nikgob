use super::*;

enum EventJob {
    Write(Event),
    Flush(Sender<()>),
    Shutdown,
}

/// FIFO background writer for playback events (`Start`, `Complete`, `Skip`,
/// `Seek`) so playback commands and UI clicks never stall behind import/sync
/// SQLite write locks.
#[derive(Default)]
pub(crate) struct EventWriter {
    tx: Option<Sender<EventJob>>,
    handle: Option<std::thread::JoinHandle<()>>,
    pending: Arc<std::sync::atomic::AtomicUsize>,
}

impl EventWriter {
    fn ensure_started(&mut self, lib: &Library) -> Option<&Sender<EventJob>> {
        if self.tx.is_none() {
            let (tx, rx) = crossbeam_channel::unbounded();
            let lib = lib.clone();
            let pending = Arc::clone(&self.pending);
            match std::thread::Builder::new()
                .name("nikgob-events".into())
                .spawn(move || event_writer_loop(lib, rx, pending))
            {
                Ok(h) => {
                    self.tx = Some(tx);
                    self.handle = Some(h);
                }
                Err(e) => {
                    log::warn!("events: failed to spawn background writer thread: {e}");
                    return None;
                }
            }
        }
        self.tx.as_ref()
    }

    /// Records a playback event without blocking the main worker thread.
    /// File-backed libraries always persist asynchronously on the FIFO
    /// background thread; in-memory libraries write inline only while the
    /// queue is drained and the writer lock is uncontended, preserving strict
    /// FIFO order in both cases.
    pub(crate) fn record(&mut self, lib: &Library, event: Event) {
        if lib.is_in_memory()
            && self.pending.load(std::sync::atomic::Ordering::Acquire) == 0
        {
            match lib.try_record_event_raw(&event) {
                Ok(Some(_)) => return,
                Ok(None) => {}
                Err(e) => {
                    log::warn!("events: recording {} failed: {e}", event.event_type.as_str());
                    return;
                }
            }
        }
        self.enqueue(lib, event);
    }

    pub(crate) fn enqueue(&mut self, lib: &Library, event: Event) {
        let pending = Arc::clone(&self.pending);
        if let Some(tx) = self.ensure_started(lib) {
            pending.fetch_add(1, std::sync::atomic::Ordering::Release);
            if tx.send(EventJob::Write(event.clone())).is_ok() {
                return;
            }
            pending.fetch_sub(1, std::sync::atomic::Ordering::Release);
        }
        if let Err(e) = lib.record_event_raw(&event) {
            log::warn!("events: recording {} failed: {e}", event.event_type.as_str());
        }
    }

    /// Blocks until every event enqueued before this call is committed to SQLite.
    pub(crate) fn flush(&self) {
        if let Some(tx) = &self.tx {
            let (done_tx, done_rx) = crossbeam_channel::bounded(1);
            if tx.send(EventJob::Flush(done_tx)).is_ok() {
                let _ = done_rx.recv();
            }
        }
    }

    /// Flushes all pending events and joins the background writer thread.
    pub(crate) fn shutdown(&mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(EventJob::Shutdown);
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for EventWriter {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn event_writer_loop(
    lib: Library,
    rx: Receiver<EventJob>,
    pending: Arc<std::sync::atomic::AtomicUsize>,
) {
    let mut batch: Vec<Event> = Vec::new();
    while let Ok(job) = rx.recv() {
        match job {
            EventJob::Write(ev) => {
                batch.clear();
                batch.push(ev);
                let mut flushes: Vec<Sender<()>> = Vec::new();
                let mut stop = false;
                while let Ok(next) = rx.try_recv() {
                    match next {
                        EventJob::Write(ev) => batch.push(ev),
                        EventJob::Flush(done) => flushes.push(done),
                        EventJob::Shutdown => {
                            stop = true;
                            break;
                        }
                    }
                }
                if let Err(e) = lib.record_events_raw(&batch) {
                    log::warn!("events: recording {} playback event(s) failed: {e}", batch.len());
                }
                pending.fetch_sub(batch.len(), std::sync::atomic::Ordering::Release);
                for done in flushes {
                    let _ = done.send(());
                }
                if stop {
                    break;
                }
            }
            EventJob::Flush(done) => {
                let _ = done.send(());
            }
            EventJob::Shutdown => break,
        }
    }
}

/// Up to this far apart, our position and the heard one are the same.
const POSITION_JITTER: Duration = Duration::from_millis(4);
/// Further apart than this, our position jumps to the heard one (a seek, a
/// loop, a long stall); closer, it runs faster or slower until they meet.
pub(super) const POSITION_SNAP: Duration = Duration::from_millis(300);
/// The pace is off by the difference over this (half of it is gone by
/// the next report, a quarter second later) ...
const SLEW_SECS: f64 = 0.5;
/// ... with the pace at most this much off the normal one.
pub(crate) const SLEW_MAX: f64 = 0.25;
/// What to do with our position when the engine reports the heard one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Follow {
    Keep,
    /// Go on from where we are at this pace.
    Rate(f64),
    /// Jump to the heard position.
    Snap,
}

/// How our position `ours` follows the heard one (`stalled`: it has not
/// moved since the last report) while playing at `rate`. It never moves
/// backwards: ahead of a stalled sound it waits, ahead of a moving one it
/// slows down.
#[cfg(test)]
pub(crate) fn follow(ours: Duration, heard: Duration, stalled: bool, rate: f64) -> Follow {
    follow_at(ours, heard, stalled, rate, 1.0)
}

/// [`follow`] for a track whose position moves `speed` seconds a second
/// (a track played faster or slower: positions are its own time).
pub(super) fn follow_at(ours: Duration, heard: Duration, stalled: bool, rate: f64, speed: f64) -> Follow {
    if ours.abs_diff(heard) > POSITION_SNAP {
        return Follow::Snap;
    }
    if stalled && ours >= heard {
        return Follow::Rate(0.0);
    }
    if ours.abs_diff(heard) <= POSITION_JITTER {
        return if rate == speed { Follow::Keep } else { Follow::Rate(speed) };
    }
    let error = heard.as_secs_f64() - ours.as_secs_f64();
    Follow::Rate((speed + error / SLEW_SECS).clamp(speed - SLEW_MAX, speed + SLEW_MAX))
}

/// How the playing track is heard: the time it played,
/// that time weighted by how far the window was from the user (0 focused,
/// 0.5 in view behind another window, 1 hidden) where that is known, and
/// by the volume. Counted between the moments anything of it changes.
#[derive(Default)]
pub(crate) struct Heard {
    since: Option<Instant>,
    played_ms: f64,
    known_ms: f64,
    away_ms: f64,
    volume_ms: f64,
}

impl Heard {
    /// Counting starts over (a new track starts).
    pub(super) fn reset(&mut self) {
        *self = Self { since: Some(Instant::now()), ..Self::default() };
    }

    /// The time since the last tick played (or not) in this state.
    pub(super) fn tick(&mut self, playing: bool, away: Option<f32>, volume: f32) {
        let now = Instant::now();
        let ms = self.since.map_or(0.0, |s| now.duration_since(s).as_secs_f64() * 1000.0);
        self.since = Some(now);
        self.add(ms, playing, away, volume);
    }

    fn add(&mut self, ms: f64, playing: bool, away: Option<f32>, volume: f32) {
        if !playing {
            return;
        }
        self.played_ms += ms;
        self.volume_ms += ms * f64::from(volume);
        if let Some(a) = away {
            self.known_ms += ms;
            self.away_ms += ms * f64::from(a);
        }
    }

    /// The attention (when the window's state covers half the time played
    /// at least) and the mean volume.
    pub(super) fn take(&self) -> (Option<f32>, Option<f32>) {
        if self.played_ms < 1.0 {
            return (None, None);
        }
        let attention = (self.known_ms >= 0.5 * self.played_ms).then(|| (self.away_ms / self.known_ms) as f32);
        (attention, Some((self.volume_ms / self.played_ms) as f32))
    }
}


impl Worker {
    /// Who chose `e`, starting now: what the command said, else the user
    /// when the queue is another one, else the radio or autoplay that
    /// added it, else the queue going on.
    fn origin_of(&mut self, e: Entry) -> EventOrigin {
        let generation = self.queue.generation();
        let new_queue = self.origin_gen != Some(generation);
        self.origin_gen = Some(generation);
        if new_queue && self.autoplay_gen != Some(generation) {
            self.autoplay_entries.clear();
        }
        if let Some(o) = self.next_origin.take() {
            return o;
        }
        if let Some(o) = self.radio_origin(e.id) {
            return o;
        }
        if self.autoplay_owns(e.id) {
            return EventOrigin::Autoplay;
        }
        if new_queue { EventOrigin::Manual } else { EventOrigin::Queue }
    }

    /// Records the start of `e` with who chose it and what plays it.
    pub(super) fn record_start(&mut self, e: Entry, kind: Option<SourceKind>) {
        // Repeat-one starts a new play without changing the queue cursor.
        self.session_saved.mark_dirty();
        let origin = self.origin_of(e);
        // What the radio or autoplay added plays in it, even in the queue
        // of an album it went on after.
        let (context, context_id) = match self.radio_context(e.id) {
            Some((ctx, id)) => (ctx, Some(id)),
            None => (self.play_context, self.play_context_id.clone()),
        };
        self.ended = false;
        self.heard.reset();
        // Who plays it: whoever added or picked it, else whoever's queue it is;
        // when this local device is in guest mode, every play is Guest.
        self.play_actor = if self.local_is_guest() {
            Some(nikgob_core::settings::ApiActor::Guest)
        } else {
            self.entry_actor.get(&e.id).copied().unwrap_or(self.queue_actor)
        };
        if self.entry_actor.len() > ENTRY_ACTORS_KEPT {
            let live: std::collections::HashSet<u64> =
                self.queue.history().iter().chain(self.queue.upcoming()).map(|x| x.id).chain([e.id]).collect();
            self.entry_actor.retain(|id, _| live.contains(id));
        }
        self.radio_mark_visited(e.id);
        let meta = EventMeta { origin: Some(origin), context_id, actor: self.play_actor, ..EventMeta::default() };
        self.record_playback_event(e.track, EventType::Start, kind, Some(0), context, meta);
        self.turn.lap("start recorded");
        if self.queue_teaches() {
            self.recs_started(e.track, origin, context);
        }
        self.turn.lap("recs session");
        self.scrobble_track_started(e);
        if self.play_actor != Some(nikgob_core::settings::ApiActor::Guest) {
            self.home_input_changed();
        }
    }

    /// Stamps a playback event lock-free and enqueues it onto the FIFO
    /// background writer so playback never stalls on SQLite write locks.
    pub(super) fn record_playback_event(
        &mut self,
        track: TrackId,
        event_type: EventType,
        source_kind: Option<SourceKind>,
        position_ms: Option<u32>,
        context: EventContext,
        meta: EventMeta,
    ) {
        let event = self.lib.make_event(track, event_type, source_kind, position_ms, context, meta);
        self.event_writer.record(&self.lib, event);
    }

    /// The playing track's [`Heard`] counts the time since its last tick,
    /// in the state the player and the window are in.
    pub(crate) fn heard_tick(&mut self) {
        let playing = self.status == Status::Playing;
        let away = self.window_away();
        let volume = if self.muted { 0.0 } else { self.volume };
        self.heard.tick(playing, away, volume);
    }

    /// Whether this local device itself has `MeshScope::Guest` in the mesh.
    pub(crate) fn local_is_guest(&self) -> bool {
        self.state.read().mesh.this.scope == nikgob_view::MeshScope::Guest
    }

    /// Whether the current command runs with Guest restrictions (either via a
    /// Guest API token/device or because this local device is in guest mode).
    pub(crate) fn is_guest(&self) -> bool {
        self.api.actor == Some(nikgob_core::settings::ApiActor::Guest) || self.local_is_guest()
    }

    /// The actor of the API request that runs now (its token's), `None`
    /// the owner (an owner's token, the window). When the local device is set
    /// to `MeshScope::Guest`, defaults to `Guest`.
    pub(crate) fn api_actor(&self) -> Option<nikgob_core::settings::ApiActor> {
        if self.local_is_guest() {
            return Some(nikgob_core::settings::ApiActor::Guest);
        }
        self.api.actor.filter(|a| *a != nikgob_core::settings::ApiActor::Owner)
    }

    /// The user picks something else to play (`origin` of what comes): the
    /// playing track ends here.
    pub(crate) fn user_switch(&mut self, origin: EventOrigin) {
        self.bump_play_intent();
        if !self.ended {
            self.record_end(true, EndReason::UserPick);
        }
        self.next_origin = Some(origin);
        // Whoever asked for the new queue (an API request's token while its
        // commands run; the window: the owner) plays it from now on.
        self.queue_actor = self.api_actor();
    }

    /// The user picks another entry of the queue that plays (`origin` of
    /// what comes): the playing track ends here, the picked `entry` plays
    /// as whoever picked it, and the queue stays whose it was (after a
    /// guest's pick in the owner's queue the next song is the owner's).
    pub(crate) fn user_pick(&mut self, origin: EventOrigin, entry: u64) {
        if !self.ended {
            // Navigating inside the same queue (Previous / jumping to a row)
            // must not punish the radio or wipe the upcoming queue tail.
            self.record_end_with(true, EndReason::UserPick, false);
        }
        self.next_origin = Some(origin);
        let by = self.api_actor();
        if by == self.queue_actor {
            self.entry_actor.remove(&entry);
        } else {
            self.entry_actor.insert(entry, by);
        }
    }

    /// Whether the play that plays teaches the live recommendations (the
    /// session, the skip and next-start models): the owner's and an
    /// agent's do; a guest's never, the voice assistant's are background
    /// (as in the history the mixes are made of).
    pub(super) fn queue_teaches(&self) -> bool {
        teaches_live_recs(self.play_actor)
    }

    /// Who ends or seeks the song that plays: an API request's token
    /// while its commands run (the voice assistant's «дальше» is its own;
    /// an owner's token is the owner, as the window is), else whoever
    /// plays it.
    pub(super) fn hand_actor(&self) -> Option<nikgob_core::settings::ApiActor> {
        self.api_actor().or(self.play_actor)
    }

    /// The app closes: the playing (or paused) track ends as it is.
    pub(crate) fn record_closed(&mut self) {
        if !self.ended && self.playing.is_some() {
            self.record_end(true, EndReason::AppClosed);
        }
    }

    /// Records how the current track ended (`reason`): a skip before 90 %,
    /// else complete; once per start.
    pub(crate) fn record_end(&mut self, by_user: bool, reason: EndReason) {
        self.record_end_with(by_user, reason, true);
    }

    fn record_end_with(&mut self, by_user: bool, reason: EndReason, steer_radio: bool) {
        let Some(e) = self.playing else { return };
        if self.ended {
            return;
        }
        self.scrobble_poll();
        self.ended = true;
        if let Some((source, SourceKind::Youtube)) = self.playing_source {
            self.analyse_played(e.track, source);
        }
        let pos = self.position_now();
        let dur = self
            .lib
            .get_track(e.track)
            .ok()
            .flatten()
            .and_then(|t| t.duration_ms);
        let complete = !by_user
            || dur.is_some_and(|d| pos.as_millis() as f64 >= f64::from(d) * 0.9);
        let position_ms = pos.as_millis() as u32;
        // Who ended it: a guest's «дальше» on the owner's song is the
        // guest's, never the owner's skip.
        let actor = self.hand_actor();
        let guest = Some(nikgob_core::settings::ApiActor::Guest);
        if reason != EndReason::AppClosed {
            if self.queue_teaches() && teaches_live_recs(actor) {
                self.recs_played();
                if steer_radio || complete {
                    self.recs_ended(e.track, complete, position_ms, dur);
                }
            }
            // After the session: the radio reads its verdict (a radio the
            // assistant started still follows its skips; a guest's plays
            // and skips steer nothing). Queue navigation (Previous / jump)
            // leaves the queue tail and skip streak untouched.
            if steer_radio && self.play_actor != guest && actor != guest {
                self.radio_feedback(e.track, complete, position_ms, dur);
            }
            // «Дальше» on a guest is a skip at any point of it, except when
            // triggered by a Guest actor (never alter owner Playlist-Plus runs).
            if self.play_actor != guest && actor != guest {
                self.plus_ended(e.id, reason == EndReason::UserNext || (by_user && !complete));
            }
        }
        self.heard_tick();
        let (attention, volume) = self.heard.take();
        let meta = EventMeta { end_reason: Some(reason), attention, volume, actor, ..EventMeta::default() };
        self.record_playback_event(
            e.track,
            if complete {
                EventType::Complete
            } else {
                EventType::Skip
            },
            None,
            Some(position_ms),
            self.play_context,
            meta,
        );
    }

}

/// Whether the plays of a queue started by `actor` (`None`: the owner, in
/// the window) teach the live recommendations ([`Worker::queue_teaches`]).
pub(crate) fn teaches_live_recs(actor: Option<nikgob_core::settings::ApiActor>) -> bool {
    !matches!(actor, Some(nikgob_core::settings::ApiActor::Guest | nikgob_core::settings::ApiActor::Assistant))
}

