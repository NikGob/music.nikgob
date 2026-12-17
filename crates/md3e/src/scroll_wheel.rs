//! Smooth, velocity-continuous desktop mouse-wheel scrolling.
//!
//! Replaces egui's stiff first-order 100 ms decay (which dumps ~32% of a notch
//! on frame 1 at 60 Hz, lacks flick acceleration, ignores `reduced_motion`,
//! and leaks leftover delta across clicks and route changes) with a critically
//! damped target-glide spring while keeping raw `Event::MouseWheel` events and
//! precision touchpad (`MouseWheelUnit::Point` / fractional) input intact.

use egui::{Context, Event, Id, MouseWheelUnit, Vec2, vec2};
use nikgob_motion::Spring;

/// Standard logical scroll distance per discrete mouse wheel detent (`LineDelta = ±1.0`).
pub const NOTCH_DP: f32 = 115.0;
/// Stiffness bounds for critically damped glide spring:
/// `smoothness = 0.0` → crisp ~150 ms settle; `0.5` → balanced ~202 stiffness;
/// `1.0` → velvety ~360 ms glide.
const STIFFNESS_CRISP: f32 = 480.0;
const STIFFNESS_SILKY: f32 = 85.0;
/// Consecutive same-direction notches arriving within this window build gentle flick speed.
const FLICK_WINDOW_S: f64 = 0.14;
/// Maximum consecutive flick boost multiplier.
const FLICK_MAX_BOOST: f32 = 1.38;
/// Position residual below which an axis snaps cleanly to rest.
const SETTLE_POS: f32 = 0.25;
/// Velocity residual (dp/s) below which an axis snaps cleanly to rest.
const SETTLE_VEL: f32 = 8.0;

/// User-configurable parameters for desktop mouse-wheel scrolling.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollTuning {
    /// Whether discrete mouse-wheel notches glide with a spring (`false` = instant steps).
    pub smooth: bool,
    /// Spring softness in `0.0..=1.0` (`0.0` crisp, `0.2` default, `1.0` velvety).
    pub smoothness: f32,
    /// Step multiplier in `0.5..=2.0` (`1.0` = `NOTCH_DP`).
    pub speed: f32,
    /// Whether rapid consecutive notches in one direction accelerate travel.
    pub flick: bool,
}

impl Default for ScrollTuning {
    fn default() -> Self {
        Self { smooth: true, smoothness: 0.2, speed: 1.0, flick: true }
    }
}

impl ScrollTuning {
    pub fn from_prefs(p: &nikgob_view::Prefs) -> Self {
        let smoothness = if p.scroll_smoothness.is_finite() { p.scroll_smoothness.clamp(0.0, 1.0) } else { 0.2 };
        let speed = if p.scroll_speed.is_finite() { p.scroll_speed.clamp(0.5, 2.0) } else { 1.0 };
        Self { smooth: p.smooth_scroll, smoothness, speed, flick: p.scroll_flick }
    }

    pub fn spring(self) -> Spring {
        let s = self.smoothness.clamp(0.0, 1.0);
        let stiffness = STIFFNESS_CRISP * (STIFFNESS_SILKY / STIFFNESS_CRISP).powf(s);
        Spring::new(1.0, stiffness)
    }

    pub fn notch_dp(self) -> f32 {
        NOTCH_DP * self.speed.clamp(0.5, 2.0)
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Axis {
    pos: f32,
    vel: f32,
    target: f32,
    last_notch_t: f64,
    last_dir: f32,
    streak: u8,
}

impl Axis {
    fn active(&self) -> bool {
        (self.target - self.pos).abs() > SETTLE_POS || self.vel.abs() > SETTLE_VEL
    }

    fn clear(&mut self) {
        self.pos = 0.0;
        self.vel = 0.0;
        self.target = 0.0;
        self.streak = 0;
        self.last_dir = 0.0;
    }

    fn push_notch(&mut self, delta_dp: f32, now: f64, allow_boost: bool) {
        if delta_dp == 0.0 || !delta_dp.is_finite() {
            return;
        }
        let dir = delta_dp.signum();
        let rem = self.target - self.pos;
        // Crisp direction reversal: drop opposite target travel and damp residual velocity.
        if (rem != 0.0 && rem.signum() != dir) || (self.vel != 0.0 && self.vel.signum() != dir) {
            self.target = self.pos;
            self.vel *= 0.25;
            self.streak = 0;
        }
        let boost = if allow_boost && self.last_dir == dir && (now - self.last_notch_t) <= FLICK_WINDOW_S {
            self.streak = self.streak.saturating_add(1).min(4);
            (1.0 + 0.10 * f32::from(self.streak)).min(FLICK_MAX_BOOST)
        } else {
            self.streak = 0;
            1.0
        };
        self.last_dir = dir;
        self.last_notch_t = now;
        self.target += delta_dp * boost;
    }

    fn step(&mut self, dt: f32, spring: Spring) -> f32 {
        if !self.active() {
            self.clear();
            return 0.0;
        }
        let eff_spring = if self.streak > 0 {
            Spring::new(
                spring.damping_ratio,
                spring.stiffness / (1.0 + 0.10 * f32::from(self.streak)),
            )
        } else {
            spring
        };
        let rel = self.pos - self.target;
        let (next_rel, next_vel) = eff_spring.solve(rel, self.vel, dt);
        let next_pos = self.target + next_rel;
        let delta = next_pos - self.pos;
        self.pos = next_pos;
        self.vel = next_vel;
        if !self.active() {
            // Deliver the tiny final sub-pixel remainder cleanly and rest.
            let final_delta = delta + (self.target - self.pos);
            self.clear();
            final_delta
        } else {
            delta
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct WheelGlide {
    enabled: bool,
    tuning: ScrollTuning,
    was_focused: bool,
    x: Axis,
    y: Axis,
    /// Delta injected into `smooth_scroll_delta` on the current pass (used for exact handoffs).
    injected: Vec2,
    /// Unsmoothed `Line` delta observed on the current frame (before spring).
    raw_line: Vec2,
    /// Frame number we last stepped on (prevents double-stepping across layout passes).
    last_frame: Option<u64>,
    /// Input timestamp we last observed (for true elapsed `dt` instead of `stable_dt`).
    last_time: Option<f64>,
    /// Pending programmatic impulses (keyboard PageUp/PageDown/Home/End, shelf chevrons).
    pending_impulse: Vec2,
}

impl Default for WheelGlide {
    fn default() -> Self {
        Self {
            enabled: false,
            tuning: ScrollTuning::default(),
            was_focused: true,
            x: Axis::default(),
            y: Axis::default(),
            injected: Vec2::ZERO,
            raw_line: Vec2::ZERO,
            last_frame: None,
            last_time: None,
            pending_impulse: Vec2::ZERO,
        }
    }
}

fn key() -> Id {
    Id::new("md3e-desktop-wheel")
}

/// Neutralizes egui's built-in `Line` wheel smoothing so [`begin_frame`] is the
/// sole smoothing layer for mouse wheel notches, while preserving `Point`
/// touchpad deltas and raw `Event::MouseWheel` events for every widget.
pub fn configure(ctx: &Context) {
    ctx.options_mut(|o| {
        if o.input_options.line_scroll_speed != 0.0 {
            o.input_options.line_scroll_speed = 0.0;
        }
    });
    ctx.data_mut(|d| {
        let st = d.get_temp_mut_or_default::<WheelGlide>(key());
        st.enabled = true;
    });
}

/// Disables the desktop wheel glide (used in compact/phone shell where
/// `fastframe-scroll`'s native `line_scroll_speed` drives wheel scrolling).
pub fn disable(ctx: &Context) {
    ctx.data_mut(|d| {
        if let Some(mut st) = d.get_temp::<WheelGlide>(key()) {
            st.enabled = false;
            st.x.clear();
            st.y.clear();
            st.injected = Vec2::ZERO;
            st.raw_line = Vec2::ZERO;
            st.last_frame = None;
            st.last_time = None;
            st.pending_impulse = Vec2::ZERO;
            d.insert_temp(key(), st);
        }
    });
}

/// Returns true when the desktop wheel glide engine is configured for `ctx`.
pub fn is_enabled(ctx: &Context) -> bool {
    ctx.data(|d| d.get_temp::<WheelGlide>(key())).is_some_and(|s| s.enabled)
}

/// Applies user scroll tuning preferences. Disabling smooth scrolling cancels
/// any active spring glide immediately.
pub fn set_tuning(ctx: &Context, tuning: ScrollTuning) {
    ctx.data_mut(|d| {
        let st = d.get_temp_mut_or_default::<WheelGlide>(key());
        st.tuning = tuning;
        if !tuning.smooth {
            st.x.clear();
            st.y.clear();
        }
    });
}

/// Returns true when smooth spring gliding is both configured and enabled by prefs.
pub fn is_smooth_enabled(ctx: &Context) -> bool {
    ctx.data(|d| d.get_temp::<WheelGlide>(key())).is_some_and(|s| s.enabled && s.tuning.smooth)
}

/// Returns true while the desktop wheel spring is actively gliding.
pub fn is_gliding(ctx: &Context) -> bool {
    ctx.data(|d| d.get_temp::<WheelGlide>(key()))
        .is_some_and(|s| s.x.active() || s.y.active() || s.injected.length_sq() > 0.04)
}

/// Cancels any active wheel glide on both axes immediately (navigation, click, modal).
pub fn cancel(ctx: &Context) {
    ctx.data_mut(|d| {
        if let Some(mut st) = d.get_temp::<WheelGlide>(key()) {
            st.x.clear();
            st.y.clear();
            st.pending_impulse = Vec2::ZERO;
            d.insert_temp(key(), st);
        }
    });
}

/// Claims all scroll axes for a custom consumer (volume bar, speed popup):
/// clears both `smooth_scroll_delta` and any active glide spring.
pub fn claim_all(ctx: &Context) {
    cancel(ctx);
    ctx.input_mut(|i| i.smooth_scroll_delta = Vec2::ZERO);
}

/// Claims horizontal scroll for a custom consumer (Home horizontal shelf).
pub fn claim_x(ctx: &Context) {
    ctx.data_mut(|d| {
        if let Some(mut st) = d.get_temp::<WheelGlide>(key()) {
            st.x.clear();
            st.injected.x = 0.0;
            st.pending_impulse.x = 0.0;
            d.insert_temp(key(), st);
        }
    });
    ctx.input_mut(|i| i.smooth_scroll_delta.x = 0.0);
}

/// Claims vertical scroll for a custom consumer that handles raw wheel events
/// itself (Shift+wheel shelf): clears both `smooth_scroll_delta.y` and spring.
pub fn claim_y(ctx: &Context) {
    ctx.data_mut(|d| {
        if let Some(mut st) = d.get_temp::<WheelGlide>(key()) {
            st.y.clear();
            st.injected.y = 0.0;
            st.pending_impulse.y = 0.0;
            d.insert_temp(key(), st);
        }
    });
    ctx.input_mut(|i| i.smooth_scroll_delta.y = 0.0);
}

/// Consumes this frame's vertical `smooth_scroll_delta.y` for a widget that
/// rides the glide spring across frames (Settings live-stage Home preview),
/// without cancelling the remaining spring travel.
pub fn consume_y(ctx: &Context) {
    ctx.data_mut(|d| {
        if let Some(mut st) = d.get_temp::<WheelGlide>(key()) {
            st.injected.y = 0.0;
            d.insert_temp(key(), st);
        }
    });
    ctx.input_mut(|i| i.smooth_scroll_delta.y = 0.0);
}

/// Hands off vertical mouse-wheel input directly to a consumer that already runs
/// its own spring (synchronized lyrics `HAND` spring), avoiding double-smoothing.
///
/// Removes whatever `DesktopWheel` injected into `smooth_scroll_delta.y` this
/// frame, cancels `DesktopWheel`'s Y spring, and returns the exact raw
/// unsmoothed `Line`/`Page` vertical delta (in dp) for this frame. Any `Point`
/// touchpad delta or keyboard impulse remaining in `smooth_scroll_delta.y` is
/// left intact for the caller to consume.
pub fn take_y_for_spring(ctx: &Context) -> f32 {
    let (injected_y, raw_y) = ctx.data_mut(|d| {
        let Some(mut st) = d.get_temp::<WheelGlide>(key()) else {
            return (0.0, 0.0);
        };
        if !st.enabled {
            return (0.0, 0.0);
        }
        let inj = std::mem::take(&mut st.injected.y);
        let raw = std::mem::take(&mut st.raw_line.y);
        st.y.clear();
        d.insert_temp(key(), st);
        (inj, raw)
    });
    if injected_y != 0.0 {
        ctx.input_mut(|i| i.smooth_scroll_delta.y -= injected_y);
    }
    raw_y
}

/// Queues a smooth programmatic vertical scroll impulse (dp; negative scrolls down)
/// onto the glide spring (or immediate 1-frame step under `reduced_motion`).
pub fn impulse_y(ctx: &Context, delta_dp: f32) {
    if delta_dp == 0.0 || !delta_dp.is_finite() {
        return;
    }
    if crate::Theme::get(ctx).reduced_motion || !is_smooth_enabled(ctx) {
        ctx.input_mut(|i| i.smooth_scroll_delta.y += delta_dp);
        ctx.request_repaint();
        return;
    }
    ctx.data_mut(|d| {
        let st = d.get_temp_mut_or_default::<WheelGlide>(key());
        st.pending_impulse.y += delta_dp;
    });
    ctx.request_repaint();
}

/// Queues a smooth programmatic horizontal scroll impulse (dp; negative scrolls right).
pub fn impulse_x(ctx: &Context, delta_dp: f32) {
    if delta_dp == 0.0 || !delta_dp.is_finite() {
        return;
    }
    if crate::Theme::get(ctx).reduced_motion || !is_smooth_enabled(ctx) {
        ctx.input_mut(|i| i.smooth_scroll_delta.x += delta_dp);
        ctx.request_repaint();
        return;
    }
    ctx.data_mut(|d| {
        let st = d.get_temp_mut_or_default::<WheelGlide>(key());
        st.pending_impulse.x += delta_dp;
    });
    ctx.request_repaint();
}

/// Classifies a `MouseWheelUnit::Line` component as a discrete notched mouse
/// click (near-integer non-zero delta, matching `home/row.rs`) versus a fine
/// fractional delta from a Windows Precision Touchpad or free-spin wheel.
fn is_discrete_line(v: f32) -> bool {
    let rounded = v.round();
    rounded != 0.0 && (v - rounded).abs() < 1e-3
}

/// Steps the desktop wheel glide once per frame. Call near the start of the
/// desktop UI frame right after `chrome.wheel(...)` (passing `consumed = true`
/// when chrome already took the wheel for volume).
pub fn begin_frame(ctx: &Context, chrome_consumed: bool) {
    if !is_enabled(ctx) || crate::is_phone(ctx) {
        return;
    }
    // Never double-advance on secondary egui layout passes.
    if ctx.current_pass_index() > 0 {
        let inj = ctx.data(|d| d.get_temp::<WheelGlide>(key())).map_or(Vec2::ZERO, |s| s.injected);
        if inj != Vec2::ZERO {
            ctx.input_mut(|i| i.smooth_scroll_delta += inj);
        }
        return;
    }

    let frame_nr = ctx.cumulative_frame_nr();
    let reduced = crate::Theme::get(ctx).reduced_motion;
    let (now, focused, pressed, events) = ctx.input(|i| {
        let focused = i.viewport().focused != Some(false);
        let pressed = i.pointer.any_pressed();
        let wheels: Vec<(MouseWheelUnit, Vec2, egui::Modifiers)> = i
            .raw
            .events
            .iter()
            .filter_map(|e| match *e {
                Event::MouseWheel { unit, delta, modifiers, .. } => Some((unit, delta, modifiers)),
                _ => None,
            })
            .collect();
        (i.time, focused, pressed, wheels)
    });

    let mut direct = Vec2::ZERO;
    let mut raw_line = Vec2::ZERO;
    let mut spring_step = Vec2::ZERO;
    let mut keep_running = false;

    ctx.data_mut(|d| {
        let st = d.get_temp_mut_or_default::<WheelGlide>(key());
        if st.last_frame == Some(frame_nr) {
            return;
        }
        st.last_frame = Some(frame_nr);
        let was_idle = !st.x.active() && !st.y.active();
        let raw_dt = st.last_time.map_or(0.0, |prev| (now - prev).max(0.0));
        st.last_time = Some(now);
        // True elapsed frame delta: skip stepping when `dt <= 0` (e.g. snapped
        // redraws at the same timestamp) and cap idle-wakeup onset to one 60 Hz
        // step so the first notch after an idle pause never lurches forward.
        let dt = if was_idle {
            raw_dt.min(1.0 / 60.0) as f32
        } else {
            raw_dt.min(0.05) as f32
        };
        st.injected = Vec2::ZERO;
        st.raw_line = Vec2::ZERO;

        // Cancel residual inertia on focus-loss transition, while still letting
        // Windows hover-scroll inactive windows cleanly on subsequent wheel events.
        if st.was_focused && !focused {
            st.x.clear();
            st.y.clear();
            st.pending_impulse = Vec2::ZERO;
        }
        st.was_focused = focused;

        if pressed || chrome_consumed {
            st.x.clear();
            st.y.clear();
            st.pending_impulse = Vec2::ZERO;
            return;
        }

        let tuning = st.tuning;
        let instant = reduced || !tuning.smooth;
        let notch_dp = tuning.notch_dp();
        let spring = tuning.spring();
        let allow_flick = tuning.flick;

        // Apply any queued keyboard/button smooth scroll impulses (no flick boost).
        let imp = std::mem::take(&mut st.pending_impulse);
        if imp.x != 0.0 {
            if instant {
                direct.x += imp.x;
            } else {
                st.x.push_notch(imp.x, now, false);
            }
        }
        if imp.y != 0.0 {
            if instant {
                direct.y += imp.y;
            } else {
                st.y.push_notch(imp.y, now, false);
            }
        }

        for (unit, mut delta, modifiers) in events {
            // Ctrl/Cmd + wheel is reserved for zoom; never scroll.
            if modifiers.ctrl || modifiers.command {
                continue;
            }
            if modifiers.shift && unit != MouseWheelUnit::Point {
                delta = vec2(delta.y, delta.x);
            }
            match unit {
                MouseWheelUnit::Point | MouseWheelUnit::Page => {
                    // Native precision touchpad / pixel / page scroll (already handled
                    // by egui independently of `line_scroll_speed`): clear residual
                    // notch glide on that axis so native input takes over cleanly.
                    if delta.x != 0.0 {
                        st.x.clear();
                    }
                    if delta.y != 0.0 {
                        st.y.clear();
                    }
                }
                MouseWheelUnit::Line => {
                    if delta.x != 0.0 {
                        let dp = delta.x * notch_dp;
                        raw_line.x += dp;
                        if instant || !is_discrete_line(delta.x) {
                            // Flush any pending spring remainder so fractional
                            // touchpad packets never drop scroll distance.
                            if st.x.active() {
                                direct.x += st.x.target - st.x.pos;
                            }
                            st.x.clear();
                            direct.x += dp;
                        } else {
                            st.x.push_notch(dp, now, allow_flick);
                        }
                    }
                    if delta.y != 0.0 {
                        let dp = delta.y * notch_dp;
                        raw_line.y += dp;
                        if instant || !is_discrete_line(delta.y) {
                            if st.y.active() {
                                direct.y += st.y.target - st.y.pos;
                            }
                            st.y.clear();
                            direct.y += dp;
                        } else {
                            st.y.push_notch(dp, now, allow_flick);
                        }
                    }
                }
            }
        }

        spring_step = if dt > 0.0 {
            vec2(st.x.step(dt, spring), st.y.step(dt, spring))
        } else {
            Vec2::ZERO
        };
        st.injected = direct + spring_step;
        st.raw_line = raw_line;
        keep_running = st.x.active() || st.y.active();
    });

    let total = direct + spring_step;
    if total != Vec2::ZERO {
        ctx.input_mut(|i| i.smooth_scroll_delta += total);
        crate::report_scroll_delta(ctx, total.x.abs().max(total.y.abs()));
    }
    if keep_running || total != Vec2::ZERO {
        ctx.request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Modifiers, PointerButton, Pos2, RawInput, TouchPhase};

    fn wheel_line(dy: f32) -> Event {
        Event::MouseWheel {
            unit: MouseWheelUnit::Line,
            delta: vec2(0.0, dy),
            phase: TouchPhase::Move,
            modifiers: Modifiers::NONE,
        }
    }

    fn run_step(ctx: &Context, time: f64, events: Vec<Event>, chrome_consumed: bool) -> Vec2 {
        let mut delta = Vec2::ZERO;
        let mut out = ctx.run_ui(
            RawInput {
                time: Some(time),
                predicted_dt: 1.0 / 60.0,
                events,
                ..Default::default()
            },
            |ui| {
                configure(ui.ctx());
                begin_frame(ui.ctx(), chrome_consumed);
                delta = ui.ctx().input(|i| i.smooth_scroll_delta);
            },
        );
        out.textures_delta.clear();
        delta
    }

    #[test]
    fn single_notch_glides_with_smooth_onset_zero_overshoot_and_exact_total() {
        let ctx = Context::default();
        run_step(&ctx, 0.0, Vec::new(), false);
        let mut total = 0.0_f32;
        let mut first = 0.0_f32;
        for f in 1..=60 {
            let ev = if f == 1 { vec![wheel_line(-1.0)] } else { Vec::new() };
            let d = run_step(&ctx, f as f64 / 60.0, ev, false);
            if f == 1 {
                first = d.y;
            }
            assert!(d.y <= 1e-3, "frame {f}: must never overshoot opposite direction: {}", d.y);
            total += d.y;
        }
        // Smooth S-curve onset: frame 1 is far gentler than egui's 38dp kick.
        assert!(first.abs() < 12.0, "frame 1 should ease in smoothly, got {first}");
        assert!((total + NOTCH_DP).abs() < 0.5, "total distance {total} should match -{NOTCH_DP}");
        assert!(!is_gliding(&ctx), "glide should settle cleanly");
    }

    #[test]
    fn rapid_same_direction_notches_boost_travel_and_reversal_stops_instantly() {
        let ctx = Context::default();
        run_step(&ctx, 0.0, Vec::new(), false);
        let mut total_down = 0.0_f32;
        // Three rapid notches 50 ms apart.
        for f in 1..=60 {
            let ev = match f {
                1 | 4 | 7 => vec![wheel_line(-1.0)],
                _ => Vec::new(),
            };
            total_down += run_step(&ctx, f as f64 / 60.0, ev, false).y;
        }
        assert!(
            total_down.abs() > NOTCH_DP * 3.2,
            "rapid flick should accelerate past linear 3x: {total_down}"
        );

        // Start gliding down, then immediately reverse direction on frame 3.
        let ctx2 = Context::default();
        run_step(&ctx2, 0.0, Vec::new(), false);
        run_step(&ctx2, 1.0 / 60.0, vec![wheel_line(-1.0)], false);
        run_step(&ctx2, 2.0 / 60.0, Vec::new(), false);
        let rev = run_step(&ctx2, 3.0 / 60.0, vec![wheel_line(1.0)], false);
        assert!(rev.y > 0.0, "opposite notch must reverse immediately, got {}", rev.y);
    }

    #[test]
    fn pointer_press_cancels_active_glide_and_reduced_motion_steps_immediately() {
        let ctx = Context::default();
        run_step(&ctx, 0.0, Vec::new(), false);
        run_step(&ctx, 1.0 / 60.0, vec![wheel_line(-1.0)], false);
        assert!(is_gliding(&ctx));
        let pressed = vec![Event::PointerButton {
            pos: Pos2::new(100.0, 100.0),
            button: PointerButton::Primary,
            pressed: true,
            modifiers: Modifiers::NONE,
        }];
        let after = run_step(&ctx, 2.0 / 60.0, pressed, false);
        assert_eq!(after.y, 0.0);
        assert!(!is_gliding(&ctx));

        // Reduced motion applies full notch in 1 frame with zero spring tail.
        let ctx_rm = Context::default();
        let mut theme = crate::Theme::default();
        theme.reduced_motion = true;
        theme.install(&ctx_rm);
        run_step(&ctx_rm, 0.0, Vec::new(), false);
        let d1 = run_step(&ctx_rm, 1.0 / 60.0, vec![wheel_line(-1.0)], false);
        let d2 = run_step(&ctx_rm, 2.0 / 60.0, Vec::new(), false);
        assert!((d1.y + NOTCH_DP).abs() < 0.01, "reduced motion must jump immediately: {}", d1.y);
        assert_eq!(d2.y, 0.0, "reduced motion must leave zero tail");
    }

    #[test]
    fn spring_handoff_delivers_unsmoothed_notch_without_double_smoothing() {
        let ctx = Context::default();
        run_step(&ctx, 0.0, Vec::new(), false);
        let mut raw = 0.0;
        let mut remaining = 0.0;
        let mut out = ctx.run_ui(
            RawInput {
                time: Some(1.0 / 60.0),
                predicted_dt: 1.0 / 60.0,
                events: vec![wheel_line(-1.0)],
                ..Default::default()
            },
            |ui| {
                configure(ui.ctx());
                begin_frame(ui.ctx(), false);
                raw = take_y_for_spring(ui.ctx());
                remaining = ui.ctx().input(|i| i.smooth_scroll_delta.y);
            },
        );
        out.textures_delta.clear();
        assert!((raw + NOTCH_DP).abs() < 0.01, "expected raw notch -{NOTCH_DP}, got {raw}");
        assert!(remaining.abs() < 1e-4, "spring delta must be removed from smooth_scroll_delta: {remaining}");
        assert!(!is_gliding(&ctx), "handoff must cancel DesktopWheel spring");
    }

    #[test]
    fn unfocused_window_still_scrolls_and_consume_y_preserves_full_glide() {
        let ctx = Context::default();
        let run_unfocused = |time: f64, events: Vec<Event>, do_consume: bool| -> f32 {
            let mut dy = 0.0;
            let mut out = ctx.run_ui(
                RawInput {
                    time: Some(time),
                    predicted_dt: 1.0 / 60.0,
                    viewport_id: egui::ViewportId::ROOT,
                    viewports: [(
                        egui::ViewportId::ROOT,
                        egui::ViewportInfo { focused: Some(false), ..Default::default() },
                    )]
                    .into_iter()
                    .collect(),
                    events,
                    ..Default::default()
                },
                |ui| {
                    configure(ui.ctx());
                    begin_frame(ui.ctx(), false);
                    dy = ui.ctx().input(|i| i.smooth_scroll_delta.y);
                    if do_consume {
                        consume_y(ui.ctx());
                    }
                },
            );
            out.textures_delta.clear();
            dy
        };
        run_unfocused(0.0, Vec::new(), false);
        let mut total = 0.0;
        for f in 1..=60 {
            let ev = if f == 1 { vec![wheel_line(-1.0)] } else { Vec::new() };
            total += run_unfocused(f as f64 / 60.0, ev, true);
        }
        assert!((total + NOTCH_DP).abs() < 0.5, "unfocused + consume_y must deliver full -{NOTCH_DP}, got {total}");
    }

    #[test]
    fn fractional_high_res_line_deltas_pass_through_without_losing_distance() {
        let ctx = Context::default();
        run_step(&ctx, 0.0, Vec::new(), false);
        // Simulate fast Precision Touchpad fractional LineDeltas (> 1.0 and < 1.0).
        let d1 = run_step(&ctx, 1.0 / 60.0, vec![wheel_line(-1.35)], false);
        let d2 = run_step(&ctx, 2.0 / 60.0, vec![wheel_line(-0.45)], false);
        assert!((d1.y + 1.35 * NOTCH_DP).abs() < 0.05, "1.35 fractional line must pass through 1:1: {}", d1.y);
        assert!((d2.y + 0.45 * NOTCH_DP).abs() < 0.05, "0.45 fractional line must pass through 1:1: {}", d2.y);
        let d3 = run_step(&ctx, 3.0 / 60.0, Vec::new(), false);
        assert_eq!(d3.y, 0.0, "fractional touchpad swipe must leave zero tail on next frame");
        assert!(!is_gliding(&ctx), "fractional touchpad swipe must not leave spring lag");
    }

    #[test]
    fn tuning_disables_glide_scales_speed_and_controls_flick_and_softness() {
        // 1. Turning smooth off steps immediately with scaled speed and zero tail.
        let ctx = Context::default();
        set_tuning(&ctx, ScrollTuning { smooth: false, smoothness: 0.5, speed: 1.5, flick: true });
        run_step(&ctx, 0.0, Vec::new(), false);
        let d1 = run_step(&ctx, 1.0 / 60.0, vec![wheel_line(-1.0)], false);
        let d2 = run_step(&ctx, 2.0 / 60.0, Vec::new(), false);
        assert!((d1.y + NOTCH_DP * 1.5).abs() < 0.05, "smooth=false must jump immediately with speed: {}", d1.y);
        assert_eq!(d2.y, 0.0, "smooth=false must leave zero tail");
        assert!(!is_gliding(&ctx));

        // 2. Disabling flick keeps 3 rapid notches strictly linear (3 * NOTCH_DP).
        let ctx_nf = Context::default();
        set_tuning(&ctx_nf, ScrollTuning { smooth: true, smoothness: 0.5, speed: 1.0, flick: false });
        run_step(&ctx_nf, 0.0, Vec::new(), false);
        let mut total_nf = 0.0_f32;
        for f in 1..=60 {
            let ev = match f {
                1 | 4 | 7 => vec![wheel_line(-1.0)],
                _ => Vec::new(),
            };
            total_nf += run_step(&ctx_nf, f as f64 / 60.0, ev, false).y;
        }
        assert!((total_nf + NOTCH_DP * 3.0).abs() < 1.0, "flick=false must stay linear 3x: {total_nf}");

        // 3. Lower smoothness settles faster than higher smoothness.
        let measure_first_4 = |smoothness: f32| -> f32 {
            let c = Context::default();
            set_tuning(&c, ScrollTuning { smooth: true, smoothness, speed: 1.0, flick: false });
            run_step(&c, 0.0, Vec::new(), false);
            let mut sum = 0.0_f32;
            for f in 1..=4 {
                let ev = if f == 1 { vec![wheel_line(-1.0)] } else { Vec::new() };
                sum += run_step(&c, f as f64 / 60.0, ev, false).y.abs();
            }
            sum
        };
        assert!(measure_first_4(0.0) > measure_first_4(0.5));
        assert!(measure_first_4(0.5) > measure_first_4(1.0));
    }

    #[test]
    fn default_stiffness_matches_tuning_and_direct_step_requests_repaint() {
        let def = ScrollTuning::default();
        assert!((def.smoothness - 0.2).abs() < 1e-6);
        let k = def.spring().stiffness;
        assert!((k - 339.5).abs() < 1.0, "default 20% stiffness should be ~339.5, got {k}");
        let k_mid = ScrollTuning { smoothness: 0.5, ..def }.spring().stiffness;
        assert!((k_mid - 202.0).abs() < 1.0, "50% midpoint stiffness should be ~202, got {k_mid}");

        // Direct/instant step (`keep_running == false`, `total != Vec2::ZERO`) must
        // request a repaint so ScrollArea renders the applied offset on the next frame.
        let ctx = Context::default();
        set_tuning(&ctx, ScrollTuning { smooth: false, smoothness: 0.2, speed: 1.0, flick: true });
        run_step(&ctx, 0.0, Vec::new(), false);
        let mut out = ctx.run_ui(
            RawInput {
                time: Some(1.0 / 60.0),
                predicted_dt: 1.0 / 60.0,
                events: vec![wheel_line(-1.0)],
                ..Default::default()
            },
            |ui| {
                configure(ui.ctx());
                begin_frame(ui.ctx(), false);
            },
        );
        out.textures_delta.clear();
        assert_eq!(
            out.viewport_output[&egui::ViewportId::ROOT].repaint_delay,
            std::time::Duration::ZERO,
            "direct scroll delta must request an immediate repaint"
        );
    }

    #[test]
    fn zero_dt_frame_skips_stepping_and_preserves_full_glide() {
        let ctx = Context::default();
        run_step(&ctx, 0.0, Vec::new(), false);
        let d1 = run_step(&ctx, 1.0 / 60.0, vec![wheel_line(-1.0)], false);
        assert!(d1.y < 0.0);
        // Same timestamp (`dt == 0.0`) must not fabricate a synthetic spring step.
        let dup = run_step(&ctx, 1.0 / 60.0, Vec::new(), false);
        assert_eq!(dup, Vec2::ZERO, "zero-dt frame must skip stepping");
        assert!(is_gliding(&ctx), "glide must remain active across zero-dt frame");

        let mut total = d1.y;
        for f in 2..=60 {
            total += run_step(&ctx, f as f64 / 60.0, Vec::new(), false).y;
        }
        assert!((total + NOTCH_DP).abs() < 0.5, "total distance {total} should match -{NOTCH_DP}");
        assert!(!is_gliding(&ctx));
    }
}
