//! Snackbar host: a stack of up to three snackbars above the floating
//! player, newest at the bottom. An Expressive take on the M3 snackbar:
//! `inverse-surface` with large corners and a soft level-3 shadow, a
//! leading shape chip whose shape and colour say what the message is about
//! (a morphing loading shape while something works), body-medium text, a
//! label-large action in `inverse-primary`, an optional close icon and a
//! thin line running down with the time left.
//!
//! Each snackbar springs up from below with a little bounce (default
//! spatial) while its corners settle, the stack glides to make room (and to
//! a new place when the area changes), and an ending one shrinks and fades
//! in place. Timers are time-based and hold while the pointer is over any
//! snackbar of the stack; an endless duration keeps them up until closed.
//!
//! Snackbars live on the top layer ([`Order::Debug`], egui's topmost), so
//! nothing of a page or an overlay (Now Playing's cover, ring and shapes
//! included) is ever drawn over them, however the other layers reorder.
//!
//! [`SnackbarHost::replacing`] shows one at a time as M3 asks: a new
//! message replaces the one up (which leaves with its exit, and the new one
//! comes up once it is out), the same message again only starts its timer
//! over ([`SnackbarItem::again`]), and one with an action (an undo) is never
//! replaced: what comes meanwhile waits, the newest plain one of it shown
//! after.

use egui::{
    Align2, Area, Context, Id, Order, Rect, Sense, Stroke, Vec2, WidgetInfo, WidgetType,
    pos2,
    text::{LayoutJob, TextWrapping},
    vec2,
};
use nikgob_shapes::{MaterialShape, paint::fill_shape};

use super::{LoadingIndicator, anim, common, paint, paint::Radii};
use crate::{
    Icon, Theme, TypeRole,
    tokens::{Elevation, shape},
};

/// Seconds a snackbar stays up by default.
pub const AUTO_DISMISS: f64 = 4.0;
/// Snackbars on screen at once; more wait their turn.
pub const MAX_VISIBLE: usize = 3;
/// The layer snackbars are drawn on: above everything else.
const LAYER: Order = Order::Debug;
/// Seconds an ending snackbar is still drawn (its exit animation).
const EXIT: f64 = 0.35;
/// Space between stacked snackbars.
const GAP: f32 = 8.0;
/// The leading chip.
const CHIP: f32 = 36.0;

/// What a snackbar reports; picks the chip's shape, colour and icon.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SnackbarKind {
    #[default]
    Info,
    Success,
    /// Work going on in the background: the chip is a loading shape.
    Working,
    Error,
}

/// One queue entry.
#[derive(Clone, Copy, Debug)]
pub struct SnackbarItem<'a> {
    pub id: u64,
    pub text: &'a str,
    pub action: Option<&'a str>,
    pub kind: SnackbarKind,
    /// Seconds it stays beyond the host's duration.
    pub longer: f64,
    /// How many times it came again: a change starts its timer over.
    pub again: u32,
}

impl<'a> SnackbarItem<'a> {
    pub fn new(id: u64, text: &'a str) -> Self {
        Self {
            id,
            text,
            action: None,
            kind: SnackbarKind::Info,
            longer: 0.0,
            again: 0,
        }
    }

    /// The same message came `n` times more: its timer starts over each.
    pub fn again(mut self, n: u32) -> Self {
        self.again = n;
        self
    }

    /// Stays `seconds` longer than the host's duration.
    pub fn longer(mut self, seconds: f64) -> Self {
        self.longer = seconds.max(0.0);
        self
    }

    pub fn action(mut self, label: &'a str) -> Self {
        self.action = Some(label);
        self
    }

    pub fn kind(mut self, kind: SnackbarKind) -> Self {
        self.kind = kind;
        self
    }
}

impl<'a> From<(u64, &'a str, Option<&'a str>)> for SnackbarItem<'a> {
    fn from((id, text, action): (u64, &'a str, Option<&'a str>)) -> Self {
        Self {
            id,
            text,
            action,
            kind: SnackbarKind::Info,
            longer: 0.0,
            again: 0,
        }
    }
}

/// What happened to the queue this frame.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SnackbarEvents {
    /// The action button of this snackbar was pressed (it is also in
    /// `dismissed`).
    pub action_clicked: Option<u64>,
    /// Snackbars that ended (timeout, close icon or action); drop them from
    /// your list.
    pub dismissed: Vec<u64>,
}

#[derive(Clone, Debug)]
struct Current {
    id: u64,
    text: String,
    action: Option<String>,
    kind: SnackbarKind,
    again: u32,
    shown_at: f64,
    leaving_at: Option<f64>,
}

impl Current {
    fn of(item: &SnackbarItem<'_>, now: f64) -> Self {
        let longer = if item.longer.is_finite() { item.longer } else { 0.0 };
        Self {
            id: item.id,
            text: item.text.to_owned(),
            action: item.action.map(str::to_owned),
            kind: item.kind,
            again: item.again,
            // The countdown of a longer one starts later.
            shown_at: now + longer,
            leaving_at: None,
        }
    }

    /// The share of its time still left, 1 -> 0 (0 with no time limit).
    fn left(&self, now: f64, duration: f64) -> f32 {
        if self.leaving_at.is_some() || duration <= 0.0 || !duration.is_finite() {
            return 0.0;
        }
        (1.0 - (now - self.shown_at) / duration).clamp(0.0, 1.0) as f32
    }
}

/// The queue logic, separated from painting so it can be tested.
#[derive(Clone, Debug, Default)]
struct Queue {
    /// On screen, oldest first (ending ones too, until their exit is over).
    shown: Vec<Current>,
    /// Ids already reported dismissed but possibly still in the caller's list.
    done: Vec<u64>,
}

impl Queue {
    /// [`Self::step_as`] stacking.
    #[cfg(test)]
    fn step(
        &mut self,
        items: &[SnackbarItem<'_>],
        now: f64,
        held: f64,
        duration: f64,
        max: usize,
    ) -> Vec<u64> {
        self.step_as(items, now, held, duration, max, false)
    }

    /// Advances the queue; returns the ids that timed out (or, `replace`,
    /// were replaced) this step. `held` is the time the timers were paused
    /// (pointer over the stack). `replace`: one at a time, a new one
    /// replacing the one up unless that has an action (the module docs).
    fn step_as(
        &mut self,
        items: &[SnackbarItem<'_>],
        now: f64,
        held: f64,
        duration: f64,
        max: usize,
        replace: bool,
    ) -> Vec<u64> {
        let mut dismissed = Vec::new();
        self.done.retain(|d| items.iter().any(|i| i.id == *d));
        self.shown
            .retain(|c| c.leaving_at.is_none_or(|t| now - t < EXIT));
        // The same message again: its timer starts over.
        for cur in self.shown.iter_mut().filter(|c| c.leaving_at.is_none()) {
            if let Some(item) = items.iter().find(|i| i.id == cur.id)
                && item.again != cur.again
            {
                cur.again = item.again;
                cur.shown_at = cur.shown_at.max(now);
            }
        }

        if replace {
            self.replace(items, now, duration, &mut dismissed);
        } else {
            for item in items {
                let active = self.shown.iter().filter(|c| c.leaving_at.is_none()).count();
                if active >= max {
                    break;
                }
                if self.done.contains(&item.id) || self.shown.iter().any(|c| c.id == item.id) {
                    continue;
                }
                self.shown.push(Current::of(item, now));
            }
        }
        for cur in &mut self.shown {
            if cur.leaving_at.is_some() {
                continue;
            }
            if cur.shown_at < now {
                cur.shown_at += held;
            }
            if !items.iter().any(|i| i.id == cur.id) {
                // The caller withdrew it.
                cur.leaving_at = Some(now);
            } else if now - cur.shown_at >= duration {
                cur.leaving_at = Some(now);
                self.done.push(cur.id);
                dismissed.push(cur.id);
            }
        }
        dismissed
    }

    /// One at a time: the one up leaves for a newer one (an undo stays),
    /// and the next comes up once the one before is out: the first waiting
    /// one with an action, else the newest, the plain ones before it
    /// replaced unseen. With no time limit an undo gives way too once it
    /// has been up the default time, or nothing newer would ever show.
    fn replace(&mut self, items: &[SnackbarItem<'_>], now: f64, duration: f64, dismissed: &mut Vec<u64>) {
        let waiting: Vec<&SnackbarItem<'_>> = items
            .iter()
            .filter(|i| !self.done.contains(&i.id) && !self.shown.iter().any(|c| c.id == i.id))
            .collect();
        if waiting.is_empty() {
            return;
        }
        if let Some(cur) = self.shown.iter_mut().find(|c| c.leaving_at.is_none()) {
            let seen = !duration.is_finite() && now - cur.shown_at >= AUTO_DISMISS;
            if cur.action.is_none() || seen {
                cur.leaving_at = Some(now);
                self.done.push(cur.id);
                dismissed.push(cur.id);
            }
            return;
        }
        if self.shown.iter().any(|c| c.leaving_at.is_some()) {
            return;
        }
        let next = waiting.iter().position(|i| i.action.is_some()).unwrap_or(waiting.len() - 1);
        for i in &waiting[..next] {
            self.done.push(i.id);
            dismissed.push(i.id);
        }
        self.shown.push(Current::of(waiting[next], now));
    }

    /// The user dismissed snackbar `id`. Returns it if it was still up.
    fn dismiss(&mut self, id: u64, now: f64) -> Option<u64> {
        let cur = self
            .shown
            .iter_mut()
            .find(|c| c.id == id && c.leaving_at.is_none())?;
        cur.leaving_at = Some(now);
        self.done.push(id);
        Some(id)
    }

    /// Seconds until the next snackbar times out.
    #[cfg(test)]
    fn remaining(&self, now: f64, duration: f64) -> Option<f64> {
        self.shown
            .iter()
            .filter(|c| c.leaving_at.is_none())
            .map(|c| (c.shown_at + duration - now).max(0.0))
            .reduce(f64::min)
    }
}

/// Shows queued snackbars.
pub struct SnackbarHost {
    id: Id,
    duration: f64,
    show_close: bool,
    max_visible: usize,
    replace: bool,
}

impl SnackbarHost {
    pub fn new(id_salt: impl egui::AsId) -> Self {
        Self {
            id: Id::new(id_salt),
            duration: AUTO_DISMISS,
            show_close: false,
            max_visible: MAX_VISIBLE,
            replace: false,
        }
    }

    /// One at a time, a new one replacing the one up (the module docs).
    pub fn replacing(mut self, on: bool) -> Self {
        self.replace = on;
        self
    }

    /// Seconds before a snackbar dismisses itself; `f64::INFINITY` keeps
    /// it up until it is closed (no time-left line then).
    pub fn duration(mut self, seconds: f64) -> Self {
        self.duration = seconds;
        self
    }

    /// Shows a close icon.
    pub fn show_close(mut self, show: bool) -> Self {
        self.show_close = show;
        self
    }

    /// How many snackbars may be up at once (1 = the classic one at a time).
    pub fn max_visible(mut self, n: usize) -> Self {
        self.max_visible = n.max(1);
        self
    }

    /// Call once per frame. The stack sits centred in `area`, its bottom
    /// edge `bottom_inset` above the area's bottom (the floating player).
    pub fn show(
        &self,
        ctx: &Context,
        area: Rect,
        bottom_inset: f32,
        items: &[SnackbarItem<'_>],
    ) -> SnackbarEvents {
        let theme = Theme::get(ctx);
        let (s, motion) = (snack_scheme(&theme), theme.motion);
        let now = anim::now(ctx);
        let state_id = self.id.with("queue");
        let hover_id = self.id.with("hover");
        let mut queue: Queue = ctx.data(|d| d.get_temp(state_id)).unwrap_or_default();
        let hold = ctx.data(|d| d.get_temp::<bool>(hover_id)).unwrap_or(false);
        let held = if hold {
            f64::from(ctx.input(|i| i.stable_dt))
        } else {
            0.0
        };

        let mut events = SnackbarEvents {
            dismissed: queue.step_as(items, now, held, self.duration, self.max_visible, self.replace),
            ..SnackbarEvents::default()
        };
        let mut hovering = false;
        let mut user_dismissed: Option<(u64, bool)> = None;

        let phone = crate::is_phone(ctx);
        let show_close = self.show_close && (!phone || !self.duration.is_finite());
        let chip_sz = if phone { PHONE_CHIP } else { CHIP };
        let chip_pad_l = if phone { 10.0 } else { 12.0 };
        let text_left = text_left_for(phone);

        // Newest at the bottom: lay the stack out upwards from there.
        let max_w = if phone {
            (area.width() - 32.0).clamp(180.0, 360.0)
        } else {
            (area.width() - 32.0).clamp(200.0, 600.0)
        };
        let mut bottom = area.bottom() - bottom_inset;
        for cur in queue.shown.iter().rev() {
            let leaving = cur.leaving_at.is_some();
            let pres = common::presence(
                ctx,
                self.id.with(("p", cur.id)),
                !leaving,
                motion.default_spatial,
                motion.fast_effects,
            );
            let k = pres.spatial.clamp(0.0, 1.2);
            let painter = ctx.layer_painter(egui::LayerId::new(LAYER, self.id.with("measure")));
            let lay = layout(&painter, &cur.text, cur.action.as_deref(), show_close, max_w, phone);
            // The slot collapses as a snackbar leaves, so the rest glide down.
            let slot = (lay.size.y + GAP) * if leaving { k.min(1.0) } else { 1.0 };
            let target = bottom;
            bottom -= slot;
            if !pres.visible() {
                continue;
            }
            // Others glide to their new place; a new one starts at its own.
            let y = anim::f32(
                ctx,
                self.id.with(("y", cur.id)),
                target,
                motion.default_spatial.without_bounce(),
            );
            // Rises from below on entry; shrinks in place on exit.
            let rise = if leaving {
                0.0
            } else {
                (1.0 - k) * (lay.size.y * 0.5 + if phone { 16.0 } else { 24.0 })
            };
            let scale = if phone {
                0.90 + 0.10 * k.min(1.0)
            } else {
                0.86 + 0.14 * k.min(1.0)
            };
            // A new area (Now Playing opening, say) is glided to as well.
            let x = anim::f32(
                ctx,
                self.id.with(("x", cur.id)),
                area.center().x,
                motion.default_spatial.without_bounce(),
            );
            let bottom_center = pos2(x, y + rise);
            let alpha = pres.alpha();
            let area_id = self.id.with(("area", cur.id));
            let resp = Area::new(area_id)
                .fade_in(false)
                .order(LAYER)
                .fixed_pos(bottom_center)
                .pivot(Align2::CENTER_BOTTOM)
                .constrain(false)
                .interactable(!leaving)
                .show(ctx, |ui| {
                    ui.set_opacity(alpha);
                    let (rect, _) = ui.allocate_exact_size(lay.size, Sense::hover());
                    let id = self.id.with(("bar", cur.id));
                    let bar_sense = if phone { Sense::click_and_drag() } else { Sense::hover() };
                    let bar = ui.interact(rect, id, bar_sense);
                    // On touch screens do not freeze the auto-dismiss timer when a finger last rested here.
                    hovering |= !phone && bar.contains_pointer();
                    // On phone: sleek pill capsule for single-line toasts, softly rounded card for 2-line.
                    // On glass: always a clean capsule.
                    let radius = if theme.glass.is_some() {
                        rect.height() * 0.5
                    } else if phone {
                        if lay.lines > 1.5 {
                            20.0
                        } else {
                            rect.height() * 0.5
                        }
                    } else {
                        shape::LARGE + (shape::EXTRA_LARGE - shape::LARGE) * (1.0 - k.min(1.0))
                    };
                    let radii = Radii::all(radius);
                    let elevation = if phone {
                        Elevation::Level2
                    } else if bar.contains_pointer() {
                        Elevation::Level4
                    } else {
                        Elevation::Level3
                    };
                    let outline = if phone {
                        Stroke::new(1.0, s.inverse_on_surface.gamma_multiply(0.10))
                    } else {
                        Stroke::NONE
                    };
                    if theme.glass.is_some() {
                        // A glass capsule (or card); the light gathers under the pointer.
                        let touch = crate::glass::Touch::of(ui, id.with("glass"), &bar);
                        crate::glass::Glass::new(rect).radii(radii).touch(crate::glass::Touch { press: 0.0, ..touch }).paint(ui.painter());
                    } else {
                        paint::shadow(ui.painter(), rect, radii, elevation);
                        paint::container(ui.painter(), rect, radii, s.inverse_surface, outline);
                    }

                    // Leading chip: the shape turns into place.
                    let chip = Rect::from_center_size(
                        pos2(rect.left() + chip_pad_l + chip_sz * 0.5, rect.center().y),
                        Vec2::splat(chip_sz),
                    );
                    if theme.glass.is_some() {
                        crate::glass::with_glass_scope(ctx, || {
                            paint_chip(ui, chip, cur.kind, (1.0 - k) * 1.2);
                        });
                    } else {
                        paint_chip(ui, chip, cur.kind, (1.0 - k) * 1.2);
                    }

                    ui.painter().galley(
                        pos2(
                            rect.left() + text_left,
                            rect.center().y - lay.text.size().y * 0.5,
                        ),
                        lay.text.clone(),
                        s.inverse_on_surface,
                    );
                    let mut right = rect.right();
                    if show_close {
                        let c = pos2(right - if phone { 22.0 } else { 28.0 }, rect.center().y);
                        let hit = Rect::from_center_size(c, Vec2::splat(48.0));
                        let r = ui.interact(hit, id.with("close"), Sense::click());
                        if r.clicked() {
                            user_dismissed = Some((cur.id, false));
                        }
                        let l = common::layer_opacity(ctx, id.with("close"), &r, true);
                        paint::state_layer(
                            ui.painter(),
                            Rect::from_center_size(c, Vec2::splat(if phone { 32.0 } else { 40.0 })),
                            Radii::all(shape::FULL),
                            s.inverse_on_surface,
                            l,
                        );
                        let icon_sz = if phone { 16.0 } else { 20.0 };
                        Icon::Close
                            .widget(false, s.inverse_on_surface.gamma_multiply(0.8), icon_sz)
                            .paint_at(ui, Rect::from_center_size(c, Vec2::splat(icon_sz)));
                        r.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, "Close"));
                        right -= if phone { 40.0 } else { 52.0 };
                    }
                    if let Some(g) = &lay.action {
                        let pad_x = if phone { 18.0 } else { 24.0 };
                        let gap_r = if phone { 6.0 } else { 8.0 };
                        let btn_h = if phone { 32.0 } else { 40.0 };
                        let w = g.size().x + pad_x;
                        let btn = Rect::from_min_size(
                            pos2(right - gap_r - w, rect.center().y - btn_h * 0.5),
                            vec2(w, btn_h),
                        );
                        let hit = Rect::from_center_size(btn.center(), vec2(w.max(44.0), 48.0));
                        let r = ui.interact(hit, id.with("action"), Sense::click());
                        if r.clicked() {
                            user_dismissed = Some((cur.id, true));
                        }
                        let l = common::layer_opacity(ctx, id.with("action"), &r, true);
                        paint::state_layer(
                            ui.painter(),
                            btn,
                            Radii::all(shape::FULL),
                            s.inverse_primary,
                            l,
                        );
                        ui.painter().galley(
                            pos2(btn.center().x - g.size().x * 0.5, btn.center().y - g.size().y * 0.5),
                            g.clone(),
                            s.inverse_primary,
                        );
                        if common::focused(&r) {
                            paint::focus_ring(ui.painter(), btn, Radii::all(shape::FULL), s.secondary);
                        }
                        let label = cur.action.clone().unwrap_or_default();
                        r.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, &label));
                    }
                    // On phone: tap or a flick either way on the capsule body
                    // dismisses it cleanly. The flick is measured from where
                    // the finger went down, not from one frame's movement: a
                    // slow 18 dp swipe at 60 Hz has none of the 6 dp a frame
                    // a quick flick has, and it is just as clear a dismissal.
                    if phone
                        && user_dismissed.is_none()
                        && (bar.clicked()
                            || (bar.dragged()
                                && ctx.input(|i| i.pointer.press_origin().zip(i.pointer.interact_pos()))
                                    .is_some_and(|(o, p)| swipe_dismisses(o.y, p.y))))
                    {
                        user_dismissed = Some((cur.id, false));
                    }

                    // Time left: a thin line along the bottom, inside the
                    // corners (none when it stays until closed).
                    let left = cur.left(now, self.duration);
                    if left > 0.0 && cur.kind != SnackbarKind::Working {
                        let inset = if phone {
                            radius.min(rect.width() * 0.22).max(14.0)
                        } else {
                            radius
                        };
                        let y_bot = if phone { rect.bottom() - 2.0 } else { rect.bottom() - 3.0 };
                        let y_top = y_bot - 2.0;
                        let track = Rect::from_min_max(
                            pos2(rect.left() + inset, y_top),
                            pos2(rect.right() - inset, y_bot),
                        );
                        if track.width() > 4.0 {
                            paint::container(
                                ui.painter(),
                                track,
                                Radii::all(shape::FULL),
                                s.inverse_on_surface.gamma_multiply(0.12),
                                Stroke::NONE,
                            );
                            let mut fill = track;
                            fill.set_width(track.width() * left);
                            paint::container(
                                ui.painter(),
                                fill,
                                Radii::all(shape::FULL),
                                s.inverse_primary.gamma_multiply(0.85),
                                Stroke::NONE,
                            );
                        }
                    }
                    bar.widget_info(|| WidgetInfo::labeled(WidgetType::Label, true, &cur.text));
                });
            common::layer_scale(ctx, resp.response.layer_id, bottom_center, scale);
        }

        if let Some((id, action)) = user_dismissed
            && let Some(id) = queue.dismiss(id, now)
        {
            events.dismissed.push(id);
            if action {
                events.action_clicked = Some(id);
            }
        }
        let has_waiting = self.replace
            && items
                .iter()
                .any(|i| !queue.done.contains(&i.id) && !queue.shown.iter().any(|c| c.id == i.id));
        let needs_tick = has_waiting
            || queue.shown.iter().any(|c| {
                c.leaving_at.is_some()
                    || (!hovering && self.duration.is_finite() && c.kind != SnackbarKind::Working)
            });
        if needs_tick {
            // The time-left line moves continuously.
            ctx.request_repaint_after(std::time::Duration::from_millis(30));
        }
        ctx.data_mut(|d| {
            d.insert_temp(state_id, queue);
            d.insert_temp(hover_id, hovering);
        });
        events
    }
}

/// How far a finger has to travel from where it went down to count as a
/// flick that puts a phone's snackbar away. Eighteen dp is a clear
/// intention at any frame rate; a frame's own movement is not (a slow swipe
/// moves 3–4 dp a frame at 60 Hz, a quick one 20+).
const SWIPE_DISMISS: f32 = 18.0;

/// Whether the finger that went down at `origin_y` and is now at `at_y`
/// has flicked the capsule away: either way, as far as [`SWIPE_DISMISS`].
fn swipe_dismisses(origin_y: f32, at_y: f32) -> bool {
    (at_y - origin_y).abs() >= SWIPE_DISMISS
}

/// Compact leading chip on phones.
const PHONE_CHIP: f32 = 22.0;

/// Where the text starts: after the chip (desktop).
const TEXT_LEFT: f32 = 12.0 + CHIP + 14.0;

fn text_left_for(phone: bool) -> f32 {
    if phone { 10.0 + PHONE_CHIP + 10.0 } else { TEXT_LEFT }
}

/// The leading chip: a Material shape in the kind's container colour with
/// its icon, or a morphing loading shape for work in progress. `turn` is the
/// extra rotation (radians) it still has to turn into place.
fn paint_chip(ui: &mut egui::Ui, rect: Rect, kind: SnackbarKind, turn: f32) {
    let theme = Theme::get(ui.ctx());
    let s = snack_scheme(&theme);
    let (shape, fill, on, icon) = if let Some(pal) = crate::glass::surface::palette(&theme) {
        match kind {
            SnackbarKind::Info => (MaterialShape::Circle, pal.accent_soft, pal.on_accent_soft, Icon::Info),
            SnackbarKind::Success => (MaterialShape::Cookie9Sided, pal.accent_fill, pal.on_accent_fill, Icon::Check),
            SnackbarKind::Error => (MaterialShape::Cookie4Sided, s.error_container, s.on_error_container, Icon::Error),
            SnackbarKind::Working => {
                ui.put(rect, LoadingIndicator::new().size(rect.width()).color(pal.accent_stroke));
                return;
            }
        }
    } else {
        // Container tones are the opposite of the inverse surface's in either
        // theme, so they stand out on it.
        match kind {
            SnackbarKind::Info => (MaterialShape::Circle, s.secondary_container, s.on_secondary_container, Icon::Info),
            SnackbarKind::Success => (MaterialShape::Cookie9Sided, s.inverse_primary, s.inverse_surface, Icon::Check),
            SnackbarKind::Error => (MaterialShape::Cookie4Sided, s.error_container, s.on_error_container, Icon::Error),
            SnackbarKind::Working => {
                ui.put(rect, LoadingIndicator::new().size(rect.width()).color(s.inverse_primary));
                return;
            }
        }
    };
    let cubics = shape.polygon().cubics().to_vec();
    fill_shape(ui.painter(), &cubics, rect, turn, fill);
    let icon_sz = if rect.width() <= 26.0 { 14.0 } else { 20.0 };
    icon.widget(false, on, icon_sz)
        .paint_at(ui, Rect::from_center_size(rect.center(), Vec2::splat(icon_sz)));
}

struct Layout {
    size: Vec2,
    lines: f32,
    text: std::sync::Arc<egui::Galley>,
    action: Option<std::sync::Arc<egui::Galley>>,
}

fn layout(
    painter: &egui::Painter,
    text: &str,
    action: Option<&str>,
    close: bool,
    max_w: f32,
    phone: bool,
) -> Layout {
    let s = snack_scheme(&Theme::get(painter.ctx()));
    let text_left = text_left_for(phone);
    let action_g =
        action.map(|a| common::plain(painter, a, TypeRole::LabelLarge.style(), s.inverse_primary));
    let right = action_g
        .as_ref()
        .map_or(0.0, |g| g.size().x + if phone { 18.0 + 12.0 } else { 24.0 + 16.0 })
        + if close { if phone { 40.0 } else { 52.0 } } else { 0.0 }
        + if action_g.is_none() && !close {
            if phone { 16.0 } else { 20.0 }
        } else {
            0.0
        };
    let avail_text = (max_w - text_left - right).max(80.0);
    // Natural width first, then wrap at the available width (max 2 lines).
    let natural = common::plain(
        painter,
        text,
        TypeRole::BodyMedium.style(),
        s.inverse_on_surface,
    );
    let min_w: f32 = if phone {
        if action_g.is_some() { 196.0 } else { 120.0 }
    } else {
        320.0
    };
    let width = (text_left + natural.size().x + right).clamp(min_w.min(max_w), max_w);
    let text_w = (width - text_left - right).min(avail_text).max(80.0);
    let mut job = LayoutJob::single_section(
        text.to_owned(),
        TypeRole::BodyMedium
            .style()
            .text_format(s.inverse_on_surface),
    );
    job.wrap = TextWrapping {
        max_width: text_w,
        max_rows: 2,
        ..TextWrapping::default()
    };
    let galley = painter.layout_job(job);
    let lines: f32 = if galley.size().y > 24.0 { 2.0 } else { 1.0 };
    let height = if phone {
        if lines > 1.5 { 56.0 } else { 42.0 }
    } else {
        (32.0 + 20.0 * lines).max(60.0)
    };
    Layout {
        size: vec2(width, height),
        lines,
        text: galley,
        action: action_g,
    }
}

/// The scheme a snackbar paints with: Material's inverse surface, or on
/// glass the glass's own tone with the glass's crisp monochrome labels on
/// it (an inverse dark bar does not float as glass); on the tinted
/// variant the action takes the tint's own content colour.
fn snack_scheme(theme: &Theme) -> crate::ColorScheme {
    let s = theme.scheme;
    if let Some(g) = theme.glass {
        let tinted = g.variant == crate::glass::GlassVariant::Tinted;
        let accent = crate::glass::surface::palette(theme).map_or(s.primary, |p| p.accent_stroke);
        crate::ColorScheme {
            inverse_surface: crate::glass::tone(theme),
            inverse_on_surface: crate::glass::label(theme),
            inverse_primary: if tinted { crate::glass::label(theme) } else { accent },
            ..s
        }
    } else {
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items(ids: &[u64]) -> Vec<SnackbarItem<'static>> {
        ids.iter().map(|&i| SnackbarItem::new(i, "text")).collect()
    }

    fn ids(q: &Queue) -> Vec<u64> {
        q.shown.iter().filter(|c| c.leaving_at.is_none()).map(|c| c.id).collect()
    }

    #[test]
    fn stacks_up_to_the_limit_and_each_times_out_on_its_own() {
        let mut q = Queue::default();
        let list = items(&[1, 2, 3, 4]);
        assert!(q.step(&list, 10.0, 0.0, AUTO_DISMISS, 3).is_empty());
        assert_eq!(ids(&q), vec![1, 2, 3]);
        assert!(q.step(&list, 13.9, 0.0, AUTO_DISMISS, 3).is_empty());
        assert_eq!(q.step(&list, 14.0, 0.0, AUTO_DISMISS, 3), vec![1, 2, 3]);
        // The fourth comes up as soon as the others stop counting.
        q.step(&list, 14.01, 0.0, AUTO_DISMISS, 3);
        assert_eq!(ids(&q), vec![4]);
        // The ending ones are kept for their exit, then dropped.
        assert_eq!(q.shown.len(), 4);
        q.step(&list, 14.5, 0.0, AUTO_DISMISS, 3);
        assert_eq!(q.shown.len(), 1);
        assert_eq!(q.step(&list, 18.01, 0.0, AUTO_DISMISS, 3), vec![4]);
    }

    #[test]
    fn one_at_a_time_when_limited_to_one() {
        let mut q = Queue::default();
        let list = items(&[1, 2]);
        q.step(&list, 0.0, 0.0, AUTO_DISMISS, 1);
        assert_eq!(ids(&q), vec![1]);
        assert_eq!(q.step(&list, 4.0, 0.0, AUTO_DISMISS, 1), vec![1]);
        q.step(&list, 4.01, 0.0, AUTO_DISMISS, 1);
        assert_eq!(ids(&q), vec![2]);
    }

    #[test]
    fn holding_pauses_the_timers() {
        let mut q = Queue::default();
        let list = items(&[7]);
        q.step(&list, 0.0, 0.0, AUTO_DISMISS, 3);
        q.step(&list, 3.0, 2.0, AUTO_DISMISS, 3); // 2 s held
        assert!(q.step(&list, 5.5, 0.0, AUTO_DISMISS, 3).is_empty());
        assert!((q.shown[0].left(5.5, AUTO_DISMISS) - 0.125).abs() < 1e-3);
        assert_eq!(q.step(&list, 6.0, 0.0, AUTO_DISMISS, 3), vec![7]);
        assert_eq!(q.shown[0].left(6.0, AUTO_DISMISS), 0.0);
    }

    #[test]
    fn an_endless_one_stays_until_closed_with_no_time_line() {
        let mut q = Queue::default();
        let list = [SnackbarItem::new(1, "text").longer(f64::INFINITY)];
        q.step(&list, 0.0, 0.0, f64::INFINITY, 3);
        assert!(q.step(&list, 3600.0, 0.0, f64::INFINITY, 3).is_empty());
        assert_eq!(ids(&q), vec![1]);
        assert_eq!(q.shown[0].left(3600.0, f64::INFINITY), 0.0);
        assert_eq!(q.dismiss(1, 3601.0), Some(1));
        // One at a time: an undo up its default time gives way to a newer one.
        let mut q = Queue::default();
        let undo = [SnackbarItem::new(1, "Удалено").action("Отменить")];
        let both = [undo[0], SnackbarItem::new(2, "b")];
        q.step_as(&undo, 0.0, 0.0, f64::INFINITY, 1, true);
        assert!(q.step_as(&both, 1.0, 0.0, f64::INFINITY, 1, true).is_empty());
        assert_eq!(q.step_as(&both, AUTO_DISMISS, 0.0, f64::INFINITY, 1, true), vec![1]);
        q.step_as(&both[1..], AUTO_DISMISS + EXIT + 0.01, 0.0, f64::INFINITY, 1, true);
        assert_eq!(ids(&q), vec![2]);
    }

    #[test]
    fn user_dismissal_and_withdrawal() {
        let mut q = Queue::default();
        let list = items(&[1, 2]);
        q.step(&list, 0.0, 0.0, AUTO_DISMISS, 3);
        assert_eq!(q.dismiss(1, 1.0), Some(1));
        assert_eq!(q.dismiss(1, 1.0), None);
        assert_eq!(ids(&q), vec![2]);
        assert_eq!(q.remaining(1.0, AUTO_DISMISS), Some(3.0));
        // Withdrawn from outside: fades out without a dismissal event.
        assert!(q.step(&[], 2.0, 0.0, AUTO_DISMISS, 3).is_empty());
        assert!(ids(&q).is_empty());
        q.step(&[], 2.5, 0.0, AUTO_DISMISS, 3);
        assert!(q.shown.is_empty());
        assert_eq!(q.remaining(2.5, AUTO_DISMISS), None);
    }

    fn replacing(q: &mut Queue, list: &[SnackbarItem<'_>], now: f64) -> Vec<u64> {
        q.step_as(list, now, 0.0, AUTO_DISMISS, 1, true)
    }

    #[test]
    fn a_new_one_replaces_the_one_up_after_its_exit() {
        let mut q = Queue::default();
        assert!(replacing(&mut q, &items(&[1]), 0.0).is_empty());
        assert_eq!(ids(&q), vec![1]);
        // A second: the first leaves with its whole exit, then the second
        // comes up.
        assert_eq!(replacing(&mut q, &items(&[1, 2]), 1.0), vec![1]);
        assert!(ids(&q).is_empty());
        replacing(&mut q, &items(&[2]), 1.2);
        assert!(ids(&q).is_empty(), "the first is still on its way out");
        replacing(&mut q, &items(&[2]), 1.01 + EXIT);
        assert_eq!(ids(&q), vec![2]);
        // Its full time from there.
        assert!(replacing(&mut q, &items(&[2]), 1.01 + EXIT + 3.9).is_empty());
        assert_eq!(replacing(&mut q, &items(&[2]), 1.02 + EXIT + AUTO_DISMISS), vec![2]);
    }

    #[test]
    fn the_same_message_again_starts_its_timer_over() {
        let mut q = Queue::default();
        replacing(&mut q, &items(&[1]), 0.0);
        let again = [SnackbarItem::new(1, "text").again(1)];
        assert!(replacing(&mut q, &again, 3.0).is_empty());
        assert!(replacing(&mut q, &again, 6.9).is_empty(), "four seconds from the repeat");
        assert_eq!(replacing(&mut q, &again, 7.0), vec![1]);
    }

    #[test]
    fn an_undo_is_never_replaced_and_the_newest_waiting_comes_next() {
        let mut q = Queue::default();
        let list = [
            SnackbarItem::new(1, "Удалено").action("Отменить"),
            SnackbarItem::new(2, "a"),
            SnackbarItem::new(3, "b"),
        ];
        replacing(&mut q, &list[..1], 0.0);
        assert!(replacing(&mut q, &list, 1.0).is_empty());
        assert_eq!(ids(&q), vec![1], "the undo stays its time");
        assert_eq!(replacing(&mut q, &list, AUTO_DISMISS), vec![1]);
        // Out: the newest plain one comes, the older replaced unseen.
        assert_eq!(replacing(&mut q, &list[1..], AUTO_DISMISS + EXIT + 0.01), vec![2]);
        assert_eq!(ids(&q), vec![3]);
        // An undo waiting comes before a newer plain one.
        let mut q = Queue::default();
        let list = [SnackbarItem::new(4, "x"), SnackbarItem::new(5, "Скрыто").action("Вернуть"), SnackbarItem::new(6, "y")];
        replacing(&mut q, &list[..1], 0.0);
        assert_eq!(replacing(&mut q, &list, 0.5), vec![4]);
        replacing(&mut q, &list[1..], 0.51 + EXIT);
        assert_eq!(ids(&q), vec![5]);
    }

    /// A slow swipe puts the capsule away: 4 dp a frame at 60 Hz never
    /// reaches the 6 dp of a single frame the old rule wanted, and the
    /// finger's whole travel is what counts.
    #[test]
    fn a_slow_multi_frame_swipe_still_dismisses() {
        let press = 300.0;
        let mut travelled = 0.0;
        let mut dismissed = None;
        for _ in 0..6 {
            // A finger moving 4 dp a frame: no frame alone is the 6 dp the
            // old single-frame rule asked for.
            let frame = 4.0;
            assert!(frame <= 6.0);
            travelled += frame;
            if swipe_dismisses(press, press + travelled) {
                dismissed = Some(travelled);
                break;
            }
        }
        assert_eq!(dismissed, Some(20.0), "five 4 dp frames are a swipe");

        // Either way, and not before the threshold.
        assert!(!swipe_dismisses(press, press + 17.0));
        assert!(swipe_dismisses(press, press + 18.0));
        assert!(swipe_dismisses(press, press - 18.0), "an upward flick too");
        assert!(!swipe_dismisses(press, press - 12.0));
        // A tap (no travel) is a dismissal of its own, never a flick.
        assert!(!swipe_dismisses(press, press));
    }

    #[test]
    fn phone_capsule_layout_is_compact_and_hugs_short_text() {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        crate::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        Theme::default().install(&ctx);
        let mut checked = false;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let desktop = layout(ui.painter(), "Обложка обновлена", None, true, 560.0, false);
            let phone = layout(ui.painter(), "Обложка обновлена", None, false, 360.0, true);
            assert!(phone.size.y < desktop.size.y, "phone={} desktop={}", phone.size.y, desktop.size.y);
            assert!(phone.size.x < desktop.size.x, "phone_w={} desktop_w={}", phone.size.x, desktop.size.x);
            assert_eq!(phone.size.y, 42.0);
            checked = true;
        });
        out.textures_delta.clear();
        assert!(checked);
    }
}
