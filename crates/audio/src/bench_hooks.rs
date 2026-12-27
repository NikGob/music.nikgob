//! Thin public wrappers over internal `nikgob-audio` DSP, synchronization, and
//! progressive-stem primitives for the offline `perf_bench` binary.
//!
//! Only compiled when the `perf-bench` feature is explicitly enabled.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

pub use crate::eq::eq_filter_gains;

/// Normalized second-order filter coefficients (`biquad::Coefs`).
#[derive(Clone, Copy, Debug)]
pub struct BiquadCoefs(crate::biquad::Coefs);

impl BiquadCoefs {
    /// Peaking EQ bell at `freq` Hz with quality `q` and gain `gain_db`.
    #[must_use]
    pub fn peaking(rate: f64, freq: f64, q: f64, gain_db: f64) -> Self {
        let (cos, sin) = crate::biquad::angle(rate, freq);
        Self(crate::biquad::Coefs::peaking_at(
            cos,
            sin / (2.0 * q),
            gain_db,
        ))
    }
}

/// Delay state of one biquad section for one channel (`biquad::State`).
#[derive(Clone, Copy, Debug, Default)]
pub struct BiquadState(crate::biquad::State);

impl BiquadState {
    #[inline]
    pub fn tick(&mut self, coefs: &BiquadCoefs, x: f64) -> f64 {
        self.0.tick(&coefs.0, x)
    }

    #[inline]
    pub fn settle(&mut self) {
        self.0.settle();
    }
}

/// Callback-side 10-band equalizer paired with its atomic `Shared` settings.
pub struct BenchEq {
    eq: crate::eq::Eq,
    sh: crate::shared::Shared,
}

impl Default for BenchEq {
    fn default() -> Self {
        Self::new()
    }
}

impl BenchEq {
    #[must_use]
    pub fn new() -> Self {
        Self {
            eq: crate::eq::Eq::new(),
            sh: crate::shared::Shared::new(),
        }
    }

    pub fn configure(&mut self, rate: u32) {
        self.eq.configure(rate);
    }

    pub fn set_curve(&self, on: bool, gains: [f32; crate::eq::EQ_BANDS], preamp_db: f32) {
        for (slot, g) in self.sh.eq_gains.iter().zip(gains) {
            slot.store(g.to_bits(), Ordering::Relaxed);
        }
        self.sh
            .eq_preamp
            .store(preamp_db.to_bits(), Ordering::Relaxed);
        self.sh.eq_on.store(on, Ordering::Relaxed);
        self.sh.eq_gen.fetch_add(1, Ordering::AcqRel);
    }

    #[inline]
    pub fn process(&mut self, seg: &mut [f32], channels: usize) {
        self.eq.process(&self.sh, seg, channels);
    }
}

/// Lock-free `(item_id, pos_ns)` seqlock (`shared::Consumed`).
#[derive(Debug, Default)]
pub struct BenchConsumed(crate::shared::Consumed);

impl BenchConsumed {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn write(&self, id: Option<u64>, pos_ns: u64) {
        self.0.write(id, pos_ns);
    }

    #[inline]
    pub fn read(&self) -> (Option<u64>, u64) {
        self.0.read()
    }

    /// Reads a consistent `(id, pos_ns)` snapshot and returns how many seqlock
    /// spin retries occurred.
    #[inline]
    pub fn read_with_retries(&self) -> ((Option<u64>, u64), u32) {
        self.0.read_with_retries()
    }
}

/// Snapshot payload for [`BenchCursor`].
#[derive(Clone, Copy, Debug, Default)]
pub struct BenchCursorSnapshot {
    pub has_item: bool,
    pub moving: bool,
    pub id: u64,
    pub pos_ns: u64,
    pub clock_ns: u64,
    pub applied_gen: u64,
    pub speed_num: u32,
    pub speed_den: u32,
}

/// Lock-free playback position anchor seqlock (`shared::Cursor`).
#[derive(Debug, Default)]
pub struct BenchCursor(crate::shared::Cursor);

impl BenchCursor {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn write(&self, s: BenchCursorSnapshot) {
        self.0.write(crate::shared::CursorSnapshot {
            has_item: s.has_item,
            moving: s.moving,
            id: s.id,
            pos_ns: s.pos_ns,
            clock_ns: s.clock_ns,
            applied_gen: s.applied_gen,
            speed: crate::types::Speed {
                num: s.speed_num.max(1),
                den: s.speed_den.max(1),
            },
        });
    }

    #[inline]
    pub fn read(&self) -> BenchCursorSnapshot {
        let s = self.0.read();
        BenchCursorSnapshot {
            has_item: s.has_item,
            moving: s.moving,
            id: s.id,
            pos_ns: s.pos_ns,
            clock_ns: s.clock_ns,
            applied_gen: s.applied_gen,
            speed_num: s.speed.num,
            speed_den: s.speed.den,
        }
    }
}

/// Per-frame vocal mix glide step for `rate` Hz (30 ms full sweep).
#[must_use]
pub fn vocal_glide_step(rate: u32) -> f32 {
    crate::render::bench_vocal_step(rate)
}

/// Runs `render::mix_vocals` over split vocal ring slices and optionally
/// applies `render::soft_limit` in place.
#[inline]
pub fn render_mix_vocals(
    dst: &mut [f32],
    voc: (&[f32], &[f32]),
    channels: usize,
    cur: &mut (f32, f32),
    target: (f32, f32),
    step: f32,
    apply_limiter: bool,
) {
    crate::render::bench_mix_vocals(dst, voc, channels, cur, target, step, apply_limiter);
}

/// Parameters for [`pipeline_crossfade_mix`].
#[derive(Clone, Copy, Debug)]
pub struct BenchCrossfadeParams {
    pub step: usize,
    pub channels: usize,
    pub done: u64,
    pub len: u64,
    pub out_gains: (f32, f32),
    pub in_gains: (f32, f32),
    pub cur_stems: bool,
    pub to_stems: bool,
    pub stem_targets: (f32, f32),
    pub vocal_solo: bool,
}

/// Runs `pipeline`'s equal-power crossfade mixer over stereo / dual-stem buffers.
#[inline]
pub fn pipeline_crossfade_mix(
    buf: &mut [f32],
    buf_b: &[f32],
    vocal_buf: &mut [f32],
    vocal_buf_b: &[f32],
    p: BenchCrossfadeParams,
) {
    crate::pipeline::bench_crossfade_mix(
        buf,
        buf_b,
        vocal_buf,
        vocal_buf_b,
        crate::pipeline::BenchCrossfadeParams {
            step: p.step,
            ch: p.channels,
            done: p.done,
            len: p.len,
            out_gains: p.out_gains,
            in_gains: p.in_gains,
            cur_stems: p.cur_stems,
            to_stems: p.to_stems,
            stem_targets: p.stem_targets,
            vocal_solo: p.vocal_solo,
        },
    );
}

/// Runs `pipeline::mix_tail`'s eased tail-addition pass over an interleaved buffer.
#[inline]
pub fn pipeline_mix_tail(
    out: &mut [f32],
    add: &[f32],
    channels: usize,
    left: u64,
    total: u64,
    gain: f32,
) {
    crate::pipeline::bench_mix_tail(out, add, channels, left, total, gain);
}

/// Outcome of [`BenchProgressiveStemPair::read_pair`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BenchProgressiveRead {
    Frames(usize),
    Waiting,
    Cancelled,
    Eof,
}

/// Decoder-thread reader wrapper over `decode::ProgressiveStemPair`.
pub struct BenchProgressiveStemPair(crate::decode::ProgressiveStemPair);

impl BenchProgressiveStemPair {
    pub fn new(stems: Arc<crate::ProgressiveStems>) -> Result<Self, crate::DecodeError> {
        crate::decode::ProgressiveStemPair::new(stems).map(Self)
    }

    pub fn seek_frame(&mut self, frame: u64) -> u64 {
        self.0.seek_frame(frame)
    }

    pub fn read_pair(
        &mut self,
        inst_out: &mut [f32],
        voc_out: &mut [f32],
        max_wait: Duration,
    ) -> Result<BenchProgressiveRead, crate::DecodeError> {
        self.0
            .read_pair(inst_out, voc_out, max_wait)
            .map(|r| match r {
                crate::decode::ProgressiveRead::Frames(n) => BenchProgressiveRead::Frames(n),
                crate::decode::ProgressiveRead::Waiting => BenchProgressiveRead::Waiting,
                crate::decode::ProgressiveRead::Cancelled => BenchProgressiveRead::Cancelled,
                crate::decode::ProgressiveRead::Eof => BenchProgressiveRead::Eof,
            })
    }
}
