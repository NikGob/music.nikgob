//! Springs kept in egui's memory, keyed by widget id.
//!
//! Every value is evaluated from `input.time`, so a frame that comes late
//! (or a window shown after being hidden) lands where the spring would be,
//! and a widget that is not drawn costs nothing.

use egui::{Color32, Context, Id};
use nikgob_motion::{Animatable, Animated, Spring};

use crate::Theme;

/// The clock every animation reads.
pub fn now(ctx: &Context) -> f64 {
    ctx.input(|i| i.time)
}

/// The spring to use, honouring reduced motion.
pub fn effective(ctx: &Context, spring: Spring) -> Spring {
    if Theme::get(ctx).reduced_motion {
        spring.without_bounce()
    } else {
        spring
    }
}

fn drive<T>(ctx: &Context, id: Id, target: T, spring: Spring, threshold: f32) -> T
where
    T: Animatable + Send + Sync + 'static,
{
    let spring = effective(ctx, spring);
    let t = now(ctx);
    let (value, settled) = ctx.data_mut(|d| {
        let a = d.get_temp_mut_or_insert_with(id, || {
            Animated::new(target, spring).with_threshold(threshold)
        });
        if a.spring() != spring {
            a.animate_to(target, spring, t);
        } else {
            a.set_target(target, t);
        }
        let (value, settled) = a.value_and_settled(t);
        if settled {
            a.snap(value);
        }
        (value, settled)
    });
    if !settled {
        ctx.request_repaint();
    }
    value
}

/// A pixel quantity (size, radius, offset) following `target`.
pub fn f32(ctx: &Context, id: Id, target: f32, spring: Spring) -> f32 {
    // "Full" radii are infinite; a spring cannot travel there.
    if !target.is_finite() {
        return target;
    }
    drive(ctx, id, target, spring, 0.01)
}

/// A 0..1 fraction (opacity, progress of a morph) following `target`.
pub fn fraction(ctx: &Context, id: Id, target: f32, spring: Spring) -> f32 {
    drive(ctx, id, target, spring, 0.001)
}

fn drive_from_rest(ctx: &Context, id: Id, rest: f32, target: f32, spring: Spring, threshold: f32) -> f32 {
    let at_rest = (target - rest).abs() <= threshold;
    if at_rest && ctx.data(|d| d.get_temp::<Animated<f32>>(id).is_none()) {
        return rest;
    }
    let spring = effective(ctx, spring);
    let t = now(ctx);
    let (value, settled) = ctx.data_mut(|d| {
        let (value, settled) = {
            let a = d.get_temp_mut_or_insert_with(id, || {
                Animated::new(rest, spring).with_threshold(threshold)
            });
            if a.spring() != spring {
                a.animate_to(target, spring, t);
            } else {
                a.set_target(target, t);
            }
            let (value, settled) = a.value_and_settled(t);
            if settled && !at_rest {
                a.snap(value);
            }
            (value, settled)
        };
        if settled && at_rest {
            d.remove::<Animated<f32>>(id);
        }
        (value, settled)
    });
    if !settled {
        ctx.request_repaint();
    }
    value
}

/// Like [`f32`], but widgets sitting at `rest` keep zero state in egui's
/// temp map until they actually animate away from `rest` (eliminating
/// per-card/per-row allocations while scrolling large lists and grids).
pub fn f32_from_rest(ctx: &Context, id: Id, rest: f32, target: f32, spring: Spring) -> f32 {
    if !target.is_finite() {
        return target;
    }
    drive_from_rest(ctx, id, rest, target, spring, 0.01)
}

/// Like [`fraction`], keeping zero temp-map state while settled at `rest`.
pub fn fraction_from_rest(ctx: &Context, id: Id, rest: f32, target: f32, spring: Spring) -> f32 {
    drive_from_rest(ctx, id, rest, target, spring, 0.001)
}

/// A colour following `target`. Interpolates unmultiplied sRGB channels;
/// colour springs are effects springs, so there is no overshoot to clamp.
pub fn color(ctx: &Context, id: Id, target: Color32, spring: Spring) -> Color32 {
    let [r, g, b, a] = target.to_srgba_unmultiplied();
    let c = drive(
        ctx,
        id,
        [f32::from(r), f32::from(g), f32::from(b), f32::from(a)],
        spring,
        0.5,
    );
    let ch = |v: f32| v.round().clamp(0.0, 255.0) as u8;
    Color32::from_rgba_unmultiplied(ch(c[0]), ch(c[1]), ch(c[2]), ch(c[3]))
}

/// Move an animation and its target by `by` without changing its motion,
/// as when the frame it is measured in moved (a view that moved or resized).
pub fn shift_f32(ctx: &Context, id: Id, by: f32) {
    ctx.data_mut(|d| {
        if let Some(mut a) = d.get_temp::<Animated<f32>>(id) {
            a.shift(by);
            d.insert_temp(id, a);
        }
    });
}

/// Start a fraction that has no motion yet at `from`, so its first target
/// is moved to rather than started at (something that appears where it
/// should be already open opens).
pub fn fraction_starts_at(ctx: &Context, id: Id, from: f32) {
    ctx.data_mut(|d| {
        if d.get_temp::<Animated<f32>>(id).is_none() {
            // Any spring: the first `fraction` call moves on its own.
            d.insert_temp(id, Animated::new(from, Spring::new(1.0, 1.0)).with_threshold(0.001));
        }
    });
}

/// Where the animation `id` is now (`None`: it has not started), without
/// moving it.
pub fn peek_f32(ctx: &Context, id: Id) -> Option<f32> {
    let t = now(ctx);
    ctx.data(|d| d.get_temp::<Animated<f32>>(id).map(|a| a.value(t)))
}

/// Jump an animation to `value` (e.g. on first show of a screen).
pub fn snap_f32(ctx: &Context, id: Id, value: f32) {
    ctx.data_mut(|d| {
        if let Some(mut a) = d.get_temp::<Animated<f32>>(id) {
            a.snap(value);
            d.insert_temp(id, a);
        }
    });
}
