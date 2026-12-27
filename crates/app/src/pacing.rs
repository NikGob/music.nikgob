//! The frame limit («Частота кадров») on top of vsync.
//!
//! With vsync every frame waits for a vblank, so a limit below the
//! display's refresh made by sleeping a fixed time lands frames on two and
//! three vblanks in turn (13.9 and 20.8 ms for 60 on 144 Hz), and the
//! time-based springs judder. Knowing the refresh rate, the limit is
//! rounded to the nearest refresh / n and the sleep ends just after the
//! (n − 1)-th vblank, so every frame takes exactly n of them; a limit of
//! at least 95 % of the refresh does not sleep at all (vsync paces it).
//! Without the refresh rate, or when the swap turns out not to wait for
//! the vblank (frames come faster than n vblanks), the old fixed sleep
//! stays.

use std::time::{Duration, Instant};

/// How the frames are paced.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Pace {
    /// Vsync alone.
    Free,
    /// A frame every `n` vblanks of `period`.
    Vblanks { n: u32, period: Duration },
    /// No refresh rate known: frames this far apart.
    Every(Duration),
}

impl Pace {
    /// The pace for a limit of `fps` frames a second on a display of
    /// `refresh` Hz (`None`: unknown).
    pub fn of(fps: u32, refresh: Option<f64>) -> Self {
        let fps = f64::from(fps.max(1));
        let Some(hz) = refresh.filter(|hz| (20.0..=1000.0).contains(hz)) else {
            return Self::Every(Duration::from_secs_f64(1.0 / fps));
        };
        if fps >= 0.95 * hz {
            return Self::Free;
        }
        // The nearest frame time a whole number of vblanks gives.
        let n = (hz / fps).round().max(1.0) as u32;
        if n == 1 {
            Self::Free
        } else {
            Self::Vblanks { n, period: Duration::from_secs_f64(1.0 / hz) }
        }
    }

    /// How long to sleep before eframe paints, `began` after this frame
    /// started (right after the last vblank while something animates) and
    /// `spent` after the last frame's own code ended.
    pub fn wait(self, began: Duration, spent: Duration) -> Duration {
        match self {
            Self::Free => Duration::ZERO,
            Self::Every(budget) => budget.saturating_sub(spent),
            // Past the (n − 1)-th vblank by a quarter of one, with the
            // rest of it left for painting: the swap then waits for the
            // n-th.
            Self::Vblanks { n, period } => (period * (n - 1) + period / 4).saturating_sub(began),
        }
    }
}

/// Frames paced continuously this many times before the swap is judged.
const JUDGED_AFTER: usize = 24;
/// How long the monitor refresh rate stays cached before re-querying the OS.
const REFRESH_CACHE: Duration = Duration::from_secs(30);
/// How far from the wall clock a frame's animation time may sit on the
/// vsync grid, in refresh periods.
const SNAP_REACH: f64 = 0.35;
/// A longer gap between frames (the window rested) starts the grid anew.
const SNAP_GAP_S: f64 = 0.25;

/// The animation time of a frame that starts at `wall`, `last` the time
/// the frame before was given: on the grid of whole refresh periods from
/// `last` when that is within [`SNAP_REACH`] of a period of `wall`, so
/// frames shown one vblank apart move one period apart, however late each
/// one's code started. Otherwise (a pause, a late frame) `wall` itself.
/// Never earlier than `last`.
pub fn snap(last: f64, wall: f64, period: f64) -> f64 {
    let gap = wall - last;
    if !period.is_finite() || period <= 0.0 || !gap.is_finite() || gap < 0.0 || gap > SNAP_GAP_S {
        return wall.max(last);
    }
    let on_grid = last + (gap / period).round() * period;
    if (wall - on_grid).abs() <= SNAP_REACH * period { on_grid } else { wall }
}

/// The pacing of the window's frames.
pub struct Pacer {
    hz: Option<f64>,
    read: Option<Instant>,
    /// When this frame began (after any pre-frame pacing sleep).
    began: Instant,
    /// The last frame slept to a vblank.
    slept: Option<Pace>,
    /// Pending pace armed at the end of the previous frame and executed at the
    /// start of the next frame (after `swap_buffers`, never mid-frame).
    pending: Option<Pace>,
    /// True once `began` is phase-aligned past a vblank boundary.
    aligned: bool,
    /// Frame to frame times while sleeping to vblanks.
    gaps: Vec<Duration>,
    /// The swap was seen not to wait for the vblank on this display.
    unsynced: bool,
    /// The animation time the last frame was given ([`Self::anim_time`]).
    anim: Option<f64>,
    /// True on the first frame waking from idle so Frame 1 locks onto the
    /// real post-swap vblank phase instead of freezing at `dt == 0`.
    just_woke: bool,
}

impl Default for Pacer {
    fn default() -> Self {
        Self {
            hz: None,
            read: None,
            began: Instant::now(),
            slept: None,
            pending: None,
            aligned: false,
            gaps: Vec::new(),
            unsynced: false,
            anim: None,
            just_woke: false,
        }
    }
}

impl Pacer {
    /// At the start of a frame.
    pub fn begin(&mut self) {
        let now = Instant::now();
        if let Some(Pace::Vblanks { n, period }) = self.slept.take() {
            self.gaps.push(now - self.began);
            if self.gaps.len() >= JUDGED_AFTER {
                self.gaps.sort_unstable();
                // Waiting for vblanks, no frame is shorter than n of them
                // (bar timer noise); not waiting, they all are.
                if self.gaps[self.gaps.len() / 2] < period * n - period / 2 {
                    self.unsynced = true;
                    self.anim = None;
                    log::info!("frame limit: the swap does not wait for the vblank here; a fixed sleep paces it");
                }
                self.gaps.clear();
            }
        } else {
            self.gaps.clear();
        }
        self.began = now;
    }

    /// Refreshes cached monitor Hz when stale and returns the active [`Pace`].
    fn pace_for(&mut self, frame: &eframe::Frame, fps: u32) -> Pace {
        if self.read.is_none_or(|t| t.elapsed() >= REFRESH_CACHE) {
            self.read = Some(Instant::now());
            let hz = read(frame);
            if hz != self.hz {
                self.hz = hz;
                self.unsynced = false;
                self.aligned = false;
                self.gaps.clear();
                self.anim = None;
            }
        }
        Pace::of(fps, if self.unsynced { None } else { self.hz })
    }

    /// How long to sleep at the end of the frame for a limit of `fps`,
    /// `spent` after the last frame's own code ended.
    #[allow(dead_code)]
    pub fn wait(&mut self, frame: &eframe::Frame, fps: u32, spent: Duration) -> Duration {
        let pace = self.pace_for(frame, fps);
        let wait = pace.wait(self.began.elapsed(), spent);
        self.slept = matches!(pace, Pace::Vblanks { .. }).then_some(pace);
        wait
    }

    /// Arms pacing for the *next* frame at the end of `Window::ui()`, so this
    /// frame proceeds straight into tessellation, GL draw, and `swap_buffers`
    /// with zero mid-frame sleep.
    pub fn arm(&mut self, frame: &eframe::Frame, fps: u32) {
        self.pending = Some(self.pace_for(frame, fps));
    }

    /// Consumes the armed pace at the start of the next frame (immediately
    /// after the previous frame's `swap_buffers`, before `anim_time` is
    /// sampled) and returns how long to wait with a high-resolution timer.
    pub fn take_wait(&mut self) -> Duration {
        let Some(pace) = self.pending.take() else {
            self.slept = None;
            self.aligned = false;
            return Duration::ZERO;
        };
        self.wait_for_pace(pace, self.began.elapsed())
    }

    fn wait_for_pace(&mut self, pace: Pace, elapsed: Duration) -> Duration {
        match pace {
            Pace::Free => {
                self.slept = None;
                self.aligned = false;
                Duration::ZERO
            }
            Pace::Every(budget) => {
                self.slept = None;
                self.aligned = false;
                budget.saturating_sub(elapsed)
            }
            Pace::Vblanks { n, period } => {
                let target = period * n;
                if elapsed >= target {
                    self.slept = None;
                    self.aligned = false;
                    Duration::ZERO
                } else {
                    let wait = if self.aligned {
                        target.saturating_sub(elapsed)
                    } else {
                        // First continuous frame after idle: we just returned
                        // from `swap_buffers` at vblank V_k; sleep past the
                        // next (n - 1) vblanks + a quarter period so we wake
                        // cleanly on the grid with full headroom before V_{k+n}.
                        period * (n - 1) + period / 4
                    };
                    self.slept = Some(pace);
                    self.aligned = !wait.is_zero();
                    wait
                }
            }
        }
    }

    /// The frame did not sleep after all (nothing asked for another).
    pub fn idle(&mut self) {
        self.slept = None;
        self.pending = None;
        self.aligned = false;
    }

    /// The time the animations of a frame starting at `wall` (seconds on
    /// the app's clock) read: on the display's vsync grid ([`snap`]) while
    /// its refresh rate is known and the swap waits for the vblank; the
    /// wall clock otherwise, and again after a rest or a change of display.
    pub fn anim_time(&mut self, wall: f64) -> f64 {
        let period = match self.hz {
            Some(hz) if !self.unsynced && (20.0..=1000.0).contains(&hz) => 1.0 / hz,
            _ => {
                self.anim = None;
                self.just_woke = false;
                return wall;
            }
        };
        let t = match self.anim {
            None => {
                self.just_woke = true;
                wall
            }
            Some(last) => {
                let gap = wall - last;
                if !gap.is_finite() || gap > SNAP_GAP_S {
                    self.just_woke = true;
                    wall.max(last)
                } else if std::mem::take(&mut self.just_woke) && gap > 0.0 && gap < 0.5 * period {
                    // Frame 0 woke mid-vblank right before swap; Frame 1 now sits
                    // on the real post-swap vblank phase. Anchor to `wall` so
                    // Frame 1 never freezes at dt = 0 or stays phase-shifted.
                    wall
                } else {
                    snap(last, wall, period)
                }
            }
        };
        self.anim = Some(t);
        t
    }

    /// The next frame's animation time starts from the wall clock again.
    pub fn resync(&mut self) {
        self.anim = None;
        self.just_woke = false;
    }

    /// Expected frame duration (seconds) for the display's known refresh rate,
    /// used to keep egui's post-idle `predicted_dt` accurate on 120/144/240 Hz
    /// monitors instead of falling back to 1/60 s.
    pub fn predicted_dt(&self) -> Option<f32> {
        self.hz
            .filter(|hz| (20.0..=1000.0).contains(hz))
            .map(|hz| (1.0 / hz) as f32)
    }

    /// The monitor's refresh rate as last queried, if valid.
    pub fn refresh_hz(&self) -> Option<f64> {
        self.hz.filter(|hz| (20.0..=1000.0).contains(hz))
    }

    /// Whether the swap was detected not to wait for vblanks.
    pub fn is_unsynced(&self) -> bool {
        self.unsynced
    }
}

/// The refresh rate of the window's monitor (X11 and Wayland report it
/// too).
#[cfg(any(windows, target_os = "linux"))]
fn read(frame: &eframe::Frame) -> Option<f64> {
    let mhz = frame.winit_window()?.current_monitor()?.refresh_rate_millihertz()?;
    Some(f64::from(mhz) / 1000.0)
}

#[cfg(not(any(windows, target_os = "linux")))]
fn read(_: &eframe::Frame) -> Option<f64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(ms: f64) -> Duration {
        Duration::from_secs_f64(ms / 1000.0)
    }

    #[test]
    fn a_limit_below_the_refresh_is_a_whole_number_of_vblanks() {
        let period = Duration::from_secs_f64(1.0 / 144.0);
        // 60 on 144 Hz: every other vblank (72 fps), not 2 and 3 in turn.
        assert_eq!(Pace::of(60, Some(144.0)), Pace::Vblanks { n: 2, period });
        assert_eq!(Pace::of(50, Some(144.0)), Pace::Vblanks { n: 3, period });
        assert_eq!(Pace::of(30, Some(60.0)), Pace::Vblanks { n: 2, period: Duration::from_secs_f64(1.0 / 60.0) });
        // At or near the refresh, and above it: vsync alone.
        assert_eq!(Pace::of(142, Some(144.0)), Pace::Free);
        assert_eq!(Pace::of(142, Some(75.0)), Pace::Free);
        assert_eq!(Pace::of(60, Some(75.0)), Pace::Free);
        // Unknown: the fixed budget as before.
        assert_eq!(Pace::of(60, None), Pace::Every(Duration::from_secs_f64(1.0 / 60.0)));
        assert_eq!(Pace::of(60, Some(0.0)), Pace::Every(Duration::from_secs_f64(1.0 / 60.0)));
    }

    #[test]
    fn frames_a_vblank_apart_move_by_whole_periods() {
        let t = 1.0 / 75.0;
        // Late or early starts within the reach land on the grid.
        let a = snap(10.0, 10.0 + t + 0.003, t);
        assert!((a - (10.0 + t)).abs() < 1e-9, "{a}");
        let b = snap(a, a + t - 0.004, t);
        assert!((b - (a + t)).abs() < 1e-9, "{b}");
        // A missed vblank: two periods.
        let c = snap(b, b + 2.0 * t + 0.002, t);
        assert!((c - (b + 2.0 * t)).abs() < 1e-9, "{c}");
        // Halfway between two vblanks: the wall clock.
        let d = snap(c, c + 1.5 * t, t);
        assert!((d - (c + 1.5 * t)).abs() < 1e-9, "{d}");
        // A frame in the same vblank does not move time back.
        assert!((snap(d, d + 0.1 * t, t) - d).abs() < 1e-9);
        // A rest: the wall clock; time never runs backwards.
        assert_eq!(snap(d, d + 1.0, t), d + 1.0);
        assert_eq!(snap(d, d - 0.5, t), d);
        assert_eq!(snap(d, d + t, 0.0), d + t);
    }

    #[test]
    fn the_clock_snaps_only_with_a_known_synced_refresh() {
        let mut p = Pacer::default();
        // Unknown refresh: the wall clock.
        assert_eq!(p.anim_time(1.0), 1.0);
        assert_eq!(p.anim_time(1.0137), 1.0137);
        p.hz = Some(75.0);
        let t = 1.0 / 75.0;
        assert_eq!(p.anim_time(2.0), 2.0);
        let a = p.anim_time(2.0 + t + 0.002);
        assert!((a - (2.0 + t)).abs() < 1e-9);
        // The swap does not wait for the vblank: the wall clock again.
        p.unsynced = true;
        assert_eq!(p.anim_time(2.05), 2.05);
        p.unsynced = false;
        assert_eq!(p.anim_time(2.0601), 2.0601, "starts anew after unsynced");
        p.resync();
        assert_eq!(p.anim_time(2.0723), 2.0723);
    }

    #[test]
    fn the_sleep_ends_just_past_the_vblank_before_the_one_to_show_on() {
        let p = Pace::of(60, Some(144.0));
        // 2 ms into the frame: until 6.94 + 1.74 ms.
        let w = p.wait(ms(2.0), ms(1.0));
        assert!((w.as_secs_f64() * 1000.0 - (6.944 + 1.736 - 2.0)).abs() < 0.01, "{w:?}");
        // A frame that took longer than that does not sleep.
        assert_eq!(p.wait(ms(12.0), ms(12.0)), Duration::ZERO);
        assert_eq!(Pace::Free.wait(ms(1.0), ms(1.0)), Duration::ZERO);
        assert_eq!(Pace::of(60, None).wait(ms(9.0), ms(10.0)), ms(1000.0 / 60.0) - ms(10.0));
    }

    #[test]
    fn post_idle_wake_anchors_frame_one_to_vblank_without_freezing() {
        let mut p = Pacer::default();
        p.hz = Some(144.0);
        let period = 1.0 / 144.0;
        // Frame 0 wakes mid-vblank after an idle rest.
        assert_eq!(p.anim_time(10.0), 10.0);
        // Frame 1 arrives 0.2 periods later right after swap: advances to `wall`
        // instead of snapping back to 10.0 (dt == 0 freeze).
        let f1 = p.anim_time(10.0 + 0.2 * period);
        assert!((f1 - (10.0 + 0.2 * period)).abs() < 1e-9, "got {f1}");
        // Frame 2 arrives 1 full period after Frame 1 and snaps onto the grid.
        let f2 = p.anim_time(f1 + period + 0.0005);
        assert!((f2 - (f1 + period)).abs() < 1e-9, "got {f2}");
    }

    #[test]
    fn pre_frame_vblank_wait_skips_sleep_after_idle_and_paces_steady_frames() {
        let mut p = Pacer::default();
        let pace = Pace::of(60, Some(144.0));
        // Delayed repaint (e.g. 33 ms) already exceeds 2 * period (13.89 ms): zero sleep.
        assert_eq!(p.wait_for_pace(pace, ms(33.0)), Duration::ZERO);
        // First continuous frame after swap: sleeps 1.25 * period (~8.68 ms).
        let w1 = p.wait_for_pace(pace, ms(5.0));
        assert!((w1.as_secs_f64() * 1000.0 - 8.68).abs() < 0.05, "{w1:?}");
        // Subsequent aligned frame: sleeps remaining time to exact 2 * period.
        let w2 = p.wait_for_pace(pace, ms(5.2));
        assert!((w2.as_secs_f64() * 1000.0 - (13.889 - 5.2)).abs() < 0.05, "{w2:?}");
    }
}
