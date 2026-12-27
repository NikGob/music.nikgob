//! Lock-free visualizer tap: the audio callback appends mono samples to a
//! power-of-two ring of atomics; any thread can snapshot the latest ones.
//!
//! The writer (audio thread) does one relaxed store per frame and one release
//! store per block. A reader (the UI, only while a visualizer is visible)
//! copies the newest [`SNAPSHOT_LEN`] samples that are being heard (the
//! callback renders the device's latency ahead of the speakers) and checks,
//! seqlock style, that the writer did not lap it during the copy. Nobody ever
//! waits for anybody.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// Samples in a snapshot (about 85 ms at 48 kHz).
pub const SNAPSHOT_LEN: usize = 4096;
const RING_LEN: usize = 65_536;
/// The most a snapshot lags the newest sample (about 680 ms at 48 kHz).
const MAX_DELAY: usize = RING_LEN / 2;
const MASK: usize = RING_LEN - 1;

/// The shared sample ring. Cheap to clone through an `Arc`.
#[derive(Debug)]
pub struct VisualizerTap {
    samples: Box<[AtomicU32]>,
    /// Total mono samples ever written.
    written: AtomicU64,
    sample_rate: AtomicU32,
    /// Samples written but not heard yet (the output latency).
    delay: AtomicU32,
}

impl Default for VisualizerTap {
    fn default() -> Self {
        Self::new()
    }
}

impl VisualizerTap {
    /// An empty tap (a 48 kHz rate is assumed until the engine says otherwise).
    #[must_use]
    pub fn new() -> Self {
        Self {
            samples: (0..RING_LEN).map(|_| AtomicU32::new(0)).collect(),
            written: AtomicU64::new(0),
            sample_rate: AtomicU32::new(48_000),
            delay: AtomicU32::new(0),
        }
    }

    /// Sample rate of the samples in the tap.
    #[must_use]
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate.load(Ordering::Relaxed)
    }

    pub(crate) fn set_sample_rate(&self, rate: u32) {
        self.sample_rate.store(rate, Ordering::Relaxed);
    }

    /// How many of the newest samples are still on their way to the
    /// speakers; snapshots end before them.
    pub fn set_delay(&self, samples: u32) {
        self.delay
            .store(samples.min(MAX_DELAY as u32), Ordering::Relaxed);
    }

    /// Total samples ever written; lets a reader skip work when nothing new
    /// arrived (the music is paused).
    #[must_use]
    pub fn written(&self) -> u64 {
        self.written.load(Ordering::Acquire)
    }

    /// Appends interleaved frames as mono (channel average). Audio-thread safe:
    /// no locks, no allocation.
    pub fn write_interleaved(&self, frames: &[f32], channels: usize) {
        if channels == 0 {
            return;
        }
        let mut pos = self.written.load(Ordering::Relaxed);
        let inv = 1.0 / channels as f32;
        for frame in frames.chunks_exact(channels) {
            let mono = if channels == 2 {
                (frame[0] + frame[1]) * 0.5
            } else {
                frame.iter().sum::<f32>() * inv
            };
            let mono = if mono.is_finite() { mono } else { 0.0 };
            self.samples[pos as usize & MASK].store(mono.to_bits(), Ordering::Relaxed);
            pos += 1;
        }
        self.written.store(pos, Ordering::Release);
    }

    /// Appends mono samples (tests, and sources that are mono already).
    pub fn write_mono(&self, samples: &[f32]) {
        self.write_interleaved(samples, 1);
    }

    /// Copies the newest [`SNAPSHOT_LEN`] samples heard by now (see
    /// [`set_delay`](Self::set_delay)), oldest first, into `out`. Returns
    /// `false` (and leaves `out` unspecified) when fewer than `SNAPSHOT_LEN`
    /// samples were heard or the writer lapped the copy.
    pub fn snapshot(&self, out: &mut [f32; SNAPSHOT_LEN]) -> bool {
        self.snapshot_with_end(out).is_some()
    }

    /// Like [`Self::snapshot`], also returning the exclusive sample index
    /// (`end`) of the newest heard sample copied into `out[SNAPSHOT_LEN - 1]`.
    pub(crate) fn snapshot_with_end(&self, out: &mut [f32; SNAPSHOT_LEN]) -> Option<u64> {
        for _ in 0..4 {
            let written = self.written.load(Ordering::Acquire);
            let delay = u64::from(self.delay.load(Ordering::Relaxed));
            let end = written.saturating_sub(delay);
            if (end as usize) < SNAPSHOT_LEN {
                return None;
            }
            let start = end - SNAPSHOT_LEN as u64;
            for (i, slot) in out.iter_mut().enumerate() {
                *slot = f32::from_bits(
                    self.samples[(start as usize + i) & MASK].load(Ordering::Relaxed),
                );
            }
            std::sync::atomic::fence(Ordering::Acquire);
            let after = self.written.load(Ordering::Relaxed);
            // Samples older than `after - RING_LEN` may have been overwritten.
            if after - start <= RING_LEN as u64 {
                return Some(end);
            }
        }
        None
    }

    /// Copies only the newly heard samples since `from` (up to `out.len()`, or
    /// `prime_len` on the initial call when `from == 0`) into `out[..n]`.
    /// Returns `Some((end, n))` when new heard samples were copied cleanly
    /// without the writer lapping the range, or `None` when fewer than
    /// [`SNAPSHOT_LEN`] samples were heard overall or no new samples arrived.
    pub(crate) fn read_new(
        &self,
        from: u64,
        prime_len: usize,
        out: &mut [f32],
    ) -> Option<(u64, usize)> {
        if out.is_empty() {
            return None;
        }
        for _ in 0..4 {
            let written = self.written.load(Ordering::Acquire);
            let delay = u64::from(self.delay.load(Ordering::Relaxed));
            let end = written.saturating_sub(delay);
            if (end as usize) < SNAPSHOT_LEN || end <= from {
                return None;
            }
            let max_len = if from == 0 {
                prime_len.min(out.len())
            } else {
                out.len()
            };
            let start = if from == 0 {
                end.saturating_sub(max_len as u64)
            } else {
                from.max(end.saturating_sub(max_len as u64))
            };
            let n = (end - start) as usize;
            if n == 0 {
                return None;
            }
            for (i, slot) in out[..n].iter_mut().enumerate() {
                *slot = f32::from_bits(
                    self.samples[(start as usize + i) & MASK].load(Ordering::Relaxed),
                );
            }
            std::sync::atomic::fence(Ordering::Acquire);
            let after = self.written.load(Ordering::Relaxed);
            if after - start <= RING_LEN as u64 {
                return Some((end, n));
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_returns_the_newest_samples_in_order() {
        let tap = VisualizerTap::new();
        let mut out = [0.0; SNAPSHOT_LEN];
        assert!(!tap.snapshot(&mut out), "not enough samples yet");
        let data: Vec<f32> = (0..10_000).map(|i| i as f32).collect();
        tap.write_mono(&data);
        assert!(tap.snapshot(&mut out));
        assert_eq!(out[0], (10_000 - SNAPSHOT_LEN) as f32);
        assert_eq!(out[SNAPSHOT_LEN - 1], 9_999.0);
    }

    #[test]
    fn interleaved_stereo_is_averaged() {
        let tap = VisualizerTap::new();
        let mut stereo = Vec::new();
        for _ in 0..SNAPSHOT_LEN {
            stereo.extend_from_slice(&[1.0, 0.0]);
        }
        tap.write_interleaved(&stereo, 2);
        let mut out = [0.0; SNAPSHOT_LEN];
        assert!(tap.snapshot(&mut out));
        assert!(out.iter().all(|&s| (s - 0.5).abs() < 1e-6));
    }

    #[test]
    fn a_delay_ends_the_snapshot_before_the_samples_not_heard_yet() {
        let tap = VisualizerTap::new();
        let data: Vec<f32> = (0..10_000).map(|i| i as f32).collect();
        tap.write_mono(&data);
        tap.set_delay(1000);
        let mut out = [0.0; SNAPSHOT_LEN];
        assert!(tap.snapshot(&mut out));
        assert_eq!(out[SNAPSHOT_LEN - 1], 8_999.0);
        assert_eq!(out[0], (9_000 - SNAPSHOT_LEN) as f32);
        tap.set_delay(8_000);
        assert!(!tap.snapshot(&mut out), "not enough heard yet");
    }

    #[test]
    fn ring_wraps_without_losing_order() {
        let tap = VisualizerTap::new();
        let data: Vec<f32> = (0..RING_LEN * 3 + 123).map(|i| i as f32).collect();
        tap.write_mono(&data);
        let mut out = [0.0; SNAPSHOT_LEN];
        assert!(tap.snapshot(&mut out));
        let last = (data.len() - 1) as f32;
        assert_eq!(out[SNAPSHOT_LEN - 1], last);
        assert_eq!(out[0], last - (SNAPSHOT_LEN - 1) as f32);
    }
}
