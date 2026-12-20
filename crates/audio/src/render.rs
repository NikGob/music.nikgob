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
const DECLICK_MS: u32 = 8;
/// Fade before the device is paused / after it resumes.
const PAUSE_FADE_MS: u32 = 12;
const RESUME_FADE_MS: u32 = 10;
/// Volume smoothing time constant.
const VOLUME_TAU_MS: f32 = 8.0;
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
}

/// A position in the sample stream where something changes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Mark {
    /// Absolute index (in samples, all channels) in the pushed stream.
    pub at: u64,
    /// Everything before `at` is stale.
    pub flush: bool,
    /// On a cut: the samples from `at` up to this index are dropped when
    /// the callback gets to `at` (an item that began here was started over
    /// before anyone heard it; what follows the dropped stretch is its new
    /// beginning). What is before `at` plays as it is.
    pub skip_to: Option<u64>,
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
    Started(u64),
    Changed {
        from: u64,
        to: u64,
    },
    /// The item ended and nothing followed it.
    Ended(u64),
    /// The pause fade finished: the device may be paused now.
    PauseReady,
}

struct Pending {
    fade_end_at: u64,
    mark: Mark,
}

pub(crate) struct Renderer {
    ring: Consumer<f32>,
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
    /// The device buffer asked for, in frames (0: unknown).
    device_buffer_frames: u64,
    /// The envelope is fading out (or out) because the ring ran short.
    dropout: bool,
    /// A flush started the current item and none of it has sounded yet.
    fresh: bool,
    /// When the previous callback of steady playback came, and the frames
    /// it took.
    last_callback: Option<(Instant, usize)>,
    /// The device has asked for less than its whole buffer: one that asks
    /// for all of it then had drained.
    asks_in_parts: bool,
    eq: Eq,
    /// The pause fade is done but the device was not told yet.
    pause_ready_due: bool,
}

impl Renderer {
    pub(crate) fn new(
        ring: Consumer<f32>,
        marks: Consumer<Mark>,
        events: Producer<CbEvent>,
        sh: Arc<Shared>,
        clock: Arc<OnceLock<PlayClock>>,
    ) -> Self {
        let vol = sh.volume_gain();
        Self {
            ring,
            marks,
            events,
            sh,
            clock,
            rate: 0,
            ch: 0,
            cfg_gen: 0,
            awaiting_sync: true,
            popped: 0,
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
            device_buffer_frames: 0,
            dropout: false,
            fresh: false,
            last_callback: None,
            asks_in_parts: false,
            eq: Eq::new(),
            pause_ready_due: false,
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

    /// Samples currently readable from the ring (offline harness).
    pub(crate) fn ring_available(&self) -> usize {
        self.ring.slots()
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
        if want_pause && !self.pausing {
            self.pausing = true;
            self.dropout = false;
            self.env_target = 0.0;
            self.env_step = self.env.max(0.001) / self.pause_frames as f32;
            if self.cur.is_none() || self.env <= 0.0 {
                self.env = 0.0;
                self.enter_hold();
            }
        } else if !want_pause && self.pausing {
            self.pausing = false;
            self.holding = false;
            self.env_target = 1.0;
            self.env_step = 1.0 / self.resume_frames as f32;
            self.moving = false;
            self.pause_ready_due = false;
            if !self.eq.ringing() {
                // Whatever the filters hold is from before the pause.
                self.eq.reset();
            }
        }
    }

    fn enter_hold(&mut self) {
        self.holding = true;
        self.moving = false;
        // Reported once the equalizer has rung out (see `render`).
        self.pause_ready_due = true;
        self.publish_cursor(0);
    }

    /// Applies queued flush marks. Only the newest matters: everything the
    /// older ones described is stale too.
    fn drain_flush_marks(&mut self) {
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
                    self.apply_flush(mark);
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

    fn suppressed(&self) -> bool {
        self.applied_gen < self.sh.suppress_until_gen.load(Ordering::Acquire)
    }

    fn apply_flush(&mut self, mark: Mark) {
        let immediate = if self.awaiting_sync {
            self.awaiting_sync = false;
            true
        } else {
            self.suppressed()
        };
        if !immediate {
            if let Some(p) = &mut self.pending {
                p.mark = mark;
                return;
            }
            let audible = self.env > 0.02
                && self.cur.is_some()
                && !self.pausing
                && !self.holding
                && mark.at > self.popped;
            if audible {
                let stale_frames = (mark.at - self.popped) / self.ch as u64;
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
        if immediate {
            self.eq.reset();
        }
        self.do_flush(mark);
    }

    fn do_flush(&mut self, mark: Mark) {
        let stale = mark.at.saturating_sub(self.popped) as usize;
        let stale = stale.min(self.ring.slots());
        if stale > 0
            && let Ok(chunk) = self.ring.read_chunk(stale)
        {
            chunk.commit_all();
        }
        self.popped = self.popped.max(mark.at.min(self.popped + stale as u64));
        self.cur_frames = 0;
        self.moving = false;
        self.announce(mark.ended, mark.start);
        self.cur = mark.start.map(|s| s.id);
        self.base_ns = mark.start.map_or(0, |s| s.pos_ns);
        self.speed = mark.start.map_or(Speed::ONE, |s| s.speed);
        self.fresh = mark.start.is_some();
        self.dropout = false;
        if mark.start.is_some() && !self.pausing && !self.holding {
            self.env = 0.0;
            self.env_target = 1.0;
            self.env_step = 1.0 / self.declick_frames as f32;
        }
        self.applied_gen = mark.gen_id;
        self.publish_cursor(0);
    }

    /// Emits the events a change of audible item implies.
    fn announce(&mut self, ended: Option<u64>, start: Option<Start>) {
        match (ended, start) {
            (Some(from), Some(s)) => self.push_event(CbEvent::Changed { from, to: s.id }),
            (Some(id), None) => self.push_event(CbEvent::Ended(id)),
            // Another item than the audible one is always a track change,
            // even on a reconfiguration flush: that flush swallowed the
            // boundary mark which would have announced it.
            (None, Some(s)) => match self.cur {
                Some(from) if from != s.id => self.push_event(CbEvent::Changed { from, to: s.id }),
                // The same id played anew (a restart, or the next source of
                // the same queue entry): a start the listener must hear of.
                Some(_) if s.announce => self.push_event(CbEvent::Started(s.id)),
                Some(_) => {}
                None if s.announce => self.push_event(CbEvent::Started(s.id)),
                None => {}
            },
            _ => {}
        }
    }

    fn apply_boundary(&mut self, mark: Mark, offset_frames: usize) {
        self.announce(mark.ended, mark.start);
        self.cur = mark.start.map(|s| s.id);
        self.base_ns = mark.start.map_or(0, |s| s.pos_ns);
        self.speed = mark.start.map_or(Speed::ONE, |s| s.speed);
        self.cur_frames = 0;
        if mark.start.is_none() {
            self.moving = false;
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

    /// The fade-out before a flush ran its course: perform the flush.
    fn finish_pending(&mut self) {
        if let Some(p) = self.pending.take() {
            self.do_flush(p.mark);
        }
    }

    /// Applies envelope, tap, volume and limiter to one segment of freshly
    /// read samples.
    fn shape(&mut self, seg: &mut [f32]) {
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
        self.last_callback = Some((now, frames));
        let buffer = self.device_buffer_frames;
        let whole = buffer > 0 && frames as u64 * 10 >= buffer * 9;
        if !whole {
            self.asks_in_parts = true;
        }
        let Some((previous, given)) = previous else { return };
        let gap = now.saturating_duration_since(previous);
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
                .fetch_min(self.ring.slots() as u64, Ordering::Relaxed);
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

/// Transparent below the knee, smoothly bends towards +-1.0 above it.
#[inline]
fn soft_limit(x: f32) -> f32 {
    let a = x.abs();
    if a <= LIMITER_KNEE {
        x
    } else {
        let room = 1.0 - LIMITER_KNEE;
        (LIMITER_KNEE + room * ((a - LIMITER_KNEE) / room).tanh()).copysign(x)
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
        self.declick_frames = self.declick_frames.max(1);
        self.pause_frames = self.pause_frames.max(1);
        self.resume_frames = self.resume_frames.max(1);
        self.last_callback = None;
        self.asks_in_parts = false;
        self.device_buffer_frames =
            ns_to_frames(self.sh.device_buffer_ns.load(Ordering::Relaxed), rate);
        self.vol_k = 1.0 - (-1.0 / (rate as f32 * VOLUME_TAU_MS / 1000.0)).exp();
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
            self.drain_flush_marks();
            if self.awaiting_sync || self.holding || self.suppressed() {
                break;
            }
            // A new item (a start, a seek) sounds once a whole block is
            // ready, or its end is: a first chunk followed by silence
            // stutters, and the decoder was only just told to begin. The
            // same goes for the rest of a block a flush cut short.
            if (w == 0 || self.fresh)
                && self.cur.is_some()
                && self.cur_frames == 0
                && self.pending.is_none()
                && self.marks.slots() == 0
                && self.ring.slots() < (frames - w) * ch + reserve
            {
                starting = true;
                break;
            }

            // How far can we copy before the next thing happens?
            let mut limit = u64::MAX;
            if let Some(p) = &self.pending {
                limit = p.fade_end_at.saturating_sub(self.popped);
                if limit == 0 {
                    self.finish_pending();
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
                        Some(to) if mark.at < self.popped => self.apply_flush(Mark {
                            at: to,
                            flush: true,
                            skip_to: None,
                            ..mark
                        }),
                        Some(to) => {
                            self.apply_boundary(mark, w);
                            self.skip_to(to);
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
            let available = self.ring.slots();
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

            let seg_frames = n / ch;
            if self.cur.is_some() && !self.moving {
                self.moving = true;
                self.publish_cursor(w);
            }
            self.fresh = false;
            self.shape(&mut out[w * ch..(w + seg_frames) * ch]);
            self.cur_frames += seg_frames as u64;
            w += seg_frames;

            if self.pausing && !self.holding && self.env <= 0.0 {
                self.enter_hold();
            }
        }

        if w < frames {
            out[w * ch..].fill(0.0);
            self.sh.tap.write_interleaved(&out[w * ch..frames * ch], ch);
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
        self.rendered += frames as u64;
        // The device may stop asking for audio once the fade is rendered
        // and nothing rings on.
        if self.pause_ready_due && !self.eq.ringing() {
            self.pause_ready_due = false;
            self.push_event(CbEvent::PauseReady);
        }

        let pos = self.item_pos_ns();

        self.sh.consumed_pos_ns.store(pos, Ordering::Relaxed);
        self.sh
            .consumed_id
            .store(self.cur.unwrap_or(u64::MAX), Ordering::Relaxed);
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
        let (mut marks_tx, marks_rx) = rtrb::RingBuffer::new(16);
        let (events_tx, _events_rx) = rtrb::RingBuffer::new(16);
        let mut r = Renderer::new(
            ring_rx,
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
            flush: true,
            skip_to: None,
            cfg_gen: sh.cfg_gen.load(Ordering::Acquire),

            gen_id,
            ended: None,
            start: Some(Start {
                id,
                pos_ns: 0,
                announce: true,
                speed: Speed::ONE,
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
    }

    #[test]
    fn suppress_until_gen_blocks_stale_samples_until_flush_arrives() {
        let (mut r, mut ring_tx, mut marks_tx, sh) = playing(8_000);
        let mut out = vec![0.0f32; 512];
        r.render(&mut out);
        assert!(out.iter().any(|&s| s.abs() > 0.01));

        sh.suppress_until_gen.store(2, Ordering::Release);
        out.fill(1.0);
        r.render(&mut out);
        assert!(out.iter().all(|&s| s == 0.0), "stale track must not leak while suppressed");

        let at = 8_000;
        push(&mut ring_tx, 4_000);
        marks_tx
            .push(Mark {
                at,
                flush: true,
                skip_to: None,
                cfg_gen: r.cfg_gen,
                gen_id: 2,
                ended: None,
                start: Some(Start { id: 2, pos_ns: 0, announce: true, speed: Speed::ONE }),
            })
            .unwrap();
        r.render(&mut out);
        assert_eq!(r.cur, Some(2));
        assert!(out.iter().any(|&s| s.abs() > 0.01), "new track plays after flush");
    }
}
