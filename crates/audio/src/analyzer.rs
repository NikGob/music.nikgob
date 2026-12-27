//! Spectrum and bass analysis for visualizers and the ambient glow.
//!
//! The analyzer is a plain struct owned by the UI. It does no work until
//! [`Analyzer::update`] is called, so a hidden visualizer costs nothing
//! except the audio callback's sample copy into the [`VisualizerTap`].

use std::sync::Arc;
use std::time::{Duration, Instant};

use realfft::num_complex::Complex;
use realfft::{RealFftPlanner, RealToComplex};

use crate::tap::{SNAPSHOT_LEN, VisualizerTap};

const DEFAULT_BANDS: usize = 64;
const LOW_HZ: f32 = 30.0;
const HIGH_HZ: f32 = 16_000.0;
const BASS_LOW_HZ: f32 = 20.0;
const BASS_HIGH_HZ: f32 = 150.0;
/// Band levels span this many dB below full scale.
const BAND_RANGE_DB: f32 = 70.0;
/// Bass RMS level mapped to 0.0 and 1.0.
const BASS_FLOOR_DB: f32 = -45.0;
const BASS_CEIL_DB: f32 = -6.0;

const BAND_ATTACK: f32 = 0.030;
const BAND_RELEASE: f32 = 0.180;
const BASS_ATTACK: f32 = 0.025;
const BASS_RELEASE: f32 = 0.200;
/// Hold the last measured targets briefly across frames where no new audio
/// callback arrived yet (120–240 Hz displays poll faster than 5–10 ms audio
/// blocks), then release smoothly to zero once playback truly pauses/stalls.
const STALE_HOLD_S: f32 = 0.032;
/// Samples used to prime the time-domain bass filter on the very first call.
const BASS_PRIME_LEN: usize = 2048;
/// Exponential mean-square integration time constant for phase-invariant RMS.
const BASS_ENV_TAU_S: f64 = 0.025;

#[derive(Clone, Copy, Default)]
struct BassBiquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1: f64,
    z2: f64,
}

impl BassBiquad {
    fn hpf(fs: f64, fc: f64, q: f64) -> Self {
        let w0 = std::f64::consts::TAU * (fc / fs).clamp(1e-5, 0.45);
        let c = w0.cos();
        let a = w0.sin() / (2.0 * q);
        let a0 = 1.0 + a;
        Self {
            b0: (1.0 + c) * 0.5 / a0,
            b1: -(1.0 + c) / a0,
            b2: (1.0 + c) * 0.5 / a0,
            a1: -2.0 * c / a0,
            a2: (1.0 - a) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    fn lpf(fs: f64, fc: f64, q: f64) -> Self {
        let w0 = std::f64::consts::TAU * (fc / fs).clamp(1e-5, 0.45);
        let c = w0.cos();
        let a = w0.sin() / (2.0 * q);
        let a0 = 1.0 + a;
        Self {
            b0: (1.0 - c) * 0.5 / a0,
            b1: (1.0 - c) / a0,
            b2: (1.0 - c) * 0.5 / a0,
            a1: -2.0 * c / a0,
            a2: (1.0 - a) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    #[inline]
    fn tick(&mut self, x: f64) -> f64 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }

    #[inline]
    fn settle(&mut self) {
        if self.z1.abs() < 1e-18 {
            self.z1 = 0.0;
        }
        if self.z2.abs() < 1e-18 {
            self.z2 = 0.0;
        }
    }
}

/// Time-domain 20–150 Hz Butterworth bandpass + phase-invariant RMS envelope.
/// Runs directly over newly arrived mono samples without any FFT.
#[derive(Default)]
struct BassFilter {
    rate: u32,
    hp: BassBiquad,
    lp1: BassBiquad,
    lp2: BassBiquad,
    env_alpha: f64,
    mean_sq: f64,
}

impl BassFilter {
    fn ensure_rate(&mut self, rate: u32) {
        let rate = rate.max(8_000);
        if self.rate == rate {
            return;
        }
        let fs = f64::from(rate);
        // 2nd-order Butterworth HPF at 20 Hz + 4th-order Butterworth LPF at 150 Hz.
        self.hp = BassBiquad::hpf(fs, f64::from(BASS_LOW_HZ), std::f64::consts::FRAC_1_SQRT_2);
        self.lp1 = BassBiquad::lpf(fs, f64::from(BASS_HIGH_HZ), 0.541_196_100_146_197);
        self.lp2 = BassBiquad::lpf(fs, f64::from(BASS_HIGH_HZ), 1.306_562_964_876_376_6);
        self.env_alpha = 1.0 - (-1.0 / (BASS_ENV_TAU_S * fs)).exp();
        self.mean_sq = 0.0;
        self.rate = rate;
    }

    fn process(&mut self, samples: &[f32], rate: u32) -> f32 {
        self.ensure_rate(rate);
        let alpha = self.env_alpha;
        let mut ms = self.mean_sq;
        for &s in samples {
            let x = f64::from(s);
            let y = self.lp2.tick(self.lp1.tick(self.hp.tick(x)));
            ms += alpha * (y * y - ms);
        }
        self.hp.settle();
        self.lp1.settle();
        self.lp2.settle();
        if ms < 1e-18 || !ms.is_finite() {
            ms = 0.0;
        }
        self.mean_sq = ms;
        let rms = ms.sqrt() as f32;
        ((db(rms) - BASS_FLOOR_DB) / (BASS_CEIL_DB - BASS_FLOOR_DB)).clamp(0.0, 1.0)
    }
}

/// FFT-based spectrum and time-domain bass analyzer over [`VisualizerTap`].
pub struct Analyzer {
    tap: Arc<VisualizerTap>,
    fft: Arc<dyn RealToComplex<f32>>,
    window: Vec<f32>,
    samples: Box<[f32; SNAPSHOT_LEN]>,
    input: Vec<f32>,
    spectrum: Vec<Complex<f32>>,
    scratch: Vec<Complex<f32>>,
    amplitude: Vec<f32>,
    /// Inclusive FFT bin range of each band (for the rate in `edges_rate`).
    edges: Vec<(usize, usize)>,
    edges_rate: u32,
    bands: Vec<f32>,
    targets: Vec<f32>,
    bass_filter: BassFilter,
    bass_pos: u64,
    last_bass_target: f32,
    stale_s: f32,
    bass: f32,
    last_written: u64,
    last_update: Option<Instant>,
}

impl Analyzer {
    /// An analyzer with 64 log-spaced bands.
    #[must_use]
    pub fn new(tap: Arc<VisualizerTap>) -> Self {
        Self::with_bands(tap, DEFAULT_BANDS)
    }

    /// An analyzer with `bands` log-spaced bands (clamped to 4..=256).
    #[must_use]
    pub fn with_bands(tap: Arc<VisualizerTap>, bands: usize) -> Self {
        let bands = bands.clamp(4, 256);
        let fft = RealFftPlanner::<f32>::new().plan_fft_forward(SNAPSHOT_LEN);
        let window = (0..SNAPSHOT_LEN)
            .map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / SNAPSHOT_LEN as f32).cos())
            .collect();
        let input = fft.make_input_vec();
        let spectrum = fft.make_output_vec();
        let scratch = fft.make_scratch_vec();
        let amplitude = vec![0.0; spectrum.len()];
        Self {
            tap,
            fft,
            window,
            samples: Box::new([0.0; SNAPSHOT_LEN]),
            input,
            spectrum,
            scratch,
            amplitude,
            edges: Vec::new(),
            edges_rate: 0,
            bands: vec![0.0; bands],
            targets: vec![0.0; bands],
            bass_filter: BassFilter::default(),
            bass_pos: 0,
            last_bass_target: 0.0,
            stale_s: 0.0,
            bass: 0.0,
            last_written: 0,
            last_update: None,
        }
    }

    /// Smoothed band levels, 0.0..=1.0, low frequency first.
    #[must_use]
    pub fn bands(&self) -> &[f32] {
        &self.bands
    }

    /// Copies the smoothed band levels into `dst`, reusing its allocation.
    pub fn copy_bands_into(&self, dst: &mut Vec<f32>) {
        dst.clear();
        dst.extend_from_slice(&self.bands);
    }

    /// Bass (20-150 Hz) energy, 0.0..=1.0, attack/release smoothed and never
    /// above 1.0.
    #[must_use]
    pub fn bass_energy(&self) -> f32 {
        self.bass
    }

    /// Centre frequency of band `i`, in Hz.
    #[must_use]
    pub fn band_center_hz(&self, i: usize) -> f32 {
        let n = self.bands.len() as f32;
        let hi = HIGH_HZ.min(self.tap.sample_rate() as f32 * 0.5 * 0.98);
        LOW_HZ * (hi / LOW_HZ).powf((i as f32 + 0.5) / n)
    }

    /// Analyzes the newest samples, measuring the time since the previous call
    /// itself. Call once per UI frame while the visualizer is visible.
    pub fn update(&mut self) {
        let now = Instant::now();
        let dt = self
            .last_update
            .map_or(Duration::from_millis(16), |t| now - t);
        self.last_update = Some(now);
        self.update_with_dt(dt);
    }

    /// Analyzes only the 20–150 Hz bass energy using a time-domain Butterworth
    /// bandpass + RMS estimator over newly arrived samples (zero FFT, skipping
    /// the 4096-sample copy and 64-band pass). Leaves [`Self::bands`] untouched.
    pub fn update_bass_only(&mut self) {
        let now = Instant::now();
        let dt = self
            .last_update
            .map_or(Duration::from_millis(16), |t| now - t);
        self.last_update = Some(now);
        self.update_bass_only_with_dt(dt);
    }

    /// Like [`update_bass_only`](Self::update_bass_only) with an explicit time step.
    pub fn update_bass_only_with_dt(&mut self, dt: Duration) {
        let dt = dt.as_secs_f32().clamp(0.001, 0.25);
        let rate = self.tap.sample_rate();
        let written = self.tap.written();
        let fresh = written != self.last_written;
        self.last_written = written;

        let got = fresh
            .then(|| {
                self.tap
                    .read_new(self.bass_pos, BASS_PRIME_LEN, &mut self.samples[..])
            })
            .flatten();
        if let Some((end, n)) = got {
            self.bass_pos = end;
            self.last_bass_target = self.bass_filter.process(&self.samples[..n], rate);
            self.stale_s = 0.0;
        } else {
            self.stale_s += dt;
            if self.stale_s > STALE_HOLD_S {
                self.last_bass_target = 0.0;
            }
        }
        self.bass = smooth(self.bass, self.last_bass_target, dt, BASS_ATTACK, BASS_RELEASE);
    }

    /// Like [`update`](Self::update) with an explicit time step (tests,
    /// fixed-rate drivers).
    pub fn update_with_dt(&mut self, dt: Duration) {
        let dt = dt.as_secs_f32().clamp(0.001, 0.25);
        let rate = self.tap.sample_rate();
        let written = self.tap.written();
        let fresh = written != self.last_written;
        self.last_written = written;

        let end = if fresh {
            self.tap.snapshot_with_end(&mut self.samples)
        } else {
            None
        };
        if let Some(end) = end {
            self.stale_s = 0.0;
            self.targets.fill(0.0);
            if self.edges_rate != rate {
                self.rebuild_edges(rate);
            }
            if self.run_fft() {
                // A full-scale sine under a Hann window peaks at N/4.
                let k = 4.0 / SNAPSHOT_LEN as f32;
                for (a, c) in self.amplitude.iter_mut().zip(&self.spectrum) {
                    *a = c.norm_sqr();
                }
                for (target, &(lo, hi)) in self.targets.iter_mut().zip(&self.edges) {
                    let peak_sq = self.amplitude[lo..=hi].iter().copied().fold(0.0, f32::max);
                    let peak = peak_sq.sqrt() * k;
                    *target = ((db(peak) + BAND_RANGE_DB) / BAND_RANGE_DB).clamp(0.0, 1.0);
                }
            }
            if end > self.bass_pos {
                let n = if self.bass_pos == 0 {
                    BASS_PRIME_LEN.min(SNAPSHOT_LEN)
                } else {
                    (end - self.bass_pos).min(SNAPSHOT_LEN as u64) as usize
                };
                self.bass_pos = end;
                self.last_bass_target =
                    self.bass_filter.process(&self.samples[SNAPSHOT_LEN - n..], rate);
            }
        } else {
            self.stale_s += dt;
            if self.stale_s > STALE_HOLD_S {
                self.targets.fill(0.0);
                self.last_bass_target = 0.0;
            }
        }
        let attack_alpha = 1.0 - (-dt / BAND_ATTACK).exp();
        let release_alpha = 1.0 - (-dt / BAND_RELEASE).exp();
        for (v, &t) in self.bands.iter_mut().zip(&self.targets) {
            let alpha = if t > *v { attack_alpha } else { release_alpha };
            *v = (*v + (t - *v) * alpha).clamp(0.0, 1.0);
        }
        self.bass = smooth(self.bass, self.last_bass_target, dt, BASS_ATTACK, BASS_RELEASE);
    }

    fn run_fft(&mut self) -> bool {
        for ((x, s), w) in self
            .input
            .iter_mut()
            .zip(self.samples.iter())
            .zip(&self.window)
        {
            *x = s * w;
        }
        self.fft
            .process_with_scratch(&mut self.input, &mut self.spectrum, &mut self.scratch)
            .is_ok()
    }

    fn rebuild_edges(&mut self, rate: u32) {
        let n = self.bands.len();
        let hi = HIGH_HZ.min(rate as f32 * 0.5 * 0.98);
        let bin_hz = rate as f32 / SNAPSHOT_LEN as f32;
        let max_bin = SNAPSHOT_LEN / 2;
        self.edges = (0..n)
            .map(|i| {
                let f0 = LOW_HZ * (hi / LOW_HZ).powf(i as f32 / n as f32);
                let f1 = LOW_HZ * (hi / LOW_HZ).powf((i + 1) as f32 / n as f32);
                let lo_bin = ((f0 / bin_hz).round() as usize).clamp(1, max_bin);
                let hi_bin = ((f1 / bin_hz).round() as usize).clamp(lo_bin, max_bin);
                (lo_bin, hi_bin)
            })
            .collect();
        self.edges_rate = rate;
    }
}

fn db(amplitude: f32) -> f32 {
    20.0 * amplitude.max(1e-9).log10()
}

/// Exponential approach: reaches the target without overshoot.
fn smooth(current: f32, target: f32, dt: f32, attack: f32, release: f32) -> f32 {
    let tau = if target > current { attack } else { release };
    let alpha = 1.0 - (-dt / tau).exp();
    (current + (target - current) * alpha).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed_sine(tap: &VisualizerTap, hz: f32, amp: f32, start: usize, samples: usize) {
        let data: Vec<f32> = (start..start + samples)
            .map(|i| amp * (std::f32::consts::TAU * hz * i as f32 / 48_000.0).sin())
            .collect();
        tap.write_mono(&data);
    }

    fn settle(a: &mut Analyzer, tap: &VisualizerTap, hz: f32, amp: f32) {
        let mut pos = 8192;
        for _ in 0..60 {
            feed_sine(tap, hz, amp, pos, 768);
            pos += 768;
            a.update_with_dt(Duration::from_millis(16));
        }
    }

    fn peak_band(a: &Analyzer) -> usize {
        a.bands()
            .iter()
            .enumerate()
            .fold((0, 0.0), |m, (i, &v)| if v > m.1 { (i, v) } else { m })
            .0
    }

    #[test]
    fn sixty_hz_sine_drives_bass_and_lights_the_right_band() {
        let tap = Arc::new(VisualizerTap::new());
        tap.set_sample_rate(48_000);
        feed_sine(&tap, 60.0, 0.5, 0, 8192);
        let mut a = Analyzer::new(Arc::clone(&tap));
        settle(&mut a, &tap, 60.0, 0.5);
        assert!(a.bass_energy() > 0.8, "bass {}", a.bass_energy());
        let hz = a.band_center_hz(peak_band(&a));
        assert!((45.0..85.0).contains(&hz), "peak band at {hz} Hz");
    }

    #[test]
    fn high_tone_does_not_move_the_bass_meter() {
        let tap = Arc::new(VisualizerTap::new());
        tap.set_sample_rate(48_000);
        feed_sine(&tap, 5000.0, 0.5, 0, 8192);
        let mut a = Analyzer::new(Arc::clone(&tap));
        settle(&mut a, &tap, 5000.0, 0.5);
        assert!(a.bass_energy() < 0.05, "bass {}", a.bass_energy());
        let hz = a.band_center_hz(peak_band(&a));
        assert!((4000.0..6300.0).contains(&hz), "peak band at {hz} Hz");
    }

    #[test]
    fn bass_never_overshoots_and_releases_to_zero() {
        let tap = Arc::new(VisualizerTap::new());
        tap.set_sample_rate(48_000);
        feed_sine(&tap, 50.0, 1.0, 0, 8192);
        let mut a = Analyzer::new(Arc::clone(&tap));
        let mut prev = 0.0;
        let mut pos = 8192;
        for i in 0..200 {
            feed_sine(&tap, 50.0, 1.0, pos, 800 + i % 3);
            pos += 800 + i % 3;
            a.update_with_dt(Duration::from_millis(16));
            let b = a.bass_energy();
            assert!((0.0..=1.0).contains(&b), "{b}");
            assert!(b + 1e-6 >= prev, "attack must be monotonic: {prev} -> {b}");
            prev = b;
        }
        for _ in 0..300 {
            a.update_with_dt(Duration::from_millis(16));
        }
        assert!(a.bass_energy() < 0.01);
        assert!(a.bands().iter().all(|&v| v < 0.01));
    }

    #[test]
    fn silence_reads_zero() {
        let tap = Arc::new(VisualizerTap::new());
        feed_sine(&tap, 100.0, 0.0, 0, 8192);
        let mut a = Analyzer::new(Arc::clone(&tap));
        a.update_with_dt(Duration::from_millis(16));
        assert_eq!(a.bass_energy(), 0.0);
    }

    #[test]
    fn copy_bands_into_reuses_destination_capacity() {
        let tap = Arc::new(VisualizerTap::new());
        tap.set_sample_rate(48_000);
        feed_sine(&tap, 60.0, 0.5, 0, 8192);
        let mut a = Analyzer::new(Arc::clone(&tap));
        settle(&mut a, &tap, 60.0, 0.5);

        let mut dst = Vec::with_capacity(DEFAULT_BANDS);
        let ptr = dst.as_ptr();
        a.copy_bands_into(&mut dst);
        assert_eq!(dst.as_slice(), a.bands());
        assert_eq!(dst.as_ptr(), ptr, "reuses existing Vec allocation");
    }

    #[test]
    fn update_bass_only_matches_full_update() {
        let tap_full = Arc::new(VisualizerTap::new());
        let tap_bass = Arc::new(VisualizerTap::new());
        tap_full.set_sample_rate(48_000);
        tap_bass.set_sample_rate(48_000);
        feed_sine(&tap_full, 60.0, 0.5, 0, 8192);
        feed_sine(&tap_bass, 60.0, 0.5, 0, 8192);

        let mut full = Analyzer::new(Arc::clone(&tap_full));
        let mut bass_only = Analyzer::new(Arc::clone(&tap_bass));
        let mut pos = 8192;
        for step in 0..80 {
            let (hz, amp) = if step < 40 { (60.0, 0.5) } else { (5000.0, 0.5) };
            feed_sine(&tap_full, hz, amp, pos, 768);
            feed_sine(&tap_bass, hz, amp, pos, 768);
            pos += 768;
            full.update_with_dt(Duration::from_millis(16));
            bass_only.update_bass_only_with_dt(Duration::from_millis(16));
            assert!(
                (full.bass_energy() - bass_only.bass_energy()).abs() < 1e-5,
                "step {step}: full={} bass_only={}",
                full.bass_energy(),
                bass_only.bass_energy(),
            );
        }
        // Release to zero without fresh samples matches too.
        for _ in 0..40 {
            full.update_with_dt(Duration::from_millis(16));
            bass_only.update_bass_only_with_dt(Duration::from_millis(16));
            assert!((full.bass_energy() - bass_only.bass_energy()).abs() < 1e-5);
        }
    }

    #[test]
    fn high_refresh_frames_between_audio_callbacks_do_not_dip_toward_zero() {
        let tap = Arc::new(VisualizerTap::new());
        tap.set_sample_rate(48_000);
        feed_sine(&tap, 60.0, 0.5, 0, 8192);
        let mut a = Analyzer::new(Arc::clone(&tap));
        let mut pos = 8192;
        let mut acc_us = 0u64;
        let frame_dt = Duration::from_micros(4_167); // ~240 Hz display
        let mut min_bass = f32::MAX;
        let mut max_bass = 0.0f32;
        for f in 0..180 {
            acc_us += 4_167;
            if acc_us >= 10_000 {
                acc_us -= 10_000;
                feed_sine(&tap, 60.0, 0.5, pos, 480); // 10 ms WASAPI callback
                pos += 480;
            }
            a.update_bass_only_with_dt(frame_dt);
            if f >= 80 {
                let b = a.bass_energy();
                min_bass = min_bass.min(b);
                max_bass = max_bass.max(b);
            }
        }
        assert!(min_bass > 0.85, "bass dipped on high-refresh monitor: min={min_bass} max={max_bass}");
        assert!(max_bass - min_bass < 0.03, "bass oscillated: min={min_bass} max={max_bass}");
    }
}
