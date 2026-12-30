//! Material 3 Expressive foundations for egui: colour roles generated from a
//! seed (or from album art), the type scale on Roboto Flex, Material Symbols
//! icons, shape/state/elevation/size-class/motion tokens, and a [`Theme`]
//! stored in the egui context.
//!
//! Start-up, once per context:
//!
//! ```ignore
//! let mut fonts = egui::FontDefinitions::default();
//! nikgob_md3e::typography::install_fonts(&mut fonts);
//! ctx.set_fonts(fonts);
//! nikgob_md3e::icons::install(&ctx);
//! Theme::new(ColorScheme::from_seed(seed, SchemeVariant::Content, true, Contrast::Standard), true)
//!     .install(&ctx);
//! ```
//!
//! Components and screens are built on top of this layer elsewhere.

pub mod color;
pub mod components;
pub mod covers;
pub mod fit;
pub mod glass;
pub mod screens;
pub mod icons;
#[cfg(target_os = "android")]
mod no_rfd;
pub mod prof;
pub mod scroll_wheel;
pub mod shot;
pub mod theme;
pub mod tokens;
pub mod typography;

pub use color::{
    ColorScheme, Contrast, SchemeVariant, contrast_ratio, lerp_color, over, seed_from_image,
    with_opacity,
};
pub use icons::Icon;
pub use nikgob_motion::{Animated, Spring};
pub use theme::Theme;
pub use tokens::{Elevation, Motion, SizeClass, size_class};
pub use typography::{TypeRole, TypeStyle};

/// Dominant axis claimed by the active pointer drag gesture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DragAxis {
    #[default]
    Undecided,
    Horizontal,
    Vertical,
}

/// Returns true when the compact/phone shell is active in `ctx` (hiding
/// desktop scroll arrows, using mobile scroll behavior, etc.).
pub fn is_phone(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(egui::Id::new("md3e-phone-shell"))).unwrap_or(false)
}

/// Explicitly toggles the compact/phone shell flag (used when a desktop window
/// transitions seamlessly between narrow adaptive mode and full desktop mode).
pub fn set_phone(ctx: &egui::Context, on: bool) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::new("md3e-phone-shell"), on));
}

/// Sets whether the active shell is touch-driven, suppressing pointer-hover
/// highlights and hover-only animations. Defaults to [`is_phone`] when unset.
pub fn set_touch_mode(ctx: &egui::Context, touch: bool) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::new("md3e-touch-mode"), touch));
}

/// Touch input, independent of transient hover suppression while scrolling.
pub fn is_touch_mode(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(egui::Id::new("md3e-touch-mode")))
        .unwrap_or_else(|| is_phone(ctx))
}

#[derive(Clone, Copy, Debug)]
struct ScrollHoverState {
    suppressed_until: f64,
    anchor: Option<egui::Pos2>,
}

impl Default for ScrollHoverState {
    fn default() -> Self {
        Self { suppressed_until: f64::NEG_INFINITY, anchor: None }
    }
}

/// Updates desktop scroll-active hover suppression once per frame so cards,
/// rows, and tooltips do not strobe under a stationary cursor while scrolling.
/// Releases immediately once the user moves the pointer `>= 3.5 dp` after scroll
/// settles, or after a brief `140 ms` cooldown.
pub fn update_scroll_hover(ctx: &egui::Context) {
    if is_phone(ctx) {
        return;
    }
    let (now, pos, scroll_delta) = ctx.input(|i| (i.time, i.pointer.hover_pos(), i.smooth_scroll_delta));
    let active = scroll_wheel::is_gliding(ctx)
        || scroll_speed_dp_s(ctx) > 20.0
        || scroll_delta.length_sq() > 1.0;
    let key = egui::Id::new("md3e-scroll-hover");
    ctx.data_mut(|d| {
        let st = d.get_temp_mut_or_default::<ScrollHoverState>(key);
        if active {
            st.suppressed_until = now + 0.14;
            st.anchor = pos;
        } else if now < st.suppressed_until {
            if let (Some(a), Some(p)) = (st.anchor, pos)
                && a.distance(p) >= 3.5
            {
                st.suppressed_until = f64::NEG_INFINITY;
                st.anchor = None;
            }
        }
    });
}

/// Returns true while active desktop scrolling (or its brief settle cooldown)
/// is suppressing noisy content hover highlights.
pub fn is_scroll_hover_suppressed(ctx: &egui::Context) -> bool {
    let now = ctx.input(|i| i.time);
    ctx.data(|d| d.get_temp::<ScrollHoverState>(egui::Id::new("md3e-scroll-hover")))
        .is_some_and(|st| now < st.suppressed_until)
}

/// Returns true when pointer-hover effects and hover-only animations should be
/// suppressed (touch screens, or actively scrolling on desktop).
pub fn suppress_hover(ctx: &egui::Context) -> bool {
    is_touch_mode(ctx) || is_scroll_hover_suppressed(ctx)
}

/// Marks whether a horizontal shelf or swipe gesture owns the active touch drag,
/// so enclosing vertical scroll areas pause vertical dragging until release.
pub fn set_horizontal_drag(ctx: &egui::Context, active: bool) {
    let key = egui::Id::new("md3e-horiz-drag");
    ctx.data_mut(|d| {
        if active {
            d.insert_temp(key, true);
        } else {
            d.remove::<bool>(key);
        }
    });
}

/// Returns true while a horizontal shelf or swipe owns the active pointer drag.
pub fn is_horizontal_drag(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(egui::Id::new("md3e-horiz-drag"))).unwrap_or(false)
}

/// Suppress card actions through the pass in which a shelf swipe ended.
pub fn set_card_click_suppressed(ctx: &egui::Context) {
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| d.insert_temp(egui::Id::new("md3e-card-swipe"), pass));
}

pub fn is_card_click_suppressed(ctx: &egui::Context) -> bool {
    is_horizontal_drag(ctx)
        || ctx.data(|d| d.get_temp::<u64>(egui::Id::new("md3e-card-swipe"))) == Some(ctx.cumulative_pass_nr())
}

/// Returns the dominant axis claimed by the current pointer drag, if locked.
pub fn drag_axis(ctx: &egui::Context) -> DragAxis {
    ctx.data(|d| d.get_temp::<DragAxis>(egui::Id::new("md3e-drag-axis")))
        .unwrap_or(DragAxis::Undecided)
}

/// Locks the active drag gesture to `axis` and keeps [`is_horizontal_drag`]
/// synchronized.
pub fn set_drag_axis(ctx: &egui::Context, axis: DragAxis) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::new("md3e-drag-axis"), axis));
    set_horizontal_drag(ctx, axis == DragAxis::Horizontal);
}

/// Clears any locked drag axis (called when the pointer is released).
pub fn reset_drag_axis(ctx: &egui::Context) {
    set_drag_axis(ctx, DragAxis::Undecided);
}

/// Temporarily blocks all touch scroll areas (for example on pages behind a
/// full-screen player while it is being dragged down).
pub fn set_scroll_blocked(ctx: &egui::Context, blocked: bool) {
    let key = egui::Id::new("md3e-scroll-blocked");
    ctx.data_mut(|d| {
        if blocked {
            d.insert_temp(key, true);
        } else {
            d.remove::<bool>(key);
        }
    });
}

/// Returns true while touch scroll areas are externally blocked.
pub fn is_scroll_blocked(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(egui::Id::new("md3e-scroll-blocked"))).unwrap_or(false)
}

/// Marks that an interactive control (slider, track drag handle, queue reorder)
/// owns the active pointer drag on this frame/pass so underlying shelves and
/// scroll areas must not concurrently drag-scroll.
pub fn set_control_drag(ctx: &egui::Context) {
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| d.insert_temp(egui::Id::new("md3e-control-drag"), pass));
}

/// Whether an interactive control claimed the active pointer drag on this pass
/// (or the previous pass while the primary pointer button is still held).
pub fn is_control_drag(ctx: &egui::Context) -> bool {
    let Some(stored) = ctx.data(|d| d.get_temp::<u64>(egui::Id::new("md3e-control-drag"))) else {
        return false;
    };
    let pass = ctx.cumulative_pass_nr();
    stored == pass
        || (stored.saturating_add(1) == pass
            && ctx.input(|i| i.pointer.any_down() && !i.pointer.primary_pressed()))
}

/// Tracks pointer movement from the press origin: resets on release, and locks
/// [`DragAxis::Horizontal`] or [`DragAxis::Vertical`] as soon as movement
/// exceeds `threshold` dp along a clear dominant direction. Locking both axes
/// before any scroll area runs prevents diagonal vertical jitter during
/// horizontal swipes and prevents horizontal shelves from hijacking vertical
/// page scrolls.
pub fn update_drag_axis(ctx: &egui::Context, threshold: f32) -> DragAxis {
    let (pressed, down, origin, pos) = ctx.input(|i| {
        (
            i.pointer.primary_pressed(),
            i.pointer.primary_down(),
            i.pointer.press_origin(),
            i.pointer.interact_pos(),
        )
    });
    if !down {
        reset_drag_axis(ctx);
        return DragAxis::Undecided;
    }
    if pressed {
        reset_drag_axis(ctx);
    }
    let current = drag_axis(ctx);
    if current != DragAxis::Undecided {
        return current;
    }
    if let (Some(o), Some(p)) = (origin, pos) {
        let threshold = if is_phone(ctx) { threshold.max(8.0) } else { threshold };
        let axis = drag_direction(p - o, threshold);
        if axis != DragAxis::Undecided {
            set_drag_axis(ctx, axis);
        }
        return axis;
    }
    DragAxis::Undecided
}

fn drag_direction(delta: egui::Vec2, threshold: f32) -> DragAxis {
    let (dx, dy) = (delta.x.abs(), delta.y.abs());
    if dx.max(dy) < threshold {
        DragAxis::Undecided
    } else if dx >= threshold && dx > dy * 1.05 {
        DragAxis::Horizontal
    } else if dy >= threshold && dy > dx * 1.05 {
        DragAxis::Vertical
    } else if dx.hypot(dy) >= threshold * 1.35 {
        if dx >= dy { DragAxis::Horizontal } else { DragAxis::Vertical }
    } else {
        DragAxis::Undecided
    }
}

#[derive(Clone, Copy, Debug)]
struct ScrollAxisLock {
    anchor: f32,
    last_axis: DragAxis,
    was_blocked: bool,
}

#[derive(Clone, Copy, Debug, Default)]
struct PhoneFling {
    /// Current coasting scroll velocity in dp/s (+ scrolls further down/right).
    vel: f32,
    /// Smoothed touch velocity recorded during the active drag (dp/s).
    drag_vel: f32,
    has_vel: bool,
    /// Velocity carried from an interrupted same-direction fling for consecutive flick boost.
    carry_vel: f32,
    origin: Option<egui::Pos2>,
    last_pos: Option<f32>,
    last_t: f64,
    last_target: Option<f32>,
    coasting: bool,
    /// True only if the current touch began inside this scroll area's rect.
    active: bool,
    /// True once this scroll area's offset actually changed during the drag.
    moved: bool,
}

impl PhoneFling {
    fn sample(&mut self, pos: f32, now: f64) {
        let dt = (now - self.last_t) as f32;
        if dt > 0.09 {
            self.drag_vel = 0.0;
            self.has_vel = false;
            self.carry_vel = 0.0;
        }
        if let Some(prev) = self.last_pos {
            if dt <= 1e-4 || (pos - prev).abs() <= 0.25 {
                return;
            }
            let inst_v = (prev - pos) / dt;
            self.drag_vel = if !self.has_vel || dt > 0.08 { inst_v } else { self.drag_vel * 0.35 + inst_v * 0.65 };
            self.has_vel = true;
        }
        self.last_pos = Some(pos);
        self.last_t = now;
    }
}

/// Kills the momentum of the scroll area whose state lives at `scroll_id`:
/// egui keeps its last fling velocity in a private field and applies it
/// again the moment the drag source is re-enabled, so a stationary press,
/// or a release made with the drag disabled or claimed by another axis,
/// would otherwise see the list fling on again.
pub(crate) fn halt_scroll_momentum(ctx: &egui::Context, scroll_id: egui::Id) {
    use egui::containers::scroll_area::State as ScrollState;
    if let Some(st) = ScrollState::load(ctx, scroll_id) {
        let offset = st.offset;
        let mut stopped = ScrollState::default();
        stopped.offset = offset;
        stopped.store(ctx, scroll_id);
    }
}

/// Re-points the restore anchor of the axis lock of the scroll area `id` to
/// `offset`, for callers that scroll the list themselves (a reorder's edge
/// auto-scroll): on release the lock then lets the list stand where it is,
/// instead of teleporting it back to the offset the press was pinned to.
pub fn sync_scroll_lock_anchor(ui: &egui::Ui, id: impl std::hash::Hash + std::fmt::Debug, offset: f32) {
    let scroll_id = ui.make_persistent_id(egui::IdSalt::new(&id));
    let lock_key = scroll_id.with("axis-lock");
    ui.ctx().data_mut(|d| {
        if let Some(mut st) = d.get_temp::<ScrollAxisLock>(lock_key) {
            st.anchor = offset;
            d.insert_temp(lock_key, st);
        }
    });
}

fn locked_scroll_area(
    ui: &egui::Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    vertical: bool,
    reset: bool,
    allow_drag: bool,
) -> egui::ScrollArea {
    use egui::containers::scroll_area::{ScrollBarVisibility, ScrollSource, State as ScrollState};
    let ctx = ui.ctx();
    let allow_drag = allow_drag && !is_scroll_blocked(ctx) && !is_control_drag(ctx);
    let scroll_id = ui.make_persistent_id(egui::IdSalt::new(&id));
    let lock_key = scroll_id.with("axis-lock");
    let (pressed, down) = ctx.input(|i| (i.pointer.primary_pressed(), i.pointer.primary_down()));
    let axis = drag_axis(ctx);
    let my_axis = if vertical { DragAxis::Vertical } else { DragAxis::Horizontal };
    let other_axis = if vertical { DragAxis::Horizontal } else { DragAxis::Vertical };
    let current_offset = ScrollState::load(ctx, scroll_id).map_or(0.0, |s| if vertical { s.offset.y } else { s.offset.x });
    let prev_off_key = scroll_id.with("prev-off");
    let prev_off = ctx.data(|d| d.get_temp::<f32>(prev_off_key)).unwrap_or(current_offset);
    if !reset {
        report_scroll_delta(ctx, current_offset - prev_off);
    }
    ctx.data_mut(|d| d.insert_temp(prev_off_key, current_offset));
    // A press anywhere (and a reopen) stops whatever fling this list still
    // carries: egui only clears that on a drag it saw enabled, so a
    // blocked or axis-claimed press would otherwise leave it alive.
    if pressed || reset {
        halt_scroll_momentum(ctx, scroll_id);
    }

    let phone_fling = is_phone(ctx);
    // On desktop, `update_drag_axis` is not driven by touch swipes, so running
    // the touch axis-lock state machine on horizontal shelves would keep
    // `DragAxis::Undecided` and pin horizontal shelves to `st.anchor` on press.
    if !phone_fling && !vertical {
        let source = if allow_drag { ScrollSource::ALL } else { ScrollSource::MOUSE_WHEEL };
        let mut area = egui::ScrollArea::horizontal()
            .auto_shrink([false, true])
            .id_salt(id)
            .scroll_source(source)
            .scroll_bar_visibility(ScrollBarVisibility::AlwaysHidden);
        if reset {
            area = area.horizontal_scroll_offset(0.0);
        }
        return area;
    }
    let fling_key = scroll_id.with("phone-fling");
    let mut pf: PhoneFling = if phone_fling && !reset {
        ctx.data(|d| d.get_temp(fling_key)).unwrap_or_default()
    } else {
        PhoneFling::default()
    };
    let (now, dt, press_pt, pos_axis) = ctx.input(|i| {
        let p = i.pointer.interact_pos().or(i.pointer.latest_pos());
        let origin = i.pointer.press_origin().or(p);
        (i.time, i.stable_dt.clamp(1.0 / 240.0, 0.05), origin, p.map(|pt| if vertical { pt.y } else { pt.x }))
    });
    if phone_fling {
        if reset {
            pf = PhoneFling::default();
        } else if pressed {
            let in_rect = press_pt.is_some_and(|pt| ui.max_rect().contains(pt));
            let carry = if in_rect && pf.coasting && pf.vel.abs() > 150.0 { pf.vel } else { 0.0 };
            pf = PhoneFling {
                vel: 0.0,
                drag_vel: 0.0,
                has_vel: false,
                carry_vel: carry,
                origin: press_pt,
                last_pos: if in_rect { pos_axis } else { None },
                last_t: now,
                last_target: None,
                coasting: false,
                active: in_rect,
                moved: false,
            };
        }
    }

    let mut lock: Option<ScrollAxisLock> = ctx.data(|d| d.get_temp(lock_key));
    if reset {
        lock = None;
    } else if pressed {
        lock = Some(ScrollAxisLock {
            anchor: current_offset,
            last_axis: axis,
            was_blocked: !allow_drag,
        });
    }

    let (source, mut pin_offset) = if reset {
        (if allow_drag { ScrollSource::ALL } else { ScrollSource::MOUSE_WHEEL }, Some(0.0))
    } else if down {
        let st = lock.get_or_insert(ScrollAxisLock {
            anchor: current_offset,
            last_axis: axis,
            was_blocked: !allow_drag,
        });
        let prev_axis = st.last_axis;
        st.last_axis = axis;
        if !allow_drag {
            st.was_blocked = true;
        } else if st.was_blocked && axis == my_axis {
            // The caller freed the drag mid-press (a sheet yielded the
            // swipe to its list): the press-time block must not pin this
            // list for the rest of the press.
            st.was_blocked = false;
        }
        let blocked = st.was_blocked;
        if phone_fling {
            if !pf.active || !allow_drag || blocked || axis == other_axis {
                pf.drag_vel = 0.0;
                pf.has_vel = false;
                pf.carry_vel = 0.0;
                pf.last_pos = pos_axis;
                pf.last_t = now;
            } else {
                if (current_offset - prev_off).abs() > 0.5 || (current_offset - st.anchor).abs() > 1.5 {
                    pf.moved = true;
                }
                if let Some(p) = pos_axis {
                    pf.sample(p, now);
                }
            }
        }
        // egui can start dragging a few dp before the phone's touch slop.
        let below_slop = phone_fling && axis == DragAxis::Undecided && !pressed;
        if !allow_drag || blocked || axis == other_axis || below_slop {
            (ScrollSource::MOUSE_WHEEL, Some(st.anchor))
        } else if axis == DragAxis::Undecided {
            // Keep drag armed on press while freezing visual scroll until the
            // pointer commits to this axis, eliminating first-frame jitter.
            (ScrollSource::ALL, Some(st.anchor))
        } else if prev_axis == DragAxis::Undecided {
            // On the frame this axis locks, reset state.offset to the press
            // anchor before ScrollArea applies this frame's genuine delta.
            (ScrollSource::ALL, Some(st.anchor))
        } else {
            (ScrollSource::ALL, None)
        }
    } else if let Some(st) = lock.take() {
        // A quick flick can clear the global axis before its only move is seen.
        let lift_flick = pf.active && st.last_axis == DragAxis::Undecided
            && ctx.drag_stopped_id() == Some(scroll_id.with("area"))
            && pf.origin.zip(press_pt).is_some_and(|(o, p)| drag_direction(p - o, 8.0) == my_axis);
        if !allow_drag || st.was_blocked || (st.last_axis != my_axis && !lift_flick) {
            // The press never dragged this list (it was blocked, or the
            // swipe moved on another axis): no fling, and the list stands
            // at the one anchor it was pinned to.
            halt_scroll_momentum(ctx, scroll_id);
            pf = PhoneFling::default();
            (ScrollSource::MOUSE_WHEEL, Some(st.anchor))
        } else if phone_fling {
            // Replace egui's sluggish desktop linear friction with responsive
            // native-style exponential touch momentum + consecutive flick boost.
            halt_scroll_momentum(ctx, scroll_id);
            if pf.active && let Some(p) = pos_axis {
                pf.sample(p, now);
            }
            let moved = lift_flick || pf.moved || (current_offset - st.anchor).abs() > 1.5;
            let still = now - pf.last_t > 0.09;
            if pf.active && moved && !still && pf.drag_vel.abs() > 140.0 {
                let (boost, limit) = if vertical {
                    (1.35 + (pf.drag_vel.abs() / 2200.0).min(0.75), 12_000.0)
                } else {
                    (1.05 + (pf.drag_vel.abs() / 3200.0).min(0.30), 6_000.0)
                };
                let carry = if pf.carry_vel.signum() == pf.drag_vel.signum() && pf.carry_vel.abs() > 150.0 {
                    pf.carry_vel * 0.45
                } else {
                    0.0
                };
                pf.vel = (pf.drag_vel * boost + carry).clamp(-limit, limit);
                pf.coasting = true;
                pf.last_target = None;
            } else {
                pf.vel = 0.0;
                pf.coasting = false;
            }
            pf.drag_vel = 0.0;
            pf.has_vel = false;
            pf.carry_vel = 0.0;
            pf.active = false;
            pf.moved = false;
            (ScrollSource::ALL, None)
        } else {
            (ScrollSource::ALL, None)
        }
    } else {
        (if allow_drag { ScrollSource::ALL } else { ScrollSource::MOUSE_WHEEL }, None)
    };

    if !allow_drag && !down {
        pf = PhoneFling::default();
    }
    if phone_fling && !down && pf.coasting && pin_offset.is_none() {
        // If ScrollArea clamped our previous coast target against top/bottom, stop cleanly.
        if let Some(prev_target) = pf.last_target
            && ((pf.vel > 0.0 && current_offset + 1.0 < prev_target)
                || (pf.vel < 0.0 && current_offset > prev_target + 1.0))
        {
            pf.coasting = false;
            pf.vel = 0.0;
            pf.last_target = None;
        } else {
            let step = pf.vel * dt;
            let next = (current_offset + step).max(0.0);
            let friction = if vertical { 2.5 } else { 3.8 };
            pf.vel *= (-friction * dt).exp();
            if pf.vel.abs() < 25.0 || (next <= 0.0 && pf.vel < 0.0) {
                pf.coasting = false;
                pf.vel = 0.0;
                pf.last_target = None;
            } else {
                pf.last_target = Some(next);
                pin_offset = Some(next);
                report_scroll_delta(ctx, next - current_offset);
                ctx.request_repaint();
            }
        }
    }

    ctx.data_mut(|d| {
        match lock {
            Some(st) => {
                d.insert_temp(lock_key, st);
            }
            None => d.remove::<ScrollAxisLock>(lock_key),
        }
        if phone_fling {
            d.insert_temp(fling_key, pf);
        }
    });

    let mut area = if vertical {
        egui::ScrollArea::vertical().auto_shrink([false, false])
    } else {
        egui::ScrollArea::horizontal().auto_shrink([false, true])
    }
    .id_salt(id)
    .scroll_source(source)
    .scroll_bar_visibility(ScrollBarVisibility::AlwaysHidden);

    if let Some(off) = pin_offset {
        area = if vertical {
            area.vertical_scroll_offset(off)
        } else {
            area.horizontal_scroll_offset(off)
        };
    }
    area
}

/// Vertical touch scroll area with strict first-frame axis locking: horizontal
/// or externally-owned drags cause zero vertical drift, while vertical drags
/// scroll and fling natively.
pub fn vertical_scroll(
    ui: &egui::Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    reset: bool,
    allow_drag: bool,
) -> egui::ScrollArea {
    locked_scroll_area(ui, id, true, reset, allow_drag)
}

/// Horizontal touch scroll area with strict first-frame axis locking: vertical
/// drags never shift the horizontal strip sideways.
pub fn horizontal_scroll(
    ui: &egui::Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
) -> egui::ScrollArea {
    locked_scroll_area(ui, id, false, false, true)
}

/// Records the active soft keyboard bottom inset (in dp) so dialogs stay
/// centred cleanly above the keyboard on mobile.
pub fn set_ime_bottom(ctx: &egui::Context, inset: f32) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::new("md3e-ime-bottom"), inset.max(0.0)));
}

/// Active soft keyboard bottom inset in dp (0 when hidden or on desktop).
pub fn ime_bottom(ctx: &egui::Context) -> f32 {
    ctx.data(|d| d.get_temp::<f32>(egui::Id::new("md3e-ime-bottom"))).unwrap_or(0.0)
}

#[derive(Clone, Debug, Default)]
struct OccludedRects {
    pass: u64,
    rects: Vec<egui::Rect>,
}

/// Clears floating-chrome occlusion rects for the current pass (call before
/// registering floating overlays like the mobile mini-player and nav bar).
pub fn clear_occluded_rects(ctx: &egui::Context) {
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| {
        d.insert_temp(egui::Id::new("md3e-occluded-rects"), OccludedRects { pass, rects: Vec::new() });
    });
}

/// Registers a floating overlay rect (such as the mini-player pill or bottom
/// nav bar) so underlying shelves and scroll containers ignore presses/swipes
/// whose origin falls inside it.
pub fn add_occluded_rect(ctx: &egui::Context, rect: egui::Rect) {
    let pass = ctx.cumulative_pass_nr();
    let key = egui::Id::new("md3e-occluded-rects");
    ctx.data_mut(|d| {
        let mut entry = d.get_temp::<OccludedRects>(key).unwrap_or_default();
        if entry.pass != pass {
            entry.pass = pass;
            entry.rects.clear();
        }
        entry.rects.push(rect);
        d.insert_temp(key, entry);
    });
}

/// Returns true if `pos` lies inside a floating chrome rect registered on the
/// current pass (or the immediately preceding pass).
pub fn is_pointer_occluded(ctx: &egui::Context, pos: egui::Pos2) -> bool {
    let pass = ctx.cumulative_pass_nr();
    ctx.data(|d| {
        d.get_temp::<OccludedRects>(egui::Id::new("md3e-occluded-rects"))
            .filter(|e| e.pass == pass || e.pass.saturating_add(1) == pass)
            .is_some_and(|e| e.rects.iter().any(|r| r.contains(pos)))
    })
}

#[derive(Clone, Copy, Debug, Default)]
struct ScrollMotion {
    pass: u64,
    speed_dp_s: f32,
}

/// Reports observed viewport scroll motion (in dp moved this frame) so the
/// cover uploader can throttle GPU texture uploads during touch kinetic flings
/// even after the finger leaves the screen.
pub fn report_scroll_delta(ctx: &egui::Context, delta_dp: f32) {
    let mag = delta_dp.abs();
    if mag < 0.25 {
        return;
    }
    let dt = ctx.input(|i| i.stable_dt).clamp(1.0 / 240.0, 0.1);
    let speed = mag / dt;
    let pass = ctx.cumulative_pass_nr();
    let key = egui::Id::new("md3e-scroll-motion");
    ctx.data_mut(|d| {
        let cur = d.get_temp::<ScrollMotion>(key).unwrap_or_default();
        let next = if cur.pass == pass { cur.speed_dp_s.max(speed) } else { speed };
        d.insert_temp(key, ScrollMotion { pass, speed_dp_s: next });
    });
}

/// Estimated active scroll speed in dp/s observed on the current or previous pass.
pub fn scroll_speed_dp_s(ctx: &egui::Context) -> f32 {
    let pass = ctx.cumulative_pass_nr();
    ctx.data(|d| {
        d.get_temp::<ScrollMotion>(egui::Id::new("md3e-scroll-motion"))
            .filter(|m| m.pass == pass || m.pass.saturating_add(1) == pass)
            .map_or(0.0, |m| m.speed_dp_s)
    })
}

#[cfg(test)]
pub(crate) mod touch_test {
    use egui::{Context, Event, Modifiers, PointerButton, Pos2, RawInput, Rect, Ui, vec2};

    pub fn context() -> Context {
        let ctx = Context::default();
        let mut fonts = egui::FontDefinitions::default();
        crate::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        crate::icons::install(&ctx);
        crate::Theme::default().install(&ctx);
        crate::set_phone(&ctx, true);
        crate::set_touch_mode(&ctx, true);
        ctx
    }

    pub fn button(pos: Pos2, pressed: bool) -> Vec<Event> {
        let mut events = vec![
            Event::PointerMoved(pos),
            Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE },
        ];
        if !pressed {
            events.push(Event::PointerGone);
        }
        events
    }

    pub fn frame<R>(ctx: &Context, events: Vec<Event>, mut show: impl FnMut(&mut Ui) -> R) -> R {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(392.0, 852.0))),
            time: Some(ctx.input(|i| i.time) + 0.02),
            events,
            ..Default::default()
        };
        let mut result = None;
        let _ = ctx.run_ui(input, |ui| {
            crate::update_drag_axis(ui.ctx(), 6.0);
            result = Some(show(ui));
        });
        result.unwrap()
    }
}

#[cfg(test)]
mod drag_axis_tests {
    use super::*;
    use egui::{Event, Modifiers, PointerButton, Pos2, RawInput, Rect, pos2, vec2};

    fn run_pointer(ctx: &egui::Context, events: Vec<Event>) -> DragAxis {
        let mut axis = DragAxis::Undecided;
        let mut done = ctx.run_ui(RawInput { events, ..Default::default() }, |ui| {
            axis = update_drag_axis(ui.ctx(), 6.0);
        });
        done.textures_delta.clear();
        axis
    }

    fn press(pos: Pos2) -> Vec<Event> {
        vec![
            Event::PointerMoved(pos),
            Event::PointerButton { pos, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE },
        ]
    }

    fn release(pos: Pos2) -> Vec<Event> {
        vec![Event::PointerButton { pos, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]
    }

    #[test]
    fn phone_waits_for_slop_then_chooses_the_larger_axis() {
        let ctx = egui::Context::default();
        set_phone(&ctx, true);
        let start = pos2(100.0, 200.0);
        for (delta, axis) in [
            (vec2(9.0, 8.0), DragAxis::Horizontal),
            (vec2(8.0, 9.0), DragAxis::Vertical),
            (vec2(8.0, 8.0), DragAxis::Horizontal),
        ] {
            run_pointer(&ctx, press(start));
            assert_eq!(run_pointer(&ctx, vec![Event::PointerMoved(start + vec2(7.5, 7.5))]), DragAxis::Undecided);
            assert_eq!(run_pointer(&ctx, vec![Event::PointerMoved(start + delta)]), axis);
            assert_eq!(run_pointer(&ctx, touch_test::button(start + delta, false)), DragAxis::Undecided);
        }
    }

    #[test]
    fn a_control_claim_pins_the_page_without_a_release_fling() {
        let ctx = touch_test::context();
        let step = |events, claim| touch_test::frame(&ctx, events, |ui| {
            if claim {
                set_control_drag(ui.ctx());
            }
            vertical_scroll(ui, "page", false, true).show(ui, |ui| ui.add_space(2400.0)).state.offset.y
        });
        step(vec![], false);
        step(vec![], false);
        step(press(pos2(150.0, 500.0)), false);
        assert_eq!(step(vec![Event::PointerMoved(pos2(150.0, 420.0))], true), 0.0);
        assert_eq!(step(vec![Event::PointerMoved(pos2(150.0, 320.0))], true), 0.0);
        assert_eq!(step(touch_test::button(pos2(150.0, 280.0), false), false), 0.0);
        assert_eq!(step(vec![], false), 0.0);
    }

    #[test]
    fn chip_fling_uses_the_whole_first_sample_and_the_lift_delta() {
        let ctx = touch_test::context();
        let step = |events| touch_test::frame(&ctx, events, |ui| {
            let so = horizontal_scroll(ui, "chips").show(ui, |ui| {
                let _ = ui.allocate_exact_size(vec2(3000.0, 48.0), egui::Sense::hover());
            });
            ctx.data(|d| d.get_temp::<PhoneFling>(so.id.with("phone-fling"))).unwrap()
        });
        step(vec![]);
        step(vec![]);
        step(press(pos2(300.0, 24.0)));
        let first = step(vec![Event::PointerMoved(pos2(280.0, 24.0))]);
        assert!(first.has_vel && (first.drag_vel - 1000.0).abs() < 0.1);
        let lift = step(touch_test::button(pos2(240.0, 24.0), false));
        assert!(lift.coasting && (1800.0..2250.0).contains(&lift.vel), "{lift:?}");
        let next = step(vec![]);
        assert!(next.vel > 0.0 && next.vel < lift.vel);
    }

    #[test]
    fn locks_horizontal_immediately_and_holds_until_release() {
        let ctx = egui::Context::default();
        assert_eq!(run_pointer(&ctx, press(pos2(100.0, 200.0))), DragAxis::Undecided);
        assert_eq!(run_pointer(&ctx, vec![Event::PointerMoved(pos2(103.0, 201.0))]), DragAxis::Undecided);
        // Crosses threshold diagonally horizontally -> locks Horizontal at once.
        assert_eq!(run_pointer(&ctx, vec![Event::PointerMoved(pos2(108.0, 203.0))]), DragAxis::Horizontal);
        assert!(is_horizontal_drag(&ctx));
        // Even if the finger later drifts vertically, axis stays locked Horizontal.
        assert_eq!(run_pointer(&ctx, vec![Event::PointerMoved(pos2(110.0, 280.0))]), DragAxis::Horizontal);
        assert_eq!(run_pointer(&ctx, release(pos2(110.0, 280.0))), DragAxis::Undecided);
        assert!(!is_horizontal_drag(&ctx));
    }

    #[test]
    fn locks_vertical_immediately_and_holds_until_release() {
        let ctx = egui::Context::default();
        assert_eq!(run_pointer(&ctx, press(pos2(100.0, 200.0))), DragAxis::Undecided);
        assert_eq!(run_pointer(&ctx, vec![Event::PointerMoved(pos2(102.0, 208.0))]), DragAxis::Vertical);
        assert!(!is_horizontal_drag(&ctx));
        // Later horizontal drift stays locked Vertical.
        assert_eq!(run_pointer(&ctx, vec![Event::PointerMoved(pos2(200.0, 210.0))]), DragAxis::Vertical);
        assert_eq!(run_pointer(&ctx, release(pos2(200.0, 210.0))), DragAxis::Undecided);
    }

    #[test]
    fn vertical_scroll_has_zero_drift_during_diagonal_horizontal_swipe_and_scrolls_on_vertical() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(360.0, 600.0));
        let mut t = 0.0;
        // Returns (visual_scroll_y painted this frame, state.offset.y after input).
        let mut step = |events: Vec<Event>| -> (f32, f32) {
            t += 0.016;
            let mut visual_y = 0.0;
            let mut state_y = 0.0;
            let mut done = ctx.run_ui(RawInput { screen_rect: Some(screen), time: Some(t), events, ..Default::default() }, |ui| {
                update_drag_axis(ui.ctx(), 6.0);
                let out = vertical_scroll(ui, "test-axis-scroll", false, true).show(ui, |ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(360.0, 2400.0), egui::Sense::hover());
                    visual_y = -r.top();
                });
                state_y = out.state.offset.y;
            });
            done.textures_delta.clear();
            (visual_y, state_y)
        };

        // Warm up two frames: frame 1 computes content_is_too_large/interact_rect,
        // frame 2 registers the ScrollArea's drag hit-test region in egui.
        assert_eq!(step(Vec::new()), (0.0, 0.0));
        assert_eq!(step(Vec::new()), (0.0, 0.0));
        // First scroll vertically down by ~120 dp so we have room to drift both ways.
        step(press(pos2(180.0, 400.0)));
        step(vec![Event::PointerMoved(pos2(180.0, 390.0))]);
        let (_, y_scrolled) = step(vec![Event::PointerMoved(pos2(180.0, 260.0))]);
        assert!(y_scrolled > 100.0, "expected vertical scroll, got {y_scrolled}");
        step(release(pos2(180.0, 260.0)));
        // Let kinetic scroll settle.
        for _ in 0..120 {
            step(Vec::new());
        }
        let (anchor, anchor_state) = step(Vec::new());
        assert_eq!(anchor, anchor_state);
        assert!(anchor > 100.0);

        // Now perform a diagonal horizontal swipe (dx >> dy, with non-zero dy on every frame).
        assert_eq!(step(press(pos2(240.0, 300.0))).0, anchor, "press frame must not visually drift");
        assert_eq!(step(vec![Event::PointerMoved(pos2(236.0, 298.0))]).0, anchor, "undecided frame must not visually drift");
        assert_eq!(step(vec![Event::PointerMoved(pos2(228.0, 294.0))]), (anchor, anchor), "horizontal lock frame must not drift");
        assert_eq!(step(vec![Event::PointerMoved(pos2(180.0, 260.0))]), (anchor, anchor), "subsequent vertical wiggle must stay frozen");
        assert_eq!(step(release(pos2(180.0, 260.0))), (anchor, anchor), "release must stay frozen with zero fling");
        assert_eq!(step(Vec::new()), (anchor, anchor), "post-release frame must stay frozen");
    }

    #[test]
    fn control_drag_holds_across_next_held_pass_and_clears_on_release() {
        let ctx = egui::Context::default();
        let mut active = false;
        // Pass 1: press and claim control drag.
        let mut out = ctx.run_ui(RawInput { events: press(pos2(50.0, 50.0)), ..Default::default() }, |ui| {
            set_control_drag(ui.ctx());
            active = is_control_drag(ui.ctx());
        });
        out.textures_delta.clear();
        assert!(active);

        // Pass 2: pointer still held, queried before the control runs again.
        let mut out = ctx.run_ui(
            RawInput { events: vec![Event::PointerMoved(pos2(80.0, 50.0))], ..Default::default() },
            |ui| {
                active = is_control_drag(ui.ctx());
            },
        );
        out.textures_delta.clear();
        assert!(active);

        // Pass 3: pointer released -> guard clears immediately.
        let mut out = ctx.run_ui(RawInput { events: release(pos2(80.0, 50.0)), ..Default::default() }, |ui| {
            active = is_control_drag(ui.ctx());
        });
        out.textures_delta.clear();
        assert!(!active);
    }
}


