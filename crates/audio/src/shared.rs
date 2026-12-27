//! State shared between the control thread, the decoder thread and the audio
//! callback. Everything here is atomics or lock-free: the callback touches no
//! mutex and no allocator.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering, fence};
use std::time::{Duration, Instant};

use crate::eq::EQ_BANDS;
use crate::tap::VisualizerTap;
use crate::types::Speed;

/// A clock that tells how much audio has been *heard*.
#[derive(Clone, Debug)]
pub(crate) enum PlayClock {
    /// fastframe-audio's clock: frames rendered less the device latency.
    Device(fastframe_audio::Clock),
    /// Driven by hand (offline backend and tests).
    Manual(Arc<ManualClock>),
}

impl PlayClock {
    pub(crate) fn played(&self) -> Duration {
        match self {
            Self::Device(clock) => clock.played(),
            Self::Manual(clock) => Duration::from_nanos(clock.nanos.load(Ordering::Acquire)),
        }
    }

    pub(crate) fn played_ns(&self) -> u64 {
        u64::try_from(self.played().as_nanos()).unwrap_or(u64::MAX)
    }

    /// Between rendering a sample and the device playing it, as the device
    /// last said (zero for the manual clock unless configured in tests).
    pub(crate) fn latency(&self) -> Duration {
        match self {
            Self::Device(clock) => clock.latency(),
            Self::Manual(clock) => Duration::from_nanos(clock.latency_ns.load(Ordering::Acquire)),
        }
    }
}

/// A hand-driven clock for the offline backend.
#[derive(Debug, Default)]
pub struct ManualClock {
    nanos: AtomicU64,
    latency_ns: AtomicU64,
}

impl ManualClock {
    pub(crate) fn set(&self, nanos: u64) {
        self.nanos.store(nanos, Ordering::Release);
    }

    #[cfg(test)]
    pub(crate) fn set_latency(&self, latency: Duration) {
        self.latency_ns.store(
            u64::try_from(latency.as_nanos()).unwrap_or(u64::MAX),
            Ordering::Release,
        );
    }
}

/// Where the audible item is on its timeline, published by the audio
/// callback as a seqlock so any thread can read a consistent snapshot.
#[derive(Debug, Default)]
pub(crate) struct Cursor {
    seq: AtomicU32,
    has_item: AtomicBool,
    moving: AtomicBool,
    id: AtomicU64,
    pos_ns: AtomicU64,
    clock_ns: AtomicU64,
    applied_gen: AtomicU64,
    speed: AtomicU64,
}

/// A consistent reading of the [`Cursor`].
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct CursorSnapshot {
    pub has_item: bool,
    /// Audio is flowing: the position advances with the clock.
    pub moving: bool,
    pub id: u64,
    /// Position of the item at `clock_ns` on the played clock.
    pub pos_ns: u64,
    pub clock_ns: u64,
    /// The newest flush generation the callback has applied.
    pub applied_gen: u64,
    /// How fast the position moves against the clock while it moves.
    pub speed: Speed,
}

impl Cursor {
    /// Single writer (the audio callback).
    pub(crate) fn write(&self, s: CursorSnapshot) {
        let seq = self.seq.load(Ordering::Relaxed);
        self.seq.store(seq.wrapping_add(1), Ordering::Relaxed);
        fence(Ordering::Release);
        self.has_item.store(s.has_item, Ordering::Relaxed);
        self.moving.store(s.moving, Ordering::Relaxed);
        self.id.store(s.id, Ordering::Relaxed);
        self.pos_ns.store(s.pos_ns, Ordering::Relaxed);
        self.clock_ns.store(s.clock_ns, Ordering::Relaxed);
        self.applied_gen.store(s.applied_gen, Ordering::Relaxed);
        self.speed.store(s.speed.pack(), Ordering::Relaxed);
        self.seq.store(seq.wrapping_add(2), Ordering::Release);
    }

    pub(crate) fn read(&self) -> CursorSnapshot {
        loop {
            let before = self.seq.load(Ordering::Acquire);
            if before & 1 == 1 {
                std::hint::spin_loop();
                continue;
            }
            let snap = CursorSnapshot {
                has_item: self.has_item.load(Ordering::Relaxed),
                moving: self.moving.load(Ordering::Relaxed),
                id: self.id.load(Ordering::Relaxed),
                pos_ns: self.pos_ns.load(Ordering::Relaxed),
                clock_ns: self.clock_ns.load(Ordering::Relaxed),
                applied_gen: self.applied_gen.load(Ordering::Relaxed),
                speed: Speed::unpack(self.speed.load(Ordering::Relaxed)),
            };
            fence(Ordering::Acquire);
            if self.seq.load(Ordering::Relaxed) == before {
                return snap;
            }
        }
    }
}

/// Last item id and item-relative position (ns) consumed by the audio callback,
/// published as a lock-free seqlock so the decoder never observes a torn
/// `(id, pos_ns)` pair across a track boundary (x86-64 or ARM64).
#[derive(Debug)]
pub(crate) struct Consumed {
    seq: AtomicU32,
    id: AtomicU64,
    pos_ns: AtomicU64,
}

impl Default for Consumed {
    fn default() -> Self {
        Self {
            seq: AtomicU32::new(0),
            id: AtomicU64::new(u64::MAX),
            pos_ns: AtomicU64::new(0),
        }
    }
}

impl Consumed {
    /// Single writer (the audio callback). Lock-free and allocation-free.
    pub(crate) fn write(&self, id: Option<u64>, pos_ns: u64) {
        let seq = self.seq.load(Ordering::Relaxed);
        self.seq.store(seq.wrapping_add(1), Ordering::Release);
        fence(Ordering::Release);
        self.id.store(id.unwrap_or(u64::MAX), Ordering::Relaxed);
        self.pos_ns.store(pos_ns, Ordering::Relaxed);
        self.seq.store(seq.wrapping_add(2), Ordering::Release);
    }

    /// Reads a consistent `(id, pos_ns)` snapshot.
    pub(crate) fn read(&self) -> (Option<u64>, u64) {
        loop {
            let before = self.seq.load(Ordering::Acquire);
            if before & 1 == 1 {
                std::hint::spin_loop();
                continue;
            }
            let raw_id = self.id.load(Ordering::Relaxed);
            let pos_ns = self.pos_ns.load(Ordering::Relaxed);
            fence(Ordering::Acquire);
            if self.seq.load(Ordering::Relaxed) == before {
                return ((raw_id != u64::MAX).then_some(raw_id), pos_ns);
            }
        }
    }

    /// Reads a consistent `(id, pos_ns)` snapshot and returns how many
    /// seqlock retries occurred before succeeding.
    #[cfg(feature = "perf-bench")]
    pub(crate) fn read_with_retries(&self) -> ((Option<u64>, u64), u32) {
        let mut retries = 0u32;
        loop {
            let before = self.seq.load(Ordering::Acquire);
            if before & 1 == 1 {
                retries = retries.saturating_add(1);
                std::hint::spin_loop();
                continue;
            }
            let raw_id = self.id.load(Ordering::Relaxed);
            let pos_ns = self.pos_ns.load(Ordering::Relaxed);
            fence(Ordering::Acquire);
            if self.seq.load(Ordering::Relaxed) == before {
                return (((raw_id != u64::MAX).then_some(raw_id), pos_ns), retries);
            }
            retries = retries.saturating_add(1);
        }
    }

    /// Returns `Some(pos_ns)` if the callback is currently consuming `want_id`.
    pub(crate) fn pos_of(&self, want_id: u64) -> Option<u64> {
        let (id, pos_ns) = self.read();
        (id == Some(want_id)).then_some(pos_ns)
    }

    /// Whether the callback is currently consuming `want_id`.
    pub(crate) fn is_id(&self, want_id: u64) -> bool {
        self.read().0 == Some(want_id)
    }
}

/// Zero-sized 64-byte alignment marker used to keep callback-written,
/// decoder-written, and control-written atomics on separate cache lines.
#[repr(align(64))]
#[derive(Debug, Default)]
struct CachePad;

/// Everything the three threads agree on.
#[repr(C)]
#[derive(Debug)]
pub(crate) struct Shared {
    // --- output configuration, written by `Render::configure` ---
    pub cfg_rate: AtomicU32,
    pub cfg_channels: AtomicU32,
    /// Bumped whenever the rate or channel count changes; the decoder thread
    /// answers every new value with a sync flush.
    pub cfg_gen: AtomicU32,
    // --- user settings ---
    /// Linear volume gain (already through the perceptual curve), f32 bits.
    pub volume: AtomicU32,
    /// Linear vocal stem mix level (`0.0..=1.0`), f32 bits (default `1.0`).
    pub vocal_level: AtomicU32,
    /// Vocal solo / acapella mode (`true`: inst -> 0.0, vocal -> 1.0).
    pub solo_vocal: AtomicBool,
    /// A fade over the volume of its own (the sleep timer's): the level it
    /// glides to (0..1, on the volume's perceptual curve), f32 bits, and
    /// how long the glide takes (ns, 0 = at once); then `fade_gen`, which
    /// the callback watches. The volume itself is left as it is.
    pub fade_level: AtomicU32,
    pub fade_over_ns: AtomicU64,
    pub fade_gen: AtomicU32,
    /// The duck (a voice assistant lowering the music): one request as one
    /// value, so the callback never takes the gain of one and the glide of
    /// another ([`pack_duck`]); then `duck_gen`, which the callback
    /// watches. Neither the volume nor the fade changes for it.
    pub duck: AtomicU64,
    pub duck_gen: AtomicU32,
    pub normalization: AtomicBool,
    /// Crossfade length in milliseconds; 0 means gapless.
    pub crossfade_ms: AtomicU32,
    /// The listener asked for pause: the callback fades out and holds.
    pub pause_req: AtomicBool,
    /// Monotonic generation bumped on every pause request so sub-callback
    /// Pause->Resume->Pause sequences still trigger a fresh `PauseReady`.
    pub pause_gen: AtomicU32,
    /// Monotonic generation bumped on every resume request so sub-callback
    /// Resume->Pause->Resume sequences still trigger a fresh `Resumed`.
    pub resume_gen: AtomicU32,
    // --- equalizer: the values first, then `eq_gen`, which the callback
    // watches ---
    pub eq_on: AtomicBool,
    /// Band gains in dB, f32 bits.
    pub eq_gains: [AtomicU32; EQ_BANDS],
    /// Gain before the bands in dB (never positive), f32 bits.
    pub eq_preamp: AtomicU32,
    pub eq_gen: AtomicU32,
    // --- published by the callback (isolated cache line) ---
    _pad_callback: CachePad,
    pub cursor: Cursor,
    /// Item-relative position (ns) of the next sample the callback will
    /// consume, paired atomically with the item it belongs to.
    pub consumed: Consumed,
    /// Callback blocks that ran out of data while an item was playing.
    pub underruns: AtomicU64,
    /// Callbacks of steady playback that came late or found the device
    /// buffer drained: the device itself ran dry.
    pub late_callbacks: AtomicU64,
    /// The longest time between two such callbacks since the control thread
    /// last took it, in microseconds.
    pub worst_callback_gap_us: AtomicU64,
    /// The fewest samples the ring held at a callback since the control
    /// thread last took it (`u64::MAX`: not measured).
    pub ring_low_samples: AtomicU64,
    /// The device buffer asked for, in nanoseconds (0: the driver's own,
    /// or a size in frames, unknown here).
    pub device_buffer_ns: AtomicU64,
    // --- published by the decoder thread (isolated cache line) ---
    _pad_decoder: CachePad,
    /// The decoder has nothing to produce (no current item).
    pub decoder_idle: AtomicBool,
    /// Commands sent to the decoder thread and not yet handled.
    pub inflight: AtomicU32,
    /// Absolute rendered-frame index at which the last item ended with
    /// nothing following (`u64::MAX` when none); lets the offline device
    /// cut its output exactly.
    pub end_frame: AtomicU64,
    pub tap: Arc<VisualizerTap>,
}

impl Shared {
    pub(crate) fn new() -> Self {
        Self {
            cfg_rate: AtomicU32::new(0),
            cfg_channels: AtomicU32::new(0),
            cfg_gen: AtomicU32::new(0),
            volume: AtomicU32::new(volume_curve(1.0).to_bits()),
            vocal_level: AtomicU32::new(1f32.to_bits()),
            solo_vocal: AtomicBool::new(false),
            fade_level: AtomicU32::new(1f32.to_bits()),
            fade_over_ns: AtomicU64::new(0),
            fade_gen: AtomicU32::new(0),
            duck: AtomicU64::new(pack_duck(1.0, Duration::ZERO)),
            duck_gen: AtomicU32::new(0),
            normalization: AtomicBool::new(true),
            crossfade_ms: AtomicU32::new(0),
            pause_req: AtomicBool::new(false),
            pause_gen: AtomicU32::new(0),
            resume_gen: AtomicU32::new(0),
            eq_on: AtomicBool::new(false),
            eq_gains: std::array::from_fn(|_| AtomicU32::new(0f32.to_bits())),
            eq_preamp: AtomicU32::new(0f32.to_bits()),
            eq_gen: AtomicU32::new(0),
            _pad_callback: CachePad,
            cursor: Cursor::default(),
            consumed: Consumed::default(),
            underruns: AtomicU64::new(0),
            late_callbacks: AtomicU64::new(0),
            worst_callback_gap_us: AtomicU64::new(0),
            ring_low_samples: AtomicU64::new(u64::MAX),
            device_buffer_ns: AtomicU64::new(0),
            _pad_decoder: CachePad,
            decoder_idle: AtomicBool::new(true),
            inflight: AtomicU32::new(0),
            end_frame: AtomicU64::new(u64::MAX),
            tap: Arc::new(VisualizerTap::new()),
        }
    }

    pub(crate) fn volume_gain(&self) -> f32 {
        let v = f32::from_bits(self.volume.load(Ordering::Relaxed));
        if v.is_finite() { v.clamp(0.0, 4.0) } else { 1.0 }
    }

    pub(crate) fn set_vocal_level(&self, level: f32) {
        let v = if level.is_finite() {
            level.clamp(0.0, 1.0)
        } else {
            1.0
        };
        self.vocal_level.store(v.to_bits(), Ordering::Relaxed);
    }

    pub(crate) fn vocal_level(&self) -> f32 {
        let v = f32::from_bits(self.vocal_level.load(Ordering::Relaxed));
        if v.is_finite() { v.clamp(0.0, 1.0) } else { 1.0 }
    }

    pub(crate) fn set_vocal_solo(&self, solo: bool) {
        self.solo_vocal.store(solo, Ordering::Relaxed);
    }

    pub(crate) fn vocal_solo(&self) -> bool {
        self.solo_vocal.load(Ordering::Relaxed)
    }

    /// Target `(inst_gain, vocal_gain)` for dual-stem playback.
    pub(crate) fn stem_targets(&self) -> (f32, f32) {
        if self.vocal_solo() {
            (0.0, 1.0)
        } else {
            (1.0, self.vocal_level())
        }
    }

    /// Asks the callback to glide the duck to the linear `gain` (clamped to
    /// 0..1; not a number is no duck) over `over`.
    pub(crate) fn set_duck(&self, gain: f32, over: Duration) {
        self.duck.store(pack_duck(gain, over), Ordering::Release);
        self.duck_gen.fetch_add(1, Ordering::AcqRel);
    }

    /// The duck asked for last: its gain and its glide.
    pub(crate) fn duck(&self) -> (f32, Duration) {
        unpack_duck(self.duck.load(Ordering::Acquire))
    }
}

/// Counts occurrences of something worth a warning and says when to report
/// them: at most once per `every`, with everything counted since the last
/// report. Not for the audio callback (it is used by the threads that log).
#[derive(Debug)]
pub(crate) struct LogLimiter {
    every: Duration,
    last: Option<Instant>,
    pending: u64,
}

impl LogLimiter {
    pub(crate) const fn new(every: Duration) -> Self {
        Self {
            every,
            last: None,
            pending: 0,
        }
    }

    /// Adds `n` occurrences seen at `now` (0 just asks). Returns how many to
    /// report when a report is due, and starts a new period.
    pub(crate) fn record(&mut self, n: u64, now: Instant) -> Option<u64> {
        self.pending = self.pending.saturating_add(n);
        if self.pending == 0 {
            return None;
        }
        let due = self
            .last
            .is_none_or(|t| now.saturating_duration_since(t) >= self.every);
        if !due {
            return None;
        }
        self.last = Some(now);
        Some(std::mem::take(&mut self.pending))
    }
}

/// A duck request in one word: the gain's `f32` bits above, the glide in
/// microseconds below (up to 71 minutes). The gain is clamped to 0..1, not
/// a number is no duck.
pub(crate) fn pack_duck(gain: f32, over: Duration) -> u64 {
    let gain = if gain.is_finite() { gain.clamp(0.0, 1.0) } else { 1.0 };
    let us = u32::try_from(over.as_micros()).unwrap_or(u32::MAX);
    (u64::from(gain.to_bits()) << 32) | u64::from(us)
}

pub(crate) fn unpack_duck(word: u64) -> (f32, Duration) {
    let gain = f32::from_bits((word >> 32) as u32);
    let us = (word & u64::from(u32::MAX)) as u32;
    (gain, Duration::from_micros(u64::from(us)))
}

/// Maximum allowed player volume slider value (200% boost).
pub const MAX_VOLUME: f32 = 2.0;

/// Perceptual volume curve: slider position 0..1 to linear gain.
pub(crate) fn volume_curve(v: f32) -> f32 {
    let v = if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        1.0
    };
    v * v * v
}

/// Player volume curve supporting optional boost above 100% up to [`MAX_VOLUME`]:
/// 0..=1 follows the cubic perceptual curve (`v^3`), while 1..=2 smoothly boosts
/// up to +12 dB (4x linear gain, tamed by the renderer's soft limiter).
pub(crate) fn player_volume_gain(v: f32) -> f32 {
    let v = if v.is_finite() {
        v.clamp(0.0, MAX_VOLUME)
    } else {
        1.0
    };
    if v <= 1.0 {
        v * v * v
    } else {
        2.0_f32.powf((v - 1.0) * 2.0)
    }
}

/// Nanoseconds for a number of frames at `rate`.
pub(crate) fn frames_to_ns(frames: u64, rate: u32) -> u64 {
    if rate == 0 {
        return 0;
    }
    (u128::from(frames) * 1_000_000_000 / u128::from(rate)) as u64
}

/// Frames (rounded) for a duration in nanoseconds at `rate`.
pub(crate) fn ns_to_frames(ns: u64, rate: u32) -> u64 {
    ((u128::from(ns) * u128::from(rate) + 500_000_000) / 1_000_000_000) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_roundtrip() {
        let c = Cursor::default();
        let s = CursorSnapshot {
            has_item: true,
            moving: true,
            id: 7,
            pos_ns: 123,
            clock_ns: 456,
            applied_gen: 9,
            speed: Speed { num: 6, den: 5 },
        };
        c.write(s);
        let r = c.read();
        assert!(r.has_item && r.moving);
        assert_eq!(r.speed, Speed { num: 6, den: 5 });

        assert_eq!(
            (r.id, r.pos_ns, r.clock_ns, r.applied_gen),
            (7, 123, 456, 9)
        );
    }

    #[test]
    fn volume_curve_is_cubic_and_clamped() {
        assert_eq!(volume_curve(0.0), 0.0);
        assert!((volume_curve(0.5) - 0.125).abs() < 1e-6);
        assert_eq!(volume_curve(2.0), 1.0);
        assert_eq!(volume_curve(f32::NAN), 1.0);
    }

    #[test]
    fn player_volume_gain_boosts_smoothly_up_to_200_percent() {
        assert_eq!(player_volume_gain(0.0), 0.0);
        assert!((player_volume_gain(0.5) - 0.125).abs() < 1e-6);
        assert!((player_volume_gain(1.0) - 1.0).abs() < 1e-6);
        assert!((player_volume_gain(1.5) - 2.0).abs() < 1e-5);
        assert!((player_volume_gain(2.0) - 4.0).abs() < 1e-5);
        assert!((player_volume_gain(3.0) - 4.0).abs() < 1e-5);
        assert_eq!(player_volume_gain(f32::NAN), 1.0);
    }

    #[test]
    fn log_limiter_reports_once_per_period_with_everything_counted() {
        let every = Duration::from_secs(10);
        let mut l = LogLimiter::new(every);
        let t0 = Instant::now();
        assert_eq!(l.record(0, t0), None, "nothing to report");
        assert_eq!(l.record(1, t0), Some(1), "the first one goes out at once");
        assert_eq!(l.record(2, t0 + Duration::from_secs(3)), None);
        assert_eq!(l.record(0, t0 + Duration::from_secs(9)), None);
        // The period is over: the held-back ones go out, even with no new one.
        assert_eq!(l.record(0, t0 + every), Some(2));
        assert_eq!(l.record(0, t0 + every * 3), None);
        assert_eq!(l.record(4, t0 + every * 3), Some(4));
    }

    #[test]
    fn a_duck_request_is_one_word_both_ways() {
        let (g, d) = unpack_duck(pack_duck(0.18, Duration::from_millis(120)));
        assert_eq!((g, d), (0.18, Duration::from_millis(120)));
        assert_eq!(unpack_duck(pack_duck(1.0, Duration::ZERO)), (1.0, Duration::ZERO));
        assert_eq!(unpack_duck(pack_duck(7.0, Duration::from_secs(5))).0, 1.0);
        assert_eq!(unpack_duck(pack_duck(f32::NAN, Duration::ZERO)).0, 1.0);
        assert_eq!(unpack_duck(pack_duck(-1.0, Duration::ZERO)).0, 0.0);
        // A glide too long for the word is the longest it holds.
        assert_eq!(unpack_duck(pack_duck(0.5, Duration::from_secs(1 << 40))).1, Duration::from_micros(u64::from(u32::MAX)));
        let sh = Shared::new();
        assert_eq!(sh.duck(), (1.0, Duration::ZERO));
        sh.set_duck(0.03, Duration::from_millis(80));
        assert_eq!(sh.duck(), (0.03, Duration::from_millis(80)));
        assert_eq!(sh.duck_gen.load(Ordering::Acquire), 1);
    }

    #[test]
    fn frame_ns_conversions_roundtrip() {
        for rate in [44_100, 48_000, 96_000] {
            for frames in [0u64, 1, 1000, 44_100 * 3 + 17] {
                assert_eq!(ns_to_frames(frames_to_ns(frames, rate), rate), frames);
            }
        }
    }

    #[test]
    fn vocal_level_defaults_to_full_and_clamps_safely() {
        let sh = Shared::new();
        assert_eq!(sh.vocal_level(), 1.0);
        sh.set_vocal_level(0.0);
        assert_eq!(sh.vocal_level(), 0.0);
        sh.set_vocal_level(0.35);
        assert!((sh.vocal_level() - 0.35).abs() < 1e-6);
        sh.set_vocal_level(-2.0);
        assert_eq!(sh.vocal_level(), 0.0);
        sh.set_vocal_level(5.0);
        assert_eq!(sh.vocal_level(), 1.0);
        sh.set_vocal_level(f32::NAN);
        assert_eq!(sh.vocal_level(), 1.0);
        sh.set_vocal_level(f32::INFINITY);
        assert_eq!(sh.vocal_level(), 1.0);
    }

    #[test]
    fn consumed_seqlock_prevents_torn_id_pos_pairs() {
        let c = Arc::new(Consumed::default());
        assert_eq!(c.read(), (None, 0));
        assert!(!c.is_id(0));
        assert_eq!(c.pos_of(0), None);

        c.write(Some(1), 210_000_000_000);
        assert!(c.is_id(1));
        assert_eq!(c.pos_of(1), Some(210_000_000_000));
        assert_eq!(c.pos_of(2), None);

        // Concurrent writer toggling between two distinct `(id, pos_ns)` pairs:
        // reader must never observe a cross-paired `(1, 0)` or `(2, 210s)`.
        let writer_c = Arc::clone(&c);
        let done = Arc::new(AtomicBool::new(false));
        let done_w = Arc::clone(&done);
        let t = std::thread::spawn(move || {
            let mut i = 0u64;
            while !done_w.load(Ordering::Relaxed) {
                if i % 2 == 0 {
                    writer_c.write(Some(1), 210_000_000_000);
                } else {
                    writer_c.write(Some(2), 0);
                }
                i = i.wrapping_add(1);
            }
        });
        let deadline = Instant::now() + Duration::from_millis(80);
        let mut checks = 0u64;
        while Instant::now() < deadline && checks < 50_000 {
            let pair = c.read();
            assert!(
                pair == (Some(1), 210_000_000_000) || pair == (Some(2), 0),
                "observed torn consumed pair: {pair:?}"
            );
            checks += 1;
        }
        done.store(true, Ordering::Relaxed);
        t.join().unwrap();
    }
}
