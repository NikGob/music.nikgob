//! The audio callback: [`fastframe_audio::Render`] over a lock-free ring.
//!
//! Real-time rules: no locks, no allocation, no I/O, no logging. The decoder
//! thread feeds interleaved `f32` frames (already at the device rate and
//! channel count) into an SPSC ring and describes *where* things happen in
//! that stream with [`Mark`]s on a second SPSC queue. This is what makes
//! events and position sample-exact: a mark says "from sample `at` of the
//! stream onwards, item X plays", and the callback applies it when its own
//! read counter reaches `at`, in the middle of a block if need be.
//!
//! Two kinds of marks exist:
//! * a *cut* is a natural boundary inside the stream (gapless transition,
//!   crossfade start, end of the last item);
//! * a *flush* means everything before `at` is stale (seek, replace, stop,
//!   new device configuration): the callback fades out the stale audio over a
//!   few milliseconds, skips to `at`, and fades the new audio in.

use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use fastframe_audio::Render;
use rtrb::{Consumer, Producer};

use crate::eq::Eq;
use crate::glide::Glide;
use crate::shared::{CursorSnapshot, PlayClock, Shared, frames_to_ns, ns_to_frames, volume_curve};
use crate::types::Speed;

/// Length of the de-click ramps around flushes.
const DECLICK_MS: u32 = 5;
/// Fade before the device is paused / after it resumes.
const PAUSE_FADE_MS: u32 = 8;
const RESUME_FADE_MS: u32 = 6;
/// Maximum prebuffer demanded by the starting gate before a newly started or
/// seeked item begins sounding, even when a backend asks for a larger block.
const START_PREBUFFER_MS: u32 = 12;
/// Volume smoothing time constant.
const VOLUME_TAU_MS: f32 = 8.0;
/// Duration of a full 0.0 <-> 1.0 vocal mix level glide, milliseconds.
const VOCAL_GLIDE_MS: u32 = 30;
/// Level above which the soft limiter starts to bend the signal (about -1 dBFS).
const LIMITER_KNEE: f32 = 0.89;
/// Ramp out when the ring is about to run dry, and back in when audio
/// returns, so a dropout is a short gap instead of a click.
const DROPOUT_FADE_US: u64 = 1500;
/// A callback this much later than the audio the previous one gave lasts is
/// late: with a 10 ms device period most of the device buffer has been
/// played meanwhile. A device that takes its whole buffer at a time
/// (PulseAudio: 90 ms every 90 ms) is on time at its own period.
const LATE_CALLBACK: Duration = Duration::from_millis(25);

/// Which item starts playing, and where in it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Start {
    pub id: u64,
    /// Position of the item's first sample of this stretch.
    pub pos_ns: u64,
    /// Tell the application (`Started` / `TrackChanged`). False for seeks
    /// and device reconfiguration.
    pub announce: bool,
    /// How fast the item's position moves: its timeline advances this many
    /// seconds for every second of sound.
    pub speed: Speed,
    /// Whether parallel vocal stem frames travel on `vocal_ring` for this
    /// stretch (dual-stem karaoke mode).
    pub has_vocals: bool,
}

/// A position in the sample stream where something changes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Mark {
    /// Absolute index (in samples, all channels) in the pushed stream.
    pub at: u64,
    /// Absolute index (in samples, all channels) in the pushed vocal stream.
    pub vocal_at: u64,
    /// Everything before `at` is stale.
    pub flush: bool,
    /// On a cut: the samples from `at` up to this index are dropped when
    /// the callback gets to `at` (an item that began here was started over
    /// before anyone heard it; what follows the dropped stretch is its new
    /// beginning). What is before `at` plays as it is.
    pub skip_to: Option<u64>,
    /// Companion skip target in `vocal_ring` when `skip_to` is `Some`.
    pub vocal_skip_to: u64,
    /// Device configuration generation the stream was produced for.
    pub cfg_gen: u32,
    /// Flush generation, echoed back through the cursor once applied.
    pub gen_id: u64,
    pub ended: Option<u64>,
    pub start: Option<Start>,
}

/// What the callback tells the control thread.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum CbEvent {
    Started {
        id: u64,
        offset_frames: usize,
    },
    Changed {
        from: u64,
        to: u64,
        offset_frames: usize,
    },
    /// The item ended and nothing followed it.
    Ended {
        id: u64,
        offset_frames: usize,
    },
    /// The pause fade finished: silence begins at `offset_frames`.
    PauseReady {
        offset_frames: usize,
    },
    /// Audio resumed rendering after a pause at `offset_frames`.
    Resumed {
        offset_frames: usize,
    },
    /// Equalizer filters finished ringing out after pause.
    EqRingDone,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum PendingAnnounce {
    Started(u64),
    Changed { from: u64, to: u64 },
}

struct Pending {
    fade_end_at: u64,
    mark: Mark,
}

pub(crate) struct Renderer {
    ring: Consumer<f32>,
    vocal_ring: Consumer<f32>,
    marks: Consumer<Mark>,
    events: Producer<CbEvent>,
    sh: Arc<Shared>,
    clock: Arc<OnceLock<PlayClock>>,

    rate: u32,
    ch: usize,
    cfg_gen: u32,
    awaiting_sync: bool,
    /// Samples consumed (or skipped) from the ring so far.
    popped: u64,
    /// Samples consumed (or skipped) from the vocal ring so far.
    vocal_popped: u64,
    /// Whether the current audible stretch carries parallel vocal frames.
    has_vocals: bool,
    /// Current smoothed instrumental and vocal stem mix gains (each `0.0..=1.0`).
    stem_mix: StemMix,
    /// Maximum stem gain change per frame (~30 ms full sweep).
    vocal_step: f32,

    cur: Option<u64>,
    base_ns: u64,
    cur_frames: u64,
    /// Speed of the audible item (see [`Start::speed`]).
    speed: Speed,
    moving: bool,
    applied_gen: u64,

    clock_base_ns: u64,
    rendered: u64,

    env: f32,
    env_target: f32,
    env_step: f32,
    pausing: bool,
    holding: bool,
    seen_pause_gen: u32,
    seen_resume_gen: u32,
    pending: Option<Pending>,

    vol: f32,
    vol_k: f32,
    /// The fade's level now (see [`Shared::fade_level`]), where it glides
    /// to, by how much a frame, and the `fade_gen` seen last.
    fade: f32,
    fade_target: f32,
    fade_step: f32,
    fade_gen: u32,
    /// The duck's gain, gliding (see [`Shared::duck`]), and the
    /// `duck_gen` seen last.
    duck: Glide,
    duck_gen: u32,
    declick_frames: u64,
    pause_frames: u64,
    resume_frames: u64,
    dropout_frames: u64,
    start_prebuffer_frames: usize,
    /// The device buffer asked for, in frames (0: unknown).
    device_buffer_frames: u64,
    /// The envelope is fading out (or out) because the ring ran short.
    dropout: bool,
    /// A flush started the current item and none of it has sounded yet.
    fresh: bool,
    /// Deferred `Started`/`Changed` emitted when the item's first real audio
    /// frame enters the output buffer (never while `starting` writes silence).
    pending_announce: Option<PendingAnnounce>,
    /// True after leaving `holding` on resume until the first resumed audio
    /// frame renders into the output buffer.
    resume_due: bool,
    /// When the previous callback of steady playback came, and the frames
    /// it took.
    last_callback: Option<(Instant, usize)>,
    /// The device has asked for less than its whole buffer: one that asks
    /// for all of it then had drained.
    asks_in_parts: bool,
    eq: Eq,
    /// Waiting for EQ filter state to finish ringing out into silence.
    eq_ring_done_due: bool,
}

impl Renderer {
    pub(crate) fn new(
        ring: Consumer<f32>,
        vocal_ring: Consumer<f32>,
        marks: Consumer<Mark>,
        events: Producer<CbEvent>,
        sh: Arc<Shared>,
        clock: Arc<OnceLock<PlayClock>>,
    ) -> Self {
        let vol = sh.volume_gain();
        let (inst, vocal) = sh.stem_targets();
        Self {
            ring,
            vocal_ring,
            marks,
            events,
            sh,
            clock,
            rate: 0,
            ch: 0,
            cfg_gen: 0,
            awaiting_sync: true,
            popped: 0,
            vocal_popped: 0,
            has_vocals: false,
            stem_mix: StemMix { inst, vocal },
            vocal_step: 1.0,
            cur: None,
            base_ns: 0,
            cur_frames: 0,
            speed: Speed::ONE,
            moving: false,
            applied_gen: 0,
            clock_base_ns: 0,
            rendered: 0,
            env: 0.0,
            env_target: 1.0,
            env_step: 1.0,
            pausing: false,
            holding: false,
            seen_pause_gen: 0,
            seen_resume_gen: 0,
            pending: None,
            vol,
            vol_k: 1.0,
            fade: 1.0,
            fade_target: 1.0,
            fade_step: 1.0,
            fade_gen: 0,
            duck: Glide::new(),
            duck_gen: 0,
            declick_frames: 1,
            pause_frames: 1,
            resume_frames: 1,
            dropout_frames: 1,
            start_prebuffer_frames: 1,
            device_buffer_frames: 0,
            dropout: false,
            fresh: false,
            pending_announce: None,
            resume_due: false,
            last_callback: None,
            asks_in_parts: false,
            eq: Eq::new(),
            eq_ring_done_due: false,
        }
    }

    /// Position of the audible item on its own timeline: where this
    /// stretch began plus the frames played since, at the item's speed.
    fn item_pos_ns(&self) -> u64 {
        self.base_ns
            + self
                .speed
                .item_ns(frames_to_ns(self.cur_frames, self.rate))
    }

    /// The device was reconfigured and the decoder has not answered yet
    /// (offline harness).
    pub(crate) fn waiting_for_decoder(&self) -> bool {
        self.awaiting_sync && self.marks.slots() == 0
    }

    /// Samples currently readable in lockstep for the active playback mode.
    fn available_samples(&self) -> usize {
        if self.has_vocals {
            self.ring.slots().min(self.vocal_ring.slots())
        } else {
            self.ring.slots()
        }
    }

    /// Samples currently readable from the ring (offline harness).
    pub(crate) fn ring_available(&self) -> usize {
        self.available_samples()
    }

    fn push_event(&mut self, event: CbEvent) {
        // A full event queue means the control thread is gone or stuck;
        // dropping an event is better than blocking the audio thread.
        let _ = self.events.push(event);
    }

    fn publish_cursor(&self, offset_frames: usize) {
        let pos = self.item_pos_ns();
        let clock_ns =
            self.clock_base_ns + frames_to_ns(self.rendered + offset_frames as u64, self.rate);
        self.sh.cursor.write(CursorSnapshot {
            has_item: self.cur.is_some(),
            moving: self.moving && self.cur.is_some(),
            id: self.cur.unwrap_or(0),
            pos_ns: pos,
            clock_ns,
            applied_gen: self.applied_gen,
            speed: self.speed,
        });
    }

    fn update_control(&mut self) {
        let want_pause = self.sh.pause_req.load(Ordering::Acquire);
        let pause_gen = self.sh.pause_gen.load(Ordering::Acquire);
        let resume_gen = self.sh.resume_gen.load(Ordering::Acquire);
        if want_pause && (!self.pausing || pause_gen != self.seen_pause_gen) {
            self.seen_pause_gen = pause_gen;
            self.seen_resume_gen = resume_gen;
            self.pausing = true;
            self.dropout = false;
            self.resume_due = false;
            if self.holding || self.cur.is_none() || self.env <= 0.0 {
                self.env = 0.0;
                self.enter_hold(0);
            } else {
                self.env_target = 0.0;
                self.env_step = self.env.max(0.001) / self.pause_frames as f32;
            }
        } else if !want_pause && (self.pausing || resume_gen != self.seen_resume_gen) {
            self.seen_pause_gen = pause_gen;
            let gen_changed = resume_gen != self.seen_resume_gen;
            self.seen_resume_gen = resume_gen;
            let was_holding = self.holding;
            if self.pausing {
                self.pausing = false;
                self.holding = false;
                self.env_target = 1.0;
                self.env_step = 1.0 / self.resume_frames as f32;
                self.moving = false;
                self.eq_ring_done_due = false;
                if !self.eq.ringing() {
                    // Whatever the filters hold is from before the pause.
                    self.eq.reset();
                }
            }
            if was_holding || gen_changed {
                self.resume_due = true;
            }
        }
    }

    fn enter_hold(&mut self, offset_frames: usize) {
        self.holding = true;
        self.moving = false;
        self.resume_due = false;
        // Audible pause happens right as the fade hits silence; do NOT block
        // PauseReady on the 250 ms EQ filter ring-out tail.
        self.push_event(CbEvent::PauseReady { offset_frames });
        if self.eq.ringing() {
            self.eq_ring_done_due = true;
        } else {
            self.eq_ring_done_due = false;
            self.push_event(CbEvent::EqRingDone);
        }
        self.publish_cursor(offset_frames);
    }

    /// Applies queued flush marks. Only the newest matters: everything the
    /// older ones described is stale too.
    fn drain_flush_marks(&mut self, offset_frames: usize) {
        loop {
            let queued = self.marks.slots();
            if queued == 0 {
                return;
            }
            let Ok(chunk) = self.marks.read_chunk(queued) else {
                return;
            };
            let (a, b) = chunk.as_slices();
            let mut last = None;
            for (i, m) in a.iter().chain(b.iter()).enumerate() {
                if m.flush && m.cfg_gen == self.cfg_gen {
                    last = Some((i, *m));
                }
            }
            match last {
                Some((i, mark)) => {
                    chunk.commit(i + 1);
                    self.apply_flush(mark, offset_frames);
                    // More may have arrived meanwhile; look again.
                }
                None => {
                    if self.awaiting_sync {
                        // Nothing matches the new configuration yet; all of
                        // it describes the old one.
                        chunk.commit_all();
                    }
                    return;
                }
            }
        }
    }

    fn apply_flush(&mut self, mark: Mark, offset_frames: usize) {
        let immediate = if self.awaiting_sync {
            self.awaiting_sync = false;
            true
        } else {
            false
        };
        if !immediate {
            if let Some(p) = &mut self.pending {
                p.mark = mark;
                return;
            }
            let stale_samples = if self.has_vocals {
                mark.at
                    .saturating_sub(self.popped)
                    .min(mark.vocal_at.saturating_sub(self.vocal_popped))
            } else {
                mark.at.saturating_sub(self.popped)
            };
            let audible = self.env > 0.02
                && self.cur.is_some()
                && !self.pausing
                && !self.holding
                && stale_samples > 0;
            if audible {
                let stale_frames = stale_samples / self.ch as u64;
                let fade = self.declick_frames.min(stale_frames);
                if fade > 0 {
                    self.env_target = 0.0;
                    self.env_step = self.env / fade as f32;
                    self.pending = Some(Pending {
                        fade_end_at: self.popped + fade * self.ch as u64,
                        mark,
                    });
                    return;
                }
            }
        }
        self.pending = None;
        self.do_flush(mark, offset_frames);
    }

    fn do_flush(&mut self, mark: Mark, offset_frames: usize) {
        let stale = mark.at.saturating_sub(self.popped) as usize;
        let stale = stale.min(self.ring.slots());
        if stale > 0
            && let Ok(chunk) = self.ring.read_chunk(stale)
        {
            chunk.commit_all();
        }
        self.popped = self.popped.max(mark.at.min(self.popped + stale as u64));

        let vocal_stale = mark.vocal_at.saturating_sub(self.vocal_popped) as usize;
        let vocal_stale = vocal_stale.min(self.vocal_ring.slots());
        if vocal_stale > 0
            && let Ok(chunk) = self.vocal_ring.read_chunk(vocal_stale)
        {
            chunk.commit_all();
        }
        self.vocal_popped = self
            .vocal_popped
            .max(mark.vocal_at.min(self.vocal_popped + vocal_stale as u64));

        let replaces_item = match mark.start {
            None => true,
            Some(s) => s.announce || self.cur != Some(s.id),
        };
        if replaces_item {
            self.resume_due = false;
        }
        self.cur_frames = 0;
        self.moving = false;
        self.schedule_announce(mark.ended, mark.start, offset_frames);
        self.cur = mark.start.map(|s| s.id);
        self.base_ns = mark.start.map_or(0, |s| s.pos_ns);
        self.speed = mark.start.map_or(Speed::ONE, |s| s.speed);
        self.has_vocals = mark.start.is_some_and(|s| s.has_vocals);
        // Audio is at silence across a flush, so snap the smoothed stem mix
        // gains to target immediately without an audible start glide.
        let (inst, vocal) = self.sh.stem_targets();
        self.stem_mix = StemMix { inst, vocal };
        self.fresh = mark.start.is_some();
        self.dropout = false;
        self.eq.reset();
        if mark.start.is_some() && !self.pausing && !self.holding {
            self.env = 0.0;
            self.env_target = 1.0;
            self.env_step = 1.0 / self.declick_frames as f32;
        }
        self.applied_gen = mark.gen_id;
        self.publish_cursor(offset_frames);
    }

    fn flush_pending_announce(&mut self, offset_frames: usize) {
        if let Some(ev) = self.pending_announce.take() {
            match ev {
                PendingAnnounce::Started(id) => {
                    self.push_event(CbEvent::Started { id, offset_frames });
                }
                PendingAnnounce::Changed { from, to } => {
                    self.push_event(CbEvent::Changed {
                        from,
                        to,
                        offset_frames,
                    });
                }
            }
        }
    }

    /// Queues the `Started` / `Changed` event implied by a transition so it
    /// fires when the first real sample of the new item enters the output
    /// buffer, or emits `Ended` immediately at `offset_frames`.
    fn schedule_announce(&mut self, ended: Option<u64>, start: Option<Start>, offset_frames: usize) {
        // If a previously queued item never rendered a single audible frame
        // before being superseded, preserve what was actually heard before it.
        let heard_cur = match self.pending_announce {
            Some(PendingAnnounce::Started(_)) => None,
            Some(PendingAnnounce::Changed { from, .. }) => Some(from),
            None => self.cur,
        };
        match (ended, start) {
            (Some(from), Some(s)) => {
                if self.pending_announce.is_some() {
                    self.flush_pending_announce(offset_frames);
                }
                self.pending_announce = Some(PendingAnnounce::Changed { from, to: s.id });
            }
            (Some(id), None) => {
                if self.pending_announce.is_some() {
                    self.flush_pending_announce(offset_frames);
                }
                self.push_event(CbEvent::Ended { id, offset_frames });
            }
            // Another item than the audible one is always a track change,
            // even on a reconfiguration flush: that flush swallowed the
            // boundary mark which would have announced it.
            (None, Some(s)) => match heard_cur {
                Some(from) if from != s.id => {
                    self.pending_announce = Some(PendingAnnounce::Changed { from, to: s.id });
                }
                // The same id played anew (a restart, or the next source of
                // the same queue entry): a start the listener must hear of.
                Some(_) if s.announce => {
                    self.pending_announce = Some(PendingAnnounce::Started(s.id));
                }
                Some(_) => {}
                None if s.announce => {
                    self.pending_announce = Some(PendingAnnounce::Started(s.id));
                }
                None => {}
            },
            (None, None) => {
                self.pending_announce = None;
            }
        }
    }

    fn apply_boundary(&mut self, mark: Mark, offset_frames: usize) {
        let was_vocals = self.has_vocals;
        let next_vocals = mark.start.is_some_and(|s| s.has_vocals);
        let reset_eq = mark.skip_to.is_some()
            || mark
                .start
                .is_some_and(|s| self.cur != Some(s.id) || mark.ended.is_some());
        self.schedule_announce(mark.ended, mark.start, offset_frames);
        self.cur = mark.start.map(|s| s.id);
        self.base_ns = mark.start.map_or(0, |s| s.pos_ns);
        self.speed = mark.start.map_or(Speed::ONE, |s| s.speed);
        self.has_vocals = next_vocals;
        if !was_vocals && next_vocals {
            let (inst, vocal) = self.sh.stem_targets();
            self.stem_mix = StemMix { inst, vocal };
        }
        self.cur_frames = 0;
        if reset_eq {
            self.eq.reset();
        }
        if mark.start.is_none() {
            self.moving = false;
            self.resume_due = false;
            self.sh
                .end_frame
                .store(self.rendered + offset_frames as u64, Ordering::Release);
        }
        self.publish_cursor(offset_frames);
    }

    /// Drops the ring's samples up to index `to` of the pushed stream (see
    /// [`Mark::skip_to`]). They were pushed before the mark that asks for
    /// it, so they are all there.
    fn skip_to(&mut self, to: u64) {
        let n = usize::try_from(to.saturating_sub(self.popped)).unwrap_or(usize::MAX);
        let n = n.min(self.ring.slots());
        if n > 0
            && let Ok(chunk) = self.ring.read_chunk(n)
        {
            chunk.commit_all();
        }
        self.popped += n as u64;
    }

    /// Drops `vocal_ring`'s samples up to index `to` of the pushed vocal stream.
    fn skip_vocal_to(&mut self, to: u64) {
        let n = usize::try_from(to.saturating_sub(self.vocal_popped)).unwrap_or(usize::MAX);
        let n = n.min(self.vocal_ring.slots());
        if n > 0
            && let Ok(chunk) = self.vocal_ring.read_chunk(n)
        {
            chunk.commit_all();
        }
        self.vocal_popped += n as u64;
    }

    /// The fade-out before a flush ran its course: perform the flush.
    fn finish_pending(&mut self, offset_frames: usize) {
        if let Some(p) = self.pending.take() {
            self.do_flush(p.mark, offset_frames);
        }
    }

    /// Applies envelope, tap, volume and limiter to one segment of freshly
    /// read samples.
    fn shape(&mut self, seg: &mut [f32]) {
        for s in seg.iter_mut() {
            if !s.is_finite() {
                *s = 0.0;
            }
        }
        let ch = self.ch;
        if self.env != 1.0 || self.env_target != 1.0 {
            for frame in seg.chunks_exact_mut(ch) {
                if self.env < self.env_target {
                    self.env = (self.env + self.env_step).min(self.env_target);
                } else if self.env > self.env_target {
                    self.env = (self.env - self.env_step).max(self.env_target);
                }
                for s in frame {
                    *s *= self.env;
                }
            }
        }
        // The equalizer comes before the volume and the limiter, so a
        // boost is caught by the limiter, and before the visualizer, which
        // shows what is heard.
        self.eq.process(&self.sh, seg, ch);
        // The visualizer sees the music before the user's volume.
        self.sh.tap.write_interleaved(seg, ch);

        self.take_fade();
        self.take_duck();
        if self.fade != self.fade_target || self.duck.moving() {
            // The fade and the duck glide frame by frame; the volume
            // follows them.
            let volume = self.sh.volume_gain();
            for frame in seg.chunks_exact_mut(ch) {
                if self.fade < self.fade_target {
                    self.fade = (self.fade + self.fade_step).min(self.fade_target);
                } else if self.fade > self.fade_target {
                    self.fade = (self.fade - self.fade_step).max(self.fade_target);
                }
                let target = volume * volume_curve(self.fade) * self.duck.advance();
                self.vol += (target - self.vol) * self.vol_k;
                for s in frame {
                    *s = soft_limit(*s * self.vol);
                }
            }
            return;
        }
        let target = self.sh.volume_gain() * volume_curve(self.fade) * self.duck.gain();
        if (target - self.vol).abs() > 1e-6 {
            for frame in seg.chunks_exact_mut(ch) {
                self.vol += (target - self.vol) * self.vol_k;
                for s in frame {
                    *s = soft_limit(*s * self.vol);
                }
            }
            if (target - self.vol).abs() <= 1e-6 {
                self.vol = target;
            }
        } else {
            self.vol = target;
            for s in seg.iter_mut() {
                *s = soft_limit(*s * target);
            }
        }
    }

    /// A new fade asked for ([`Shared::fade_level`]): where it goes and at
    /// what pace from where it is.
    fn take_fade(&mut self) {
        let fade_gen = self.sh.fade_gen.load(Ordering::Acquire);
        if fade_gen == self.fade_gen {
            return;
        }
        self.fade_gen = fade_gen;
        let level = f32::from_bits(self.sh.fade_level.load(Ordering::Relaxed));
        self.fade_target = if level.is_finite() { level.clamp(0.0, 1.0) } else { 1.0 };
        let frames = ns_to_frames(self.sh.fade_over_ns.load(Ordering::Relaxed), self.rate.max(1));
        if frames == 0 {
            self.fade = self.fade_target;
        } else {
            self.fade_step = ((self.fade_target - self.fade).abs() / frames as f32).max(f32::MIN_POSITIVE);
        }
    }

    /// A new duck asked for ([`Shared::duck`]): the gain glides there
    /// from where it is.
    fn take_duck(&mut self) {
        let duck_gen = self.sh.duck_gen.load(Ordering::Acquire);
        if duck_gen == self.duck_gen {
            return;
        }
        self.duck_gen = duck_gen;
        // One request whole: a newer one read here is applied again at its
        // own `duck_gen`, from where this one got to.
        let (gain, over) = self.sh.duck();
        let ns = u64::try_from(over.as_nanos()).unwrap_or(u64::MAX);
        self.duck.set(gain, ns_to_frames(ns, self.rate.max(1)));
    }

    /// Counts callbacks of steady playback that came late or found the
    /// device buffer (nearly) drained: the device played silence meanwhile,
    /// which no ring counter sees. Also keeps the ring's low-water mark.
    fn note_timing(&mut self, now: Instant, frames: usize) {
        let steady = self.cur.is_some()
            && self.moving
            && !self.pausing
            && !self.holding
            && !self.awaiting_sync
            && self.pending.is_none();
        let previous = self.last_callback.take();
        if !steady {
            return;
        }
        let Some((previous, given)) = previous else {
            self.last_callback = Some((now, frames));
            let buffer = self.device_buffer_frames;
            if !(buffer > 0 && frames as u64 * 10 >= buffer * 9) {
                self.asks_in_parts = true;
            }
            return;
        };
        let gap = now.saturating_duration_since(previous);
        if gap < Duration::from_micros(500) {
            // Same OS callback sliced by `max_block_frames`: coalesce into
            // the running callback batch so small tail slices do not distort
            // the expected callback period.
            self.last_callback = Some((previous, given + frames));
            return;
        }
        self.last_callback = Some((now, frames));
        let buffer = self.device_buffer_frames;
        let whole = buffer > 0 && frames as u64 * 10 >= buffer * 9;
        if !whole {
            self.asks_in_parts = true;
        }
        // What the previous callback gave plays for this long.
        let period = Duration::from_secs_f64(given as f64 / f64::from(self.rate.max(1)));
        let drained = whole && self.asks_in_parts;
        if gap > period + LATE_CALLBACK || drained {
            self.sh.late_callbacks.fetch_add(1, Ordering::Relaxed);
        }
        let gap_us = u64::try_from(gap.as_micros()).unwrap_or(u64::MAX);
        self.sh
            .worst_callback_gap_us
            .fetch_max(gap_us, Ordering::Relaxed);
        // Right after a start or a seek the ring is still filling up.
        if self.cur_frames >= u64::from(self.rate) {
            self.sh
                .ring_low_samples
                .fetch_min(self.available_samples() as u64, Ordering::Relaxed);
        }
    }

    /// Fades out over the last of the ring when it is about to run dry
    /// before the next mark, and back in once audio returns. Returns how
    /// many samples may be copied before the fade has to start.
    fn dropout_ramp(
        &mut self,
        n: usize,
        limit: u64,
        available: usize,
        reserve: usize,
    ) -> Option<usize> {
        if self.pausing || self.pending.is_some() || self.cur.is_none() {
            return None;
        }
        let dry = (available as u64) < limit && available < n + reserve;
        if !dry {
            if self.dropout {
                self.dropout = false;
                self.env_target = 1.0;
                self.env_step = 1.0 / self.dropout_frames as f32;
            }
            return None;
        }
        if available > reserve {
            // Play up to the last moment, then fade over it.
            return Some(available - reserve);
        }
        self.dropout = true;
        let left = (available / self.ch).max(1);
        self.env_target = 0.0;
        self.env_step = self.env.max(0.001) / left as f32;
        None
    }
}

/// Frames of the dropout ramp at `rate`. The ring has to hold this much
/// beyond a block for the block to play without starting the ramp.
pub(crate) fn dropout_frames(rate: u32) -> u64 {
    (u64::from(rate) * DROPOUT_FADE_US / 1_000_000).max(1)
}

#[inline]
fn sanitize(x: f32) -> f32 {
    if x.is_finite() { x } else { 0.0 }
}

/// Pair of smoothed instrumental and vocal stem mix gains (`0.0..=1.0`).
#[derive(Clone, Copy, Debug, PartialEq)]
struct StemMix {
    inst: f32,
    vocal: f32,
}

/// Mixes `voc = (va, vb)` (total length equal to `dst.len()`, interleaved `ch`
/// channels) into `dst` as `inst * dst + vocal * vocals`, gliding `cur` toward
/// `target` by at most `step` per frame. Allocation-free for the callback.
fn mix_vocals(
    dst: &mut [f32],
    voc: (&[f32], &[f32]),
    ch: usize,
    cur: &mut StemMix,
    target: StemMix,
    step: f32,
) {
    let (va, vb) = voc;
    debug_assert_eq!(dst.len(), va.len() + vb.len());
    debug_assert!(ch > 0 && dst.len().is_multiple_of(ch));

    let inst_steady = (cur.inst - target.inst).abs() <= f32::EPSILON;
    let vocal_steady = (cur.vocal - target.vocal).abs() <= f32::EPSILON;
    if inst_steady && vocal_steady {
        *cur = target;
        if target.inst == 1.0 && target.vocal == 0.0 {
            return;
        }
        if target.inst == 0.0 && target.vocal == 1.0 {
            for (d, &v) in dst.iter_mut().zip(va.iter().chain(vb.iter())) {
                *d = sanitize(v);
            }
            return;
        }
        if target.inst == 1.0 && target.vocal == 1.0 {
            for (d, &v) in dst.iter_mut().zip(va.iter().chain(vb.iter())) {
                *d = sanitize(*d) + sanitize(v);
            }
            return;
        }
        for (d, &v) in dst.iter_mut().zip(va.iter().chain(vb.iter())) {
            *d = target.inst * sanitize(*d) + target.vocal * sanitize(v);
        }
        return;
    }

    let mut voc_iter = va.iter().chain(vb.iter());
    for frame in dst.chunks_exact_mut(ch) {
        if cur.inst < target.inst {
            cur.inst = (cur.inst + step).min(target.inst);
        } else if cur.inst > target.inst {
            cur.inst = (cur.inst - step).max(target.inst);
        }
        if cur.vocal < target.vocal {
            cur.vocal = (cur.vocal + step).min(target.vocal);
        } else if cur.vocal > target.vocal {
            cur.vocal = (cur.vocal - step).max(target.vocal);
        }
        let ig = cur.inst;
        let vg = cur.vocal;
        for d in frame {
            let v = voc_iter.next().copied().unwrap_or(0.0);
            *d = ig * sanitize(*d) + vg * sanitize(v);
        }
    }
}

/// Transparent below the knee, smoothly bends towards +-1.0 above it.
#[inline]
fn soft_limit(x: f32) -> f32 {
    if !x.is_finite() {
        return 0.0;
    }
    let a = x.abs();
    if a <= LIMITER_KNEE {
        x
    } else {
        let room = 1.0 - LIMITER_KNEE;
        let y = (LIMITER_KNEE + room * ((a - LIMITER_KNEE) / room).tanh()).copysign(x);
        if y.is_finite() { y } else { 0.0 }
    }
}

#[cfg(feature = "perf-bench")]
pub(crate) fn bench_vocal_step(rate: u32) -> f32 {
    let frames = (u64::from(rate.max(1)) * u64::from(VOCAL_GLIDE_MS) / 1000).max(1);
    1.0 / frames as f32
}

#[cfg(feature = "perf-bench")]
pub(crate) fn bench_mix_vocals(
    dst: &mut [f32],
    voc: (&[f32], &[f32]),
    ch: usize,
    cur: &mut (f32, f32),
    target: (f32, f32),
    step: f32,
    apply_limiter: bool,
) {
    let mut mix = StemMix {
        inst: cur.0,
        vocal: cur.1,
    };
    mix_vocals(
        dst,
        voc,
        ch,
        &mut mix,
        StemMix {
            inst: target.0,
            vocal: target.1,
        },
        step,
    );
    *cur = (mix.inst, mix.vocal);
    if apply_limiter {
        for s in dst.iter_mut() {
            *s = soft_limit(*s);
        }
    }
}

impl Render for Renderer {
    fn configure(&mut self, sample_rate: u32, channels: u16) {
        let changed = sample_rate != self.rate || usize::from(channels) != self.ch;
        // Frames already counted belong to the old rate: fold them into the
        // time base before the rate changes.
        if self.rate != 0 {
            self.base_ns = self.item_pos_ns();
            self.cur_frames = 0;
        }
        self.rate = sample_rate;
        self.ch = usize::from(channels);
        self.clock_base_ns = self.clock.get().map_or(0, PlayClock::played_ns);
        self.rendered = 0;
        self.moving = false;
        let rate = sample_rate.max(1);
        self.declick_frames = u64::from(rate) * u64::from(DECLICK_MS) / 1000;
        self.pause_frames = u64::from(rate) * u64::from(PAUSE_FADE_MS) / 1000;
        self.resume_frames = u64::from(rate) * u64::from(RESUME_FADE_MS) / 1000;
        self.dropout_frames = dropout_frames(rate);
        self.start_prebuffer_frames =
            ((u64::from(rate) * u64::from(START_PREBUFFER_MS)) / 1000).max(1) as usize;
        self.declick_frames = self.declick_frames.max(1);
        self.pause_frames = self.pause_frames.max(1);
        self.resume_frames = self.resume_frames.max(1);
        self.last_callback = None;
        self.asks_in_parts = false;
        self.device_buffer_frames =
            ns_to_frames(self.sh.device_buffer_ns.load(Ordering::Relaxed), rate);
        self.vol_k = 1.0 - (-1.0 / (rate as f32 * VOLUME_TAU_MS / 1000.0)).exp();
        let vocal_glide_frames = (u64::from(rate) * u64::from(VOCAL_GLIDE_MS) / 1000).max(1);
        self.vocal_step = 1.0 / vocal_glide_frames as f32;
        self.sh.tap.set_sample_rate(sample_rate);
        self.eq.configure(sample_rate);
        if changed || self.cfg_gen == 0 {
            self.sh.cfg_rate.store(sample_rate, Ordering::Relaxed);
            self.sh
                .cfg_channels
                .store(u32::from(channels), Ordering::Relaxed);
            self.cfg_gen = self.sh.cfg_gen.fetch_add(1, Ordering::AcqRel) + 1;
            self.awaiting_sync = true;
            self.pending = None;
        }
    }

    fn render(&mut self, out: &mut [f32]) {
        let ch = self.ch;
        if ch == 0 || self.rate == 0 {
            out.fill(0.0);
            return;
        }
        let frames = out.len() / ch;
        self.update_control();
        self.note_timing(Instant::now(), frames);
        if let Some(clock) = self.clock.get() {
            // The visualizer follows what is heard: the newest samples of a
            // block reach the speakers about the latency and half a block
            // after this callback, on average.
            let latency = u64::try_from(clock.latency().as_nanos()).unwrap_or(u64::MAX);
            let ahead = if latency == 0 {
                0
            } else {
                ns_to_frames(latency, self.rate) + frames as u64 / 2
            };
            self.sh
                .tap
                .set_delay(u32::try_from(ahead).unwrap_or(u32::MAX));
        }

        let reserve = self.dropout_frames as usize * ch;
        let mut w = 0usize;
        // An item that has not sounded yet waits for a whole block.
        let mut starting = false;
        while w < frames {
            self.drain_flush_marks(w);
            if self.awaiting_sync || self.holding {
                break;
            }
            // A new item (a start, a seek) waits for up to a small prebuffer
            // cap (or the rest of the current block, whichever is smaller),
            // never demanding a full giant OS callback buffer up front.
            let start_need = (frames - w).min(self.start_prebuffer_frames);
            if (w == 0 || self.fresh)
                && self.cur.is_some()
                && self.cur_frames == 0
                && self.pending.is_none()
                && self.marks.slots() == 0
                && self.available_samples() < start_need * ch + reserve
            {
                starting = true;
                break;
            }

            // How far can we copy before the next thing happens?
            let mut limit = u64::MAX;
            if let Some(p) = &self.pending {
                limit = p.fade_end_at.saturating_sub(self.popped);
                if limit == 0 {
                    self.finish_pending(w);
                    continue;
                }
            } else if let Ok(&mark) = self.marks.peek() {
                if mark.cfg_gen != self.cfg_gen {
                    let _ = self.marks.pop();
                    continue;
                }
                let until = mark.at.saturating_sub(self.popped);
                if until == 0 {
                    let _ = self.marks.pop();
                    match mark.skip_to {
                        // The callback was already past the join when the
                        // decoder decided: what plays is the old beginning,
                        // which goes the way a seek does, behind a fade.
                        Some(to) if mark.at < self.popped => self.apply_flush(
                            Mark {
                                at: to,
                                vocal_at: mark.vocal_skip_to,
                                flush: true,
                                skip_to: None,
                                vocal_skip_to: 0,
                                ..mark
                            },
                            w,
                        ),
                        Some(to) => {
                            self.apply_boundary(mark, w);
                            self.skip_to(to);
                            self.skip_vocal_to(mark.vocal_skip_to);
                        }
                        None => self.apply_boundary(mark, w),
                    }
                    continue;
                }
                limit = until;
            }
            if self.pausing && self.env > 0.0 {
                // Stop exactly where the fade reaches silence.
                let to_zero = (self.env / self.env_step).ceil().max(1.0) as u64;
                limit = limit.min(to_zero * ch as u64);
            }

            let want = (frames - w) * ch;
            let mut n = want.min(usize::try_from(limit).unwrap_or(usize::MAX));
            let available = self.available_samples();
            if let Some(cap) = self.dropout_ramp(n, limit, available, reserve) {
                n = n.min(cap);
            }
            n = n.min(available);
            n -= n % ch;
            if n == 0 {
                break;
            }
            let Ok(chunk) = self.ring.read_chunk(n) else {
                break;
            };
            let (a, b) = chunk.as_slices();
            let dst = &mut out[w * ch..w * ch + n];
            dst[..a.len()].copy_from_slice(a);
            dst[a.len()..].copy_from_slice(b);
            chunk.commit_all();
            self.popped += n as u64;

            if self.has_vocals {
                let (inst, vocal) = self.sh.stem_targets();
                let target = StemMix { inst, vocal };
                let step = self.vocal_step;
                if let Ok(vchunk) = self.vocal_ring.read_chunk(n) {
                    mix_vocals(dst, vchunk.as_slices(), ch, &mut self.stem_mix, target, step);
                    vchunk.commit_all();
                    self.vocal_popped += n as u64;
                }
            } else {
                let (inst, vocal) = self.sh.stem_targets();
                self.stem_mix = StemMix { inst, vocal };
            }

            let seg_frames = n / ch;
            if self.pending_announce.is_some() {
                self.flush_pending_announce(w);
            }
            if self.resume_due && !self.pausing {
                self.resume_due = false;
                self.push_event(CbEvent::Resumed { offset_frames: w });
            }
            if self.cur.is_some() && !self.moving {
                self.moving = true;
                self.publish_cursor(w);
            }
            self.fresh = false;
            self.shape(&mut out[w * ch..(w + seg_frames) * ch]);
            self.cur_frames += seg_frames as u64;
            w += seg_frames;

            if self.pausing && !self.holding && self.env <= 0.0 {
                self.enter_hold(w);
            }
        }

        if w < frames {
            if self.pausing && !self.holding {
                // No further audio to fade (empty/stalled ring): silence starts
                // at `w`, so commit hold immediately instead of stalling.
                self.env = 0.0;
                self.enter_hold(w);
            }
            out[w * ch..].fill(0.0);
            // Skip feeding silence into the visualizer tap while held in pause
            // (or idle after queue empty) so the UI analyzer decays cleanly
            // instead of running analysis over 2.5 s of PAUSE_WARM_WINDOW zeros.
            if !self.holding && (w > 0 || self.cur.is_some()) {
                self.sh.tap.write_interleaved(&out[w * ch..frames * ch], ch);
            }
            // What the equalizer's filters still hold rings out into the
            // silence (a pause, the end, a dropout) instead of stopping
            // dead, which would click.
            let rest = &mut out[w * ch..frames * ch];
            if self.eq.ring_out(&self.sh, rest, ch) {
                let vol = self.vol;
                for s in rest.iter_mut() {
                    *s = soft_limit(*s * vol);
                }
            }
            if self.cur.is_some()
                && !self.awaiting_sync
                && !self.holding
                && self.pending.is_none()
                && !starting
            {
                self.sh.underruns.fetch_add(1, Ordering::Relaxed);
            }
            if self.moving {
                // Time passes but the item does not: freeze its position.
                self.moving = false;
                self.publish_cursor(w);
            }
        } else if out.len() > frames * ch {
            out[frames * ch..].fill(0.0);
        }
        for s in out.iter_mut() {
            if !s.is_finite() {
                *s = 0.0;
            }
        }
        self.rendered += frames as u64;
        if self.eq_ring_done_due && !self.eq.ringing() {
            self.eq_ring_done_due = false;
            self.push_event(CbEvent::EqRingDone);
        }

        let pos = self.item_pos_ns();
        self.sh.consumed.write(self.cur, pos);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A renderer at 48 kHz stereo with an item started, `samples` of its
    /// audio in the ring, and the feeds.
    fn playing(samples: usize) -> (Renderer, Producer<f32>, Producer<Mark>, Arc<Shared>) {
        let sh = Arc::new(Shared::new());
        let (mut ring_tx, ring_rx) = rtrb::RingBuffer::new(1 << 14);
        let (_vocal_tx, vocal_rx) = rtrb::RingBuffer::new(1 << 14);
        let (mut marks_tx, marks_rx) = rtrb::RingBuffer::new(16);
        let (events_tx, _events_rx) = rtrb::RingBuffer::new(16);
        let mut r = Renderer::new(
            ring_rx,
            vocal_rx,
            marks_rx,
            events_tx,
            Arc::clone(&sh),
            Arc::new(OnceLock::new()),
        );
        r.configure(48_000, 2);
        marks_tx.push(flush_to(&sh, 0, 1, 7)).unwrap();
        push(&mut ring_tx, samples);
        (r, ring_tx, marks_tx, sh)
    }

    /// A flush to item `id` at sample `at`.
    fn flush_to(sh: &Shared, at: u64, gen_id: u64, id: u64) -> Mark {
        Mark {
            at,
            vocal_at: 0,
            flush: true,
            skip_to: None,
            vocal_skip_to: 0,
            cfg_gen: sh.cfg_gen.load(Ordering::Acquire),
            gen_id,
            ended: None,
            start: Some(Start {
                id,
                pos_ns: 0,
                announce: true,
                speed: Speed::ONE,
                has_vocals: false,
            }),
        }
    }

    fn push(ring: &mut Producer<f32>, samples: usize) {
        for _ in 0..samples {
            ring.push(0.25).unwrap();
        }
    }

    /// The dropout ramp's length in samples at 48 kHz stereo.
    const RESERVE: usize = 72 * 2;

    /// The largest step between two samples of the same channel.
    fn largest_step(samples: &[f32]) -> f32 {
        samples
            .windows(3)
            .map(|w| (w[2] - w[0]).abs())
            .fold(0.0, f32::max)
    }

    #[test]
    fn a_new_item_waits_for_a_whole_block_without_an_underrun() {
        let (mut r, mut ring_tx, _marks, sh) = playing(512);
        // Half a block of the new item: nothing yet, and no dropout.
        let mut out = vec![1.0f32; 1024];
        r.render(&mut out);
        assert!(out.iter().all(|&s| s == 0.0));
        assert_eq!(sh.underruns.load(Ordering::Relaxed), 0);
        push(&mut ring_tx, 512 + RESERVE);
        r.render(&mut out);
        assert!(
            out[1000..].iter().any(|&s| s != 0.0),
            "it sounds once a block is there"
        );
        assert_eq!(sh.underruns.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn a_ring_running_dry_fades_out_counts_an_underrun_and_fades_back_in() {
        let (mut r, mut ring_tx, _marks, sh) = playing(2048);
        let mut heard = Vec::new();
        let mut out = vec![1.0f32; 512];
        for _ in 0..4 {
            r.render(&mut out);
            heard.extend_from_slice(&out);
        }
        assert_eq!(sh.underruns.load(Ordering::Relaxed), 0, "four full blocks");
        assert_eq!(heard[1000], 0.25);
        assert!(
            heard[heard.len() - 2..].iter().all(|s| s.abs() < 1e-3),
            "faded out as the ring ended"
        );

        // Nothing ready at all: silence and an underrun.
        r.render(&mut out);
        assert!(out.iter().all(|&s| s == 0.0));
        assert_eq!(sh.underruns.load(Ordering::Relaxed), 1);
        heard.extend_from_slice(&out);

        // Audio is back: it ramps in instead of starting at full level.
        push(&mut ring_tx, 1024);
        r.render(&mut out);
        assert_eq!(sh.underruns.load(Ordering::Relaxed), 1);
        assert!(out[0].abs() < 0.01, "{}", out[0]);
        assert_eq!(out[510], 0.25);
        heard.extend_from_slice(&out);
        // The item's own start ramps in over 8 ms; past it, no click.
        assert!(
            largest_step(&heard[800..]) < 0.01,
            "a click: {}",
            largest_step(&heard[800..])
        );
    }

    #[test]
    fn a_seek_flushing_in_the_middle_of_a_block_is_not_an_underrun() {
        // One block plays, then 400 stale frames are left in the ring.
        let (mut r, mut ring_tx, mut marks_tx, sh) = playing(512 + 800);
        let mut out = vec![1.0f32; 512];
        r.render(&mut out);
        assert_eq!(sh.underruns.load(Ordering::Relaxed), 0);

        // A seek: everything up to the end of the ring is stale, and the
        // decoder has not produced the new position yet.
        marks_tx.push(flush_to(&sh, 512 + 800, 2, 7)).unwrap();
        let mut out = vec![1.0f32; 2048];
        r.render(&mut out);
        assert_eq!(r.applied_gen, 2, "the flush happened inside the block");
        assert_eq!(sh.underruns.load(Ordering::Relaxed), 0);
        assert!(out[1000..].iter().all(|&s| s == 0.0));

        // The new position arrives and plays.
        push(&mut ring_tx, 2048 + RESERVE);
        r.render(&mut out);
        assert!(out[2000..].iter().all(|&s| s != 0.0));
        assert_eq!(sh.underruns.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn callbacks_that_come_late_or_find_the_device_drained_are_counted() {
        let (mut r, _ring_tx, _marks, sh) = playing(4096);
        let mut out = vec![0.0f32; 512];
        r.render(&mut out);
        let late = || sh.late_callbacks.load(Ordering::Relaxed);
        let t0 = Instant::now();
        r.note_timing(t0, 480);
        r.note_timing(t0 + Duration::from_millis(10), 480);
        assert_eq!(late(), 0, "on time");
        r.note_timing(t0 + Duration::from_millis(50), 480);
        assert_eq!(late(), 1, "40 ms after the previous one");
        assert_eq!(sh.worst_callback_gap_us.load(Ordering::Relaxed), 40_000);

        // The device asks for (almost) its whole buffer: it had drained.
        r.device_buffer_frames = 4320;
        r.note_timing(t0 + Duration::from_millis(60), 4000);
        assert_eq!(late(), 2);
        r.note_timing(t0 + Duration::from_millis(70), 480);
        assert_eq!(late(), 2);

        // A device that takes its whole buffer every time (PulseAudio) is
        // on time at its own period, and late past it.
        r.update_control();
        r.last_callback = None;
        r.asks_in_parts = false;
        let rate = u64::from(r.rate);
        let whole = (4320 * rate / 48_000) as usize;
        r.device_buffer_frames = whole as u64;
        let t1 = t0 + Duration::from_secs(1);
        for i in 0..5 {
            r.note_timing(t1 + Duration::from_millis(91 * i), whole);
        }
        assert_eq!(late(), 2, "91 ms apart with a 90 ms buffer");
        r.note_timing(t1 + Duration::from_millis(91 * 4 + 130), whole);
        assert_eq!(late(), 3, "40 ms past its period");
        r.device_buffer_frames = 4320;

        // A pause in between is no lateness.
        sh.pause_req.store(true, Ordering::Release);
        r.update_control();
        r.note_timing(t0 + Duration::from_secs(3), 480);
        assert_eq!(late(), 3);
    }

    #[test]
    fn a_duck_glides_down_and_back_without_a_click_and_leaves_the_volume() {
        let (mut r, mut ring_tx, _marks, sh) = playing(16_000);
        let mut out = vec![1.0f32; 512];
        // The item has started and sounds at its own level.
        for _ in 0..2 {
            r.render(&mut out);
        }
        assert_eq!(out[511], 0.25);
        let mut heard = out.clone();

        // Down to 0.18 over 5 ms.
        sh.set_duck(0.18, Duration::from_millis(5));
        let mut down = Vec::new();
        for _ in 0..24 {
            r.render(&mut out);
            down.extend_from_slice(&out);
        }
        assert!(
            down.windows(2).all(|w| w[1] <= w[0] + 1e-7),
            "the level only goes down"
        );
        let low = *down.last().unwrap();
        assert!((low - 0.25 * 0.18).abs() < 1e-3, "{low}");
        assert_eq!(sh.volume_gain(), 1.0, "the volume stays as it was");
        heard.extend_from_slice(&down);

        // Back up over 10 ms.
        push(&mut ring_tx, 8000);
        sh.set_duck(1.0, Duration::from_millis(10));
        let mut up = Vec::new();
        for _ in 0..16 {
            r.render(&mut out);
            up.extend_from_slice(&out);
        }
        assert!(up.windows(2).all(|w| w[1] + 1e-7 >= w[0]), "the level only goes up");
        assert!((up.last().unwrap() - 0.25).abs() < 1e-3, "{}", up.last().unwrap());
        heard.extend_from_slice(&up);
        assert!(
            largest_step(&heard) < 0.01,
            "a click: {}",
            largest_step(&heard)
        );
        assert_eq!(sh.underruns.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn limiter_is_transparent_then_bounded_and_monotonic() {
        assert_eq!(soft_limit(0.5), 0.5);
        assert_eq!(soft_limit(-0.88), -0.88);
        let mut prev = 0.0;
        for i in 0..200 {
            let x = i as f32 * 0.05;
            let y = soft_limit(x);
            assert!(y >= prev - 1e-6 && y <= 1.0, "{x} -> {y}");
            prev = y;
        }
        assert!(soft_limit(10.0) <= 1.0);
        assert!(soft_limit(-10.0) >= -1.0);
        assert!((soft_limit(0.89) - 0.89).abs() < 1e-6);
        assert_eq!(soft_limit(f32::NAN), 0.0);
        assert_eq!(soft_limit(f32::INFINITY), 0.0);
        assert_eq!(soft_limit(f32::NEG_INFINITY), 0.0);
    }

    fn enable_bass_boost(sh: &Shared) {
        sh.eq_gains[0].store(12.0f32.to_bits(), Ordering::Relaxed);
        sh.eq_preamp.store(0.0f32.to_bits(), Ordering::Relaxed);
        sh.eq_on.store(true, Ordering::Relaxed);
        sh.eq_gen.fetch_add(1, Ordering::AcqRel);
    }

    #[test]
    fn non_finite_ring_samples_never_poison_eq_or_reach_output() {
        let (mut r, mut ring_tx, _marks, sh) = playing(0);
        enable_bass_boost(&sh);
        for i in 0..4096 {
            let s = match i {
                20 => f32::NAN,
                21 => f32::INFINITY,
                40 => f32::NEG_INFINITY,
                _ => 0.25,
            };
            ring_tx.push(s).unwrap();
        }
        let mut out = vec![0.0f32; 512];
        for _ in 0..6 {
            r.render(&mut out);
            assert!(
                out.iter().all(|s| s.is_finite() && s.abs() <= 1.0),
                "non-finite or out-of-range sample reached output"
            );
        }
        assert!(out[500..].iter().any(|s| s.abs() > 0.1), "output stayed dead after NaN");
    }

    #[test]
    fn eq_state_resets_on_track_boundary_and_flush() {
        let sh = Arc::new(Shared::new());
        let (mut ring_tx, ring_rx) = rtrb::RingBuffer::new(1 << 16);
        let (_vocal_tx, vocal_rx) = rtrb::RingBuffer::new(1 << 16);
        let (mut marks_tx, marks_rx) = rtrb::RingBuffer::new(16);
        let (events_tx, _events_rx) = rtrb::RingBuffer::new(16);
        let mut r = Renderer::new(
            ring_rx,
            vocal_rx,
            marks_rx,
            events_tx,
            Arc::clone(&sh),
            Arc::new(OnceLock::new()),
        );
        r.configure(48_000, 2);
        enable_bass_boost(&sh);

        let push_sine = |ring: &mut Producer<f32>, frames: usize| {
            for i in 0..frames {
                let s = (0.5 * (std::f64::consts::TAU * 32.0 * i as f64 / 48_000.0).sin()) as f32;
                ring.push(s).unwrap();
                ring.push(s).unwrap();
            }
        };

        // Track 1: 4096 frames (8192 samples) of loud 32 Hz sine.
        marks_tx.push(flush_to(&sh, 0, 1, 7)).unwrap();
        push_sine(&mut ring_tx, 4096);
        // Boundary track change to Track 2 at sample 8192.
        marks_tx
            .push(Mark {
                at: 8192,
                vocal_at: 0,
                flush: false,
                skip_to: None,
                vocal_skip_to: 0,
                cfg_gen: sh.cfg_gen.load(Ordering::Acquire),
                gen_id: 1,
                ended: Some(7),
                start: Some(Start {
                    id: 8,
                    pos_ns: 0,
                    announce: true,
                    speed: Speed::ONE,
                    has_vocals: false,
                }),
            })
            .unwrap();
        // Track 2 begins with 1024 frames (2048 samples) of silence, then 4096 frames of sine.
        for _ in 0..2048 {
            ring_tx.push(0.0).unwrap();
        }
        push_sine(&mut ring_tx, 4096);

        let mut out = vec![0.0f32; 1024];
        let mut peak_t1 = 0.0f32;
        for _ in 0..8 {
            r.render(&mut out);
            peak_t1 = peak_t1.max(out.iter().fold(0.0f32, |m, s| m.max(s.abs())));
        }
        assert!(peak_t1 > 0.1, "track 1 did not sound");

        // Crossing into Track 2 must reset EQ so Track 1's 32 Hz filter state does not bleed.
        r.render(&mut out);
        assert!(
            out.iter().all(|&s| s == 0.0),
            "EQ state bled across track boundary: max {}",
            out.iter().fold(0.0f32, |m, s| m.max(s.abs()))
        );

        // Advance through remaining silence and charge EQ again with Track 2's sine.
        for _ in 0..5 {
            r.render(&mut out);
        }

        // Flush to Track 3 (pure silence) at sample 18432 (end of Track 2's buffered sine).
        marks_tx.push(flush_to(&sh, 18_432, 2, 9)).unwrap();
        for _ in 0..4096 {
            ring_tx.push(0.0).unwrap();
        }
        let mut flush_out = vec![0.0f32; 2048];
        r.render(&mut flush_out);
        // First 480 samples (5 ms declick) fade Track 2 out; after do_flush, Track 3 must be silent.
        assert!(
            flush_out[480..].iter().all(|&s| s == 0.0),
            "EQ state bled across flush: max {}",
            flush_out[480..].iter().fold(0.0f32, |m, s| m.max(s.abs()))
        );
        r.render(&mut out);
        assert!(out.iter().all(|&s| s == 0.0));
    }

    #[test]
    fn started_waits_for_first_audio_and_starting_gate_is_capped() {
        let sh = Arc::new(Shared::new());
        let (mut ring_tx, ring_rx) = rtrb::RingBuffer::new(1 << 16);
        let (_vocal_tx, vocal_rx) = rtrb::RingBuffer::new(1 << 16);
        let (mut marks_tx, marks_rx) = rtrb::RingBuffer::new(16);
        let (events_tx, mut events_rx) = rtrb::RingBuffer::new(16);
        let mut r = Renderer::new(
            ring_rx,
            vocal_rx,
            marks_rx,
            events_tx,
            Arc::clone(&sh),
            Arc::new(OnceLock::new()),
        );
        r.configure(48_000, 2);
        marks_tx.push(flush_to(&sh, 0, 1, 7)).unwrap();
        // Less than 12 ms + reserve: starting gate holds silence and MUST NOT emit Started yet.
        push(&mut ring_tx, 400 * 2);
        let mut big = vec![0.0f32; 4320 * 2]; // 90 ms callback
        r.render(&mut big);
        assert!(big.iter().all(|&s| s == 0.0));
        assert!(events_rx.pop().is_err(), "Started must not emit while starting outputs silence");

        // Push enough to reach 12 ms (576 frames) + reserve (72 frames) = 648 frames,
        // far less than the full 90 ms (4320 frames) callback.
        push(&mut ring_tx, 300 * 2);
        r.render(&mut big);
        assert!(big[..1000].iter().any(|&s| s != 0.0), "starting gate should cap at 12 ms");
        assert_eq!(
            events_rx.pop().unwrap(),
            CbEvent::Started {
                id: 7,
                offset_frames: 0,
            }
        );
    }

    #[test]
    fn pause_ready_does_not_wait_for_eq_ring_out_and_resumed_fires_on_audio() {
        let sh = Arc::new(Shared::new());
        let (mut ring_tx, ring_rx) = rtrb::RingBuffer::new(1 << 16);
        let (_vocal_tx, vocal_rx) = rtrb::RingBuffer::new(1 << 16);
        let (mut marks_tx, marks_rx) = rtrb::RingBuffer::new(16);
        let (events_tx, mut events_rx) = rtrb::RingBuffer::new(32);
        let mut r = Renderer::new(
            ring_rx,
            vocal_rx,
            marks_rx,
            events_tx,
            Arc::clone(&sh),
            Arc::new(OnceLock::new()),
        );
        r.configure(48_000, 2);
        enable_bass_boost(&sh);
        marks_tx.push(flush_to(&sh, 0, 1, 7)).unwrap();
        push(&mut ring_tx, 16_000);

        let mut out = vec![0.0f32; 512 * 2];
        r.render(&mut out);
        assert!(matches!(events_rx.pop(), Ok(CbEvent::Started { id: 7, .. })));

        // Explicit pause: 8 ms fade (384 frames) fits in one 512-frame block.
        // PauseReady must fire IMMEDIATELY despite 250 ms EQ ring_out still active!
        sh.pause_req.store(true, Ordering::Release);
        r.render(&mut out);
        let ev = events_rx.pop().expect("PauseReady must fire immediately after 8 ms fade");
        assert!(
            matches!(ev, CbEvent::PauseReady { offset_frames } if offset_frames <= 400),
            "unexpected event: {ev:?}"
        );
        assert!(events_rx.pop().is_err(), "EqRingDone should still be pending");

        // Resume: Resumed must fire on the first rendered resumed audio block.
        sh.pause_req.store(false, Ordering::Release);
        r.render(&mut out);
        assert_eq!(
            events_rx.pop().unwrap(),
            CbEvent::Resumed { offset_frames: 0 }
        );
    }

    #[test]
    fn vocal_mix_math_and_30ms_glide_are_smooth_and_immediate() {
        let sh = Arc::new(Shared::new());
        let (mut ring_tx, ring_rx) = rtrb::RingBuffer::new(1 << 16);
        let (mut vocal_tx, vocal_rx) = rtrb::RingBuffer::new(1 << 16);
        let (mut marks_tx, marks_rx) = rtrb::RingBuffer::new(16);
        let (events_tx, _events_rx) = rtrb::RingBuffer::new(16);
        let mut r = Renderer::new(
            ring_rx,
            vocal_rx,
            marks_rx,
            events_tx,
            Arc::clone(&sh),
            Arc::new(OnceLock::new()),
        );
        r.configure(48_000, 2);
        sh.set_vocal_level(0.0);
        marks_tx
            .push(Mark {
                at: 0,
                vocal_at: 0,
                flush: true,
                skip_to: None,
                vocal_skip_to: 0,
                cfg_gen: sh.cfg_gen.load(Ordering::Acquire),
                gen_id: 1,
                ended: None,
                start: Some(Start {
                    id: 1,
                    pos_ns: 0,
                    announce: true,
                    speed: Speed::ONE,
                    has_vocals: true,
                }),
            })
            .unwrap();

        // Constant 0.20 instrumental + 0.40 vocals (stay well below limiter knee 0.89).
        for _ in 0..16_000 {
            vocal_tx.push(0.40).unwrap();
            ring_tx.push(0.20).unwrap();
        }

        // First block ramps declick envelope 0 -> 1 over 5 ms (240 frames).
        let mut out = vec![0.0f32; 512 * 2];
        r.render(&mut out);
        // Vocal level was set to 0.0 before start -> pure instrumental (0.20) immediately.
        assert!((out[out.len() - 1] - 0.20).abs() < 1e-5, "got {}", out[out.len() - 1]);

        // Raise vocal level to 0.5 -> takes effect in the very next callback block and
        // glides monotonically to 0.20 + 0.5 * 0.40 = 0.40 within 15 ms (720 frames).
        sh.set_vocal_level(0.5);
        let mut up = Vec::new();
        for _ in 0..4 {
            r.render(&mut out);
            up.extend_from_slice(&out);
        }
        assert!(up[0] > 0.20, "glide did not start on first callback");
        assert!(up.windows(2).all(|w| w[1] + 1e-7 >= w[0]), "not monotonic rising");
        assert!(largest_step(&up) < 0.002, "click during glide: {}", largest_step(&up));
        assert!((up[up.len() - 1] - 0.40).abs() < 1e-5, "got {}", up[up.len() - 1]);

        // Raise to 1.0 -> glides to 0.20 + 1.0 * 0.40 = 0.60.
        sh.set_vocal_level(1.0);
        let mut full = Vec::new();
        for _ in 0..4 {
            r.render(&mut out);
            full.extend_from_slice(&out);
        }
        assert!((full[full.len() - 1] - 0.60).abs() < 1e-5, "got {}", full[full.len() - 1]);

        // Drop back to 0.0 -> glides over 30 ms (1440 frames) to exact 0.20.
        sh.set_vocal_level(0.0);
        let mut down = Vec::new();
        for _ in 0..4 {
            r.render(&mut out);
            down.extend_from_slice(&out);
        }
        assert!(down.windows(2).all(|w| w[1] <= w[0] + 1e-7), "not monotonic falling");
        assert!(largest_step(&down) < 0.002, "click dropping vocals: {}", largest_step(&down));
        assert!((down[down.len() - 1] - 0.20).abs() < 1e-6, "got {}", down[down.len() - 1]);
        assert_eq!(sh.underruns.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn mix_vocals_handles_wrap_split_multichannel_and_non_finite() {
        // 6-channel surround frame split awkwardly across ring wrap boundary.
        let mut dst = vec![0.1f32; 12]; // 2 frames * 6 ch
        dst[1] = f32::NAN;
        let va = &[0.5, 0.5, f32::INFINITY, 0.5, 0.5]; // 5 samples (splits frame 0!)
        let vb = &[0.5, 0.5, 0.5, f32::NEG_INFINITY, 0.5, 0.5, 0.5]; // 7 samples
        let mut mix = StemMix { inst: 1.0, vocal: 0.0 };
        mix_vocals(&mut dst, (va, vb), 6, &mut mix, StemMix { inst: 1.0, vocal: 1.0 }, 0.25);
        assert!(dst.iter().all(|s| s.is_finite()));
        // Frame 0 got vocal = 0.25, Frame 1 got vocal = 0.50.
        assert!((dst[0] - (0.1 + 0.25 * 0.5)).abs() < 1e-6);
        assert!((dst[1] - (0.0 + 0.25 * 0.5)).abs() < 1e-6);
        assert!((dst[2] - 0.1).abs() < 1e-6); // inf vocal sanitized to 0
        assert!((dst[6] - (0.1 + 0.50 * 0.5)).abs() < 1e-6);
        assert!((dst[8] - 0.1).abs() < 1e-6); // -inf vocal sanitized to 0
        assert!((mix.vocal - 0.50).abs() < 1e-6);
        assert!((mix.inst - 1.0).abs() < 1e-6);
    }

    #[test]
    fn vocal_solo_glides_instrumental_out_and_restores_vocal_level() {
        let sh = Arc::new(Shared::new());
        let (mut ring_tx, ring_rx) = rtrb::RingBuffer::new(1 << 16);
        let (mut vocal_tx, vocal_rx) = rtrb::RingBuffer::new(1 << 16);
        let (mut marks_tx, marks_rx) = rtrb::RingBuffer::new(16);
        let (events_tx, _events_rx) = rtrb::RingBuffer::new(16);
        let mut r = Renderer::new(
            ring_rx,
            vocal_rx,
            marks_rx,
            events_tx,
            Arc::clone(&sh),
            Arc::new(OnceLock::new()),
        );
        r.configure(48_000, 2);
        sh.set_vocal_level(0.25);
        marks_tx
            .push(Mark {
                at: 0,
                vocal_at: 0,
                flush: true,
                skip_to: None,
                vocal_skip_to: 0,
                cfg_gen: sh.cfg_gen.load(Ordering::Acquire),
                gen_id: 1,
                ended: None,
                start: Some(Start {
                    id: 1,
                    pos_ns: 0,
                    announce: true,
                    speed: Speed::ONE,
                    has_vocals: true,
                }),
            })
            .unwrap();

        // Constant 0.30 instrumental + 0.40 vocals.
        for _ in 0..20_000 {
            vocal_tx.push(0.40).unwrap();
            ring_tx.push(0.30).unwrap();
        }
        let mut out = vec![0.0f32; 512 * 2];
        r.render(&mut out);
        // Initially inst=1.0, vocal=0.25 -> 0.30 + 0.10 = 0.40.
        assert!((out[out.len() - 1] - 0.40).abs() < 1e-5, "got {}", out[out.len() - 1]);

        // Enable vocal solo -> inst glides 1.0 -> 0.0, vocal glides 0.25 -> 1.0
        // => final output is pure vocals (0.40) with zero instrumental bleed!
        // Use distinct levels by setting vocal_level=0.0 first so transition is clearly observable.
        sh.set_vocal_level(0.0);
        for _ in 0..4 {
            r.render(&mut out);
        }
        assert!((out[out.len() - 1] - 0.30).abs() < 1e-5, "pure inst expected 0.30, got {}", out[out.len() - 1]);

        sh.set_vocal_solo(true);
        let mut solo_ramp = Vec::new();
        for _ in 0..4 {
            r.render(&mut out);
            solo_ramp.extend_from_slice(&out);
        }
        assert!(largest_step(&solo_ramp) < 0.002, "click entering vocal solo: {}", largest_step(&solo_ramp));
        assert!((solo_ramp[solo_ramp.len() - 1] - 0.40).abs() < 1e-5, "pure vocals expected 0.40, got {}", solo_ramp[solo_ramp.len() - 1]);

        // Exit vocal solo with vocal_level = 0.25 -> glides back to 0.30 + 0.25 * 0.40 = 0.40,
        // or with vocal_level = 0.0 -> glides smoothly back to pure inst 0.30.
        sh.set_vocal_solo(false);
        let mut back = Vec::new();
        for _ in 0..4 {
            r.render(&mut out);
            back.extend_from_slice(&out);
        }
        assert!(largest_step(&back) < 0.002, "click exiting vocal solo: {}", largest_step(&back));
        assert!((back[back.len() - 1] - 0.30).abs() < 1e-5, "got {}", back[back.len() - 1]);
        assert_eq!(sh.underruns.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn flush_from_vocals_to_single_and_back_keeps_both_rings_synchronized() {
        let sh = Arc::new(Shared::new());
        let (mut ring_tx, ring_rx) = rtrb::RingBuffer::new(1 << 15);
        let (mut vocal_tx, vocal_rx) = rtrb::RingBuffer::new(1 << 15);
        let (mut marks_tx, marks_rx) = rtrb::RingBuffer::new(16);
        let (events_tx, _events_rx) = rtrb::RingBuffer::new(16);
        let mut r = Renderer::new(
            ring_rx,
            vocal_rx,
            marks_rx,
            events_tx,
            Arc::clone(&sh),
            Arc::new(OnceLock::new()),
        );
        r.configure(48_000, 2);
        let cfg_gen = sh.cfg_gen.load(Ordering::Acquire);

        // Segment 1: stems active (2048 samples pushed to both rings).
        marks_tx
            .push(Mark {
                at: 0,
                vocal_at: 0,
                flush: true,
                skip_to: None,
                vocal_skip_to: 0,
                cfg_gen,
                gen_id: 1,
                ended: None,
                start: Some(Start {
                    id: 1,
                    pos_ns: 0,
                    announce: true,
                    speed: Speed::ONE,
                    has_vocals: true,
                }),
            })
            .unwrap();
        for _ in 0..2048 {
            vocal_tx.push(0.30).unwrap();
            ring_tx.push(0.10).unwrap();
        }
        let mut out = vec![0.0f32; 512 * 2];
        r.render(&mut out); // consumes 1024 samples from both rings
        assert!((out[out.len() - 1] - 0.40).abs() < 1e-5);

        // Queue a gapless boundary into a non-stem segment (1024 samples to ring only),
        // then immediately issue a flush before the boundary is reached!
        marks_tx
            .push(Mark {
                at: 2048,
                vocal_at: 2048,
                flush: false,
                skip_to: None,
                vocal_skip_to: 0,
                cfg_gen,
                gen_id: 1,
                ended: Some(1),
                start: Some(Start {
                    id: 2,
                    pos_ns: 0,
                    announce: true,
                    speed: Speed::ONE,
                    has_vocals: false,
                }),
            })
            .unwrap();
        for _ in 0..1024 {
            ring_tx.push(0.25).unwrap();
        }
        // Flush at (3072, 2048) -> Segment 3 (single-source, 0.50).
        marks_tx
            .push(Mark {
                at: 3072,
                vocal_at: 2048,
                flush: true,
                skip_to: None,
                vocal_skip_to: 0,
                cfg_gen,
                gen_id: 2,
                ended: None,
                start: Some(Start {
                    id: 3,
                    pos_ns: 0,
                    announce: true,
                    speed: Speed::ONE,
                    has_vocals: false,
                }),
            })
            .unwrap();
        for _ in 0..4096 {
            ring_tx.push(0.50).unwrap();
        }
        // Render through fade-out + flush + fade-in.
        for _ in 0..2 {
            r.render(&mut out);
        }
        assert_eq!(r.applied_gen, 2);
        assert_eq!(r.vocal_popped, 2048);
        assert!(!r.has_vocals);
        assert!((out[out.len() - 1] - 0.50).abs() < 1e-5);
        assert_eq!(sh.underruns.load(Ordering::Relaxed), 0);
    }
}
