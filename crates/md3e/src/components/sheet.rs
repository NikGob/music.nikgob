//! Sheets: a modal side sheet (up to 400 wide, `surface-container-low`,
//! radius 28 on the leading edge, 32 % scrim), a modal bottom sheet (radius 28
//! on top, drag handle, spring physics with velocity handoff and full-body
//! swipe-down to dismiss), and the `SupportingPane` frame (no overlay, only
//! the container).
//!
//! Bottom sheets live on `Order::Foreground` (raised with `ctx.move_to_top`),
//! close on Esc, Back, scrim tap, or a downward drag/fling, and register in a
//! per-context overlay tracker so mobile Back and gesture cancellation always
//! target the topmost active sheet.

use egui::{
    Area, Color32, Context, Id, Key, LayerId, Modifiers, Order, Pos2, Rect, Sense, Stroke, Ui,
    UiBuilder, pos2, vec2,
};
use nikgob_motion::Spring;

use super::{
    anim,
    button::{IconButton, Size, Style},
    common, paint,
    paint::Radii,
};
use crate::{
    Icon, Theme, TypeRole,
    tokens::{Elevation, shape},
};

pub const SIDE_SHEET_MAX_WIDTH: f32 = 400.0;
pub const BOTTOM_SHEET_MAX_WIDTH: f32 = 640.0;
/// Downward fling speed (dp/s) that dismisses a bottom sheet regardless of distance.
pub const FLING_VELOCITY: f32 = 650.0;
/// Vertical drag dead zone (dp) before a bottom sheet starts following the pointer.
const DEAD_ZONE: f32 = 8.0;
/// Height of the top drag-handle strip.
const HANDLE_H: f32 = 28.0;
/// Reveal fraction below which releasing a drag dismisses the sheet (~28 % pulled down).
const DISMISS_AT: f32 = 0.72;

/// Closed-form spring a pointer can hold and release with velocity handoff.
#[derive(Clone, Copy, Debug, PartialEq)]
struct SheetSpring {
    from: f32,
    v0: f32,
    target: f32,
    start: f64,
    spring: Spring,
}

impl SheetSpring {
    const fn at(value: f32) -> Self {
        Self {
            from: value,
            v0: 0.0,
            target: value,
            start: 0.0,
            spring: Spring::new(1.0, 400.0),
        }
    }

    fn solved(&self, now: f64) -> (f32, f32) {
        let (dx, v) = self
            .spring
            .solve(self.from - self.target, self.v0, (now - self.start) as f32);
        (self.target + dx, v)
    }

    fn value(&self, now: f64) -> f32 {
        if self.from == self.target && self.v0 == 0.0 {
            return self.target;
        }
        self.solved(now).0
    }

    fn target(&self) -> f32 {
        self.target
    }

    fn settled(&self, now: f64) -> bool {
        if self.from == self.target && self.v0 == 0.0 {
            return true;
        }
        let (x, v) = self.solved(now);
        (x - self.target).abs() < 0.0005 && v.abs() < 0.05
    }

    fn hold(&mut self, value: f32, now: f64) {
        *self = Self {
            from: value,
            v0: 0.0,
            target: value,
            start: now,
            spring: self.spring,
        };
    }

    fn release(&mut self, value: f32, velocity: f32, target: f32, spring: Spring, now: f64) {
        *self = Self {
            from: value,
            v0: velocity,
            target,
            start: now,
            spring,
        };
    }

    fn go(&mut self, target: f32, spring: Spring, now: f64) {
        if target == self.target && spring == self.spring {
            return;
        }
        let (x, v) = if self.settled(now) {
            (self.target, 0.0)
        } else {
            self.solved(now)
        };
        self.release(x, v, target, spring, now);
    }
}

/// Kind of overlay registered in the per-context stack.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum OverlayKind {
    #[default]
    Sheet,
    Modal,
    Menu,
}

#[derive(Clone, Copy, Debug)]
struct OverlayEntry {
    id: Id,
    kind: OverlayKind,
    pass: u64,
}

#[derive(Clone, Debug, Default)]
struct OverlayTracker {
    open: Vec<OverlayEntry>,
    close_requests: Vec<Id>,
    visible_pass: Option<u64>,
    dragging: Vec<(Id, u64)>,
    cancel_gen: u64,
}

fn tracker_key() -> Id {
    Id::new("md3e-sheet-overlay-tracker")
}

fn bottom_inset_key() -> Id {
    Id::new("md3e-sheet-bottom-inset")
}

fn is_live_pass(stored: u64, current: u64) -> bool {
    stored == current || stored.saturating_add(1) == current
}

/// Stores the active bottom safe-area inset (navigation/gesture bar height in dp)
/// so bottom sheets pad their content cleanly above system chrome.
pub fn set_bottom_inset(ctx: &Context, inset: f32) {
    ctx.data_mut(|d| d.insert_temp(bottom_inset_key(), inset.max(0.0)));
}

/// Active bottom safe-area inset in dp (0 on desktop or when unset).
pub fn bottom_inset(ctx: &Context) -> f32 {
    ctx.data(|d| d.get_temp::<f32>(bottom_inset_key()))
        .unwrap_or(0.0)
}

fn set_sheet_dragging(ctx: &Context, id: Id, dragging: bool) {
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| {
        let tr = d.get_temp_mut_or_default::<OverlayTracker>(tracker_key());
        tr.dragging
            .retain(|&(eid, p)| is_live_pass(p, pass) && eid != id);
        if dragging {
            tr.dragging.push((id, pass));
        }
    });
}

fn register_overlay(ctx: &Context, id: Id, kind: OverlayKind, open: bool, dragging: bool) {
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| {
        let tr = d.get_temp_mut_or_default::<OverlayTracker>(tracker_key());
        tr.open.retain(|e| is_live_pass(e.pass, pass) && e.id != id);
        if open {
            tr.open.push(OverlayEntry { id, kind, pass });
        }
        tr.visible_pass = Some(pass);
        tr.dragging
            .retain(|&(eid, p)| is_live_pass(p, pass) && eid != id);
        if dragging {
            tr.dragging.push((id, pass));
        }
    });
}

pub(crate) fn unregister_overlay(ctx: &Context, id: Id) {
    ctx.data_mut(|d| {
        if let Some(mut tr) = d.get_temp::<OverlayTracker>(tracker_key()) {
            tr.open.retain(|e| e.id != id);
            tr.dragging.retain(|&(eid, _)| eid != id);
            d.insert_temp(tracker_key(), tr);
        }
    });
}

/// Returns true while any tracked `BottomSheet`, `SideSheet`, phone `Menu`, or
/// phone `ModalWindow` is open.
pub fn any_overlay_open(ctx: &Context) -> bool {
    let pass = ctx.cumulative_pass_nr();
    ctx.data(|d| d.get_temp::<OverlayTracker>(tracker_key()))
        .is_some_and(|tr| tr.open.iter().any(|e| is_live_pass(e.pass, pass)))
}

/// Returns true while any tracked sheet/menu/modal is open or still animating out.
pub fn any_overlay_visible(ctx: &Context) -> bool {
    let pass = ctx.cumulative_pass_nr();
    ctx.data(|d| d.get_temp::<OverlayTracker>(tracker_key()))
        .is_some_and(|tr| {
            tr.open.iter().any(|e| is_live_pass(e.pass, pass))
                || tr.visible_pass.is_some_and(|p| is_live_pass(p, pass))
        })
}

/// Returns true while a bottom sheet is actively being dragged or just finished a drag
/// on the current pass.
pub fn sheet_dragging(ctx: &Context) -> bool {
    let pass = ctx.cumulative_pass_nr();
    ctx.data(|d| d.get_temp::<OverlayTracker>(tracker_key()))
        .is_some_and(|tr| tr.dragging.iter().any(|&(_, p)| is_live_pass(p, pass)))
}

/// Requests closing the topmost open `Menu` overlay if one is active.
/// Returns `true` when a menu was queued to close.
pub fn request_close_top_menu(ctx: &Context) -> bool {
    let pass = ctx.cumulative_pass_nr();
    let closed = ctx.data_mut(|d| {
        let tr = d.get_temp_mut_or_default::<OverlayTracker>(tracker_key());
        tr.open.retain(|e| is_live_pass(e.pass, pass));
        if let Some(pos) = tr.open.iter().rposition(|e| e.kind == OverlayKind::Menu) {
            let entry = tr.open.remove(pos);
            if !tr.close_requests.contains(&entry.id) {
                tr.close_requests.push(entry.id);
            }
            true
        } else {
            false
        }
    });
    if closed {
        ctx.request_repaint();
    }
    closed
}

/// Requests closing the topmost open tracked overlay (sheet, modal, or menu).
/// Returns `true` when an overlay was queued to close.
pub fn request_close_top_overlay(ctx: &Context) -> bool {
    let pass = ctx.cumulative_pass_nr();
    let closed = ctx.data_mut(|d| {
        let tr = d.get_temp_mut_or_default::<OverlayTracker>(tracker_key());
        tr.open.retain(|e| is_live_pass(e.pass, pass));
        if let Some(entry) = tr.open.pop() {
            if !tr.close_requests.contains(&entry.id) {
                tr.close_requests.push(entry.id);
            }
            true
        } else {
            false
        }
    });
    if closed {
        ctx.request_repaint();
    }
    closed
}

/// Consumes a pending close request targeted at `id`.
pub(crate) fn take_close_request(ctx: &Context, id: Id) -> bool {
    ctx.data_mut(|d| {
        let Some(tr) = d.get_temp::<OverlayTracker>(tracker_key()) else {
            return false;
        };
        if !tr.close_requests.contains(&id) {
            return false;
        }
        let tr = d.get_temp_mut_or_default::<OverlayTracker>(tracker_key());
        let before = tr.close_requests.len();
        tr.close_requests.retain(|&req| req != id);
        tr.close_requests.len() != before
    })
}

/// Cancels any active drag on every `BottomSheet` so no sheet remains stuck mid-air
/// (for example when Android sends the activity into Recents).
pub fn cancel_sheet_drags(ctx: &Context) {
    crate::reset_drag_axis(ctx);
    ctx.data_mut(|d| {
        let tr = d.get_temp_mut_or_default::<OverlayTracker>(tracker_key());
        tr.cancel_gen = tr.cancel_gen.wrapping_add(1);
        tr.dragging.clear();
    });
    ctx.request_repaint();
}

fn current_cancel_gen(ctx: &Context) -> u64 {
    ctx.data(|d| d.get_temp::<OverlayTracker>(tracker_key()))
        .map_or(0, |tr| tr.cancel_gen)
}

/// Returns true while a `BottomSheet` with `id` still has live animation state.
pub(crate) fn is_sheet_active(ctx: &Context, id: Id) -> bool {
    ctx.data(|d| d.get_temp::<SheetState>(id.with("sheet-state")).is_some())
}

#[derive(Clone, Copy, Debug)]
struct DragState {
    origin: Pos2,
    in_header: bool,
    active: bool,
    last_y: f32,
    last_at: f64,
    vel_y: f32,
}

#[derive(Clone, Copy, Debug)]
struct SheetState {
    reveal: SheetSpring,
    drag: Option<DragState>,
    scroll_y: f32,
    scroll_id: Option<Id>,
    cancel_gen: u64,
    needs_scroll_reset: bool,
}

/// What a sheet reported.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SheetOutput {
    /// Closed this frame by Esc, Back, the scrim, the close button or a drag/fling.
    pub dismissed: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Edge {
    Left,
    #[default]
    Right,
}

/// A modal side sheet.
#[must_use = "call .show(ctx, &mut open, |ui| ...)"]
pub struct SideSheet {
    id: Id,
    edge: Edge,
    title: Option<String>,
    width: f32,
}

impl SideSheet {
    pub fn new(id_salt: impl egui::AsId) -> Self {
        Self {
            id: Id::new(id_salt),
            edge: Edge::Right,
            title: None,
            width: SIDE_SHEET_MAX_WIDTH,
        }
    }

    pub fn edge(mut self, edge: Edge) -> Self {
        self.edge = edge;
        self
    }

    /// A headline-small title with a close button.
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// Maximum width (never more than 400, never wider than the window less 56).
    pub fn width(mut self, w: f32) -> Self {
        self.width = w.min(SIDE_SHEET_MAX_WIDTH);
        self
    }

    pub fn show(
        self,
        ctx: &Context,
        open: &mut bool,
        content: impl FnOnce(&mut Ui),
    ) -> SheetOutput {
        let theme = Theme::get(ctx);
        let (s, motion) = (theme.scheme, theme.motion);
        let was_open = *open;
        if was_open {
            super::dialog::note_modal_open(ctx);
        }
        let pres = common::presence(
            ctx,
            self.id,
            was_open,
            motion.default_spatial,
            motion.default_effects,
        );
        if !pres.visible() {
            return SheetOutput::default();
        }
        let screen = ctx.content_rect();
        let mut out = SheetOutput::default();

        let scrim = super::dialog::scrim(ctx, self.id.with("scrim"), pres.alpha());
        if was_open && (scrim.clicked() || take_close_request(ctx, self.id)) {
            out.dismissed = true;
        }

        let w = self.width.min(screen.width() - 56.0).max(240.0);
        let t = pres.spatial.min(1.0);
        let hidden = (1.0 - t) * w;
        let (x, radii) = match self.edge {
            Edge::Right => (
                screen.right() - w + hidden,
                Radii::sides(shape::EXTRA_LARGE, 0.0),
            ),
            Edge::Left => (
                screen.left() - hidden,
                Radii::sides(0.0, shape::EXTRA_LARGE),
            ),
        };
        let rect = Rect::from_min_size(pos2(x, screen.top()), vec2(w, screen.height()));
        let id = self.id;
        let title = self.title;
        let mut close_clicked = false;
        Area::new(id.with("sheet"))
            .fade_in(false)
            .order(Order::Tooltip)
            .fixed_pos(rect.min)
            .constrain(false)
            .interactable(true)
            .show(ctx, |ui| {
                let (r, _) = ui.allocate_exact_size(rect.size(), Sense::hover());
                if theme.glass.is_some() {
                    // Liquid Glass: an inset glass panel, its corners concentric
                    // with the window's.
                    crate::glass::Glass::new(r.shrink(8.0))
                        .squircle(crate::glass::SHEET_RADIUS - 8.0)
                        .large(true)
                        .paint(ui.painter());
                } else {
                    paint::shadow(ui.painter(), r, radii, Elevation::Level1);
                    paint::container(
                        ui.painter(),
                        r,
                        radii,
                        s.surface_container_low,
                        Stroke::NONE,
                    );
                }
                ui.interact(r, id.with("sheet-bg"), Sense::click());
                let run_inner = |ui: &mut Ui| {
                    let mut inner = r.shrink2(vec2(24.0, 24.0));
                    if let Some(title) = &title {
                        // On glass the title is the glass's own monochrome label.
                        let ink = if theme.glass.is_some() {
                            crate::glass::label(&theme)
                        } else {
                            s.on_surface
                        };
                        let g = common::line(
                            ui.painter(),
                            title,
                            TypeRole::HeadlineSmall.style(),
                            ink,
                            inner.width() - 56.0,
                        );
                        ui.painter()
                            .galley(pos2(inner.left(), inner.top() + 4.0), g, ink);
                        let btn = Rect::from_min_size(
                            pos2(inner.right() - 40.0, inner.top()),
                            vec2(40.0, 40.0),
                        );
                        let resp = ui
                            .scope_builder(UiBuilder::new().max_rect(btn), |ui| {
                                ui.add(
                                    IconButton::new(Icon::Close)
                                        .size(Size::S)
                                        .style(Style::Standard)
                                        .tooltip(nikgob_core::i18n::common().close)
                                        .id_salt("sheet-close"),
                                )
                            })
                            .inner;
                        close_clicked = resp.clicked();
                        inner.min.y += 56.0;
                    }
                    let mut child = ui.new_child(UiBuilder::new().max_rect(inner));
                    child.set_clip_rect(r.intersect(ui.clip_rect()));
                    content(&mut child);
                };
                if theme.glass.is_some() {
                    crate::glass::with_glass_scope(ctx, || run_inner(ui));
                } else {
                    run_inner(ui);
                }
            });
        if was_open
            && !out.dismissed
            && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape))
        {
            out.dismissed = true;
        }
        if was_open && close_clicked {
            out.dismissed = true;
        }
        if out.dismissed {
            *open = false;
        }
        register_overlay(ctx, self.id, OverlayKind::Sheet, *open, false);
        out
    }
}

/// A modal bottom sheet with spring physics, velocity-handoff drag/fling
/// dismissal from the handle, header, or top of scrollable content, and
/// overlay-tracker integration.
#[must_use = "call .show(ctx, &mut open, |ui| ...)"]
pub struct BottomSheet {
    id: Id,
    height: Option<f32>,
    max_width: f32,
    header_height: f32,
    scrollable: bool,
    escape: bool,
    pad_x: f32,
    pad_top: f32,
    pad_bottom: f32,
    surface: Option<Color32>,
    kind: OverlayKind,
    external_scroll: Option<Id>,
}

impl BottomSheet {
    pub fn new(id_salt: impl egui::AsId) -> Self {
        Self::with_id(Id::new(id_salt))
    }

    /// Creates a bottom sheet with an already-hashed persistent [`Id`].
    pub fn with_id(id: Id) -> Self {
        Self {
            id,
            height: None,
            max_width: BOTTOM_SHEET_MAX_WIDTH,
            header_height: 0.0,
            scrollable: true,
            escape: true,
            pad_x: 24.0,
            pad_top: 8.0,
            pad_bottom: 16.0,
            surface: None,
            kind: OverlayKind::Sheet,
            external_scroll: None,
        }
    }

    /// Sheet height (default: 60 % of the window, at most 560).
    pub fn height(mut self, h: f32) -> Self {
        self.height = Some(h);
        self
    }

    pub fn max_width(mut self, w: f32) -> Self {
        self.max_width = w;
        self
    }

    /// Extra header height below the drag handle where downward swipes always
    /// pull the sheet regardless of body scroll position.
    pub fn header_height(mut self, h: f32) -> Self {
        self.header_height = h.max(0.0);
        self
    }

    /// Whether the sheet wraps its content in a vertical scroll area coordinated
    /// with swipe-down dismissal (default: `true`).
    pub fn scrollable(mut self, scrollable: bool) -> Self {
        self.scrollable = scrollable;
        self
    }

    /// Whether Escape dismisses the sheet (default: `true`).
    pub fn escape(mut self, escape: bool) -> Self {
        self.escape = escape;
        self
    }

    /// Custom horizontal and bottom content padding inside the sheet.
    pub fn padding(mut self, x: f32, bottom: f32) -> Self {
        self.pad_x = x.max(0.0);
        self.pad_bottom = bottom.max(0.0);
        self
    }

    /// Custom top gap between the drag handle strip and the content body.
    pub(crate) fn top_gap(mut self, gap: f32) -> Self {
        self.pad_top = gap.max(0.0);
        self
    }

    /// Override the Material surface fill color (default: `surface_container_low`).
    pub fn surface(mut self, color: Color32) -> Self {
        self.surface = Some(color);
        self
    }

    pub(crate) fn overlay_kind(mut self, kind: OverlayKind) -> Self {
        self.kind = kind;
        self
    }

    /// Associates a caller-owned vertical `ScrollArea` (by its persistent `Id`)
    /// so body swipe-down triggers when that scroll area is at `offset.y <= 1.0`.
    pub fn external_scroll(mut self, scroll_id: Id) -> Self {
        self.external_scroll = Some(scroll_id);
        self
    }

    /// Resets the sheet's spring to closed so the next opening slides up from 0.
    pub fn rewind(ctx: &Context, id: Id) {
        let key = id.with("sheet-state");
        ctx.data_mut(|d| {
            d.remove::<SheetState>(key);
        });
    }

    /// Starts sliding `id` closed immediately and unregisters it from the open
    /// overlay stack (for action sheets that close right after picking an item).
    pub(crate) fn begin_close(ctx: &Context, id: Id) {
        let key = id.with("sheet-state");
        let now = anim::now(ctx);
        let close_spring = Theme::get(ctx).motion.default_spatial.without_bounce();
        ctx.data_mut(|d| {
            if let Some(mut st) = d.get_temp::<SheetState>(key) {
                st.drag = None;
                if st.reveal.target() > 0.001 {
                    st.reveal.go(0.0, close_spring, now);
                }
                d.insert_temp(key, st);
            }
        });
        unregister_overlay(ctx, id);
        ctx.request_repaint();
    }

    pub fn show(
        self,
        ctx: &Context,
        open: &mut bool,
        content: impl FnOnce(&mut Ui),
    ) -> SheetOutput {
        self.show_rect(ctx, open, |ui, _| content(ui))
    }

    /// Draws the sheet, passing the inner content `Rect` to `content`.
    pub fn show_rect(
        self,
        ctx: &Context,
        open: &mut bool,
        content: impl FnOnce(&mut Ui, Rect),
    ) -> SheetOutput {
        let theme = Theme::get(ctx);
        let s = theme.scheme;
        let now = anim::now(ctx);
        let open_spring = anim::effective(ctx, theme.motion.default_spatial);
        let close_spring = theme.motion.default_spatial.without_bounce();
        let was_open = *open;
        let state_key = self.id.with("sheet-state");
        let cancel_gen = current_cancel_gen(ctx);

        let existing = ctx.data(|d| d.get_temp::<SheetState>(state_key));
        let mut st = match existing {
            Some(st) => st,
            None => {
                if !was_open {
                    let _ = take_close_request(ctx, self.id);
                    return SheetOutput::default();
                }
                let mut reveal = SheetSpring::at(0.0);
                reveal.go(1.0, open_spring, now);
                SheetState {
                    reveal,
                    drag: None,
                    scroll_y: 0.0,
                    scroll_id: None,
                    cancel_gen,
                    needs_scroll_reset: true,
                }
            }
        };

        // Cancel any in-flight drag when the host requested gesture cancellation
        // (e.g. Android Recents / background).
        if st.cancel_gen != cancel_gen {
            st.cancel_gen = cancel_gen;
            if let Some(d) = st.drag.take()
                && d.active
            {
                let dst = if was_open { 1.0 } else { 0.0 };
                let sp = if was_open { open_spring } else { close_spring };
                st.reveal.go(dst, sp, now);
            }
        }

        if !was_open {
            st.drag = None;
        }
        // Drive open/close target when not being held by a pointer.
        if was_open && st.drag.is_none() && st.reveal.target() <= 0.001 {
            st.reveal.go(1.0, open_spring, now);
            st.needs_scroll_reset = true;
        } else if !was_open && st.drag.is_none() && st.reveal.target() > 0.001 {
            st.reveal.go(0.0, close_spring, now);
        }

        let k_raw = st.reveal.value(now);
        if !was_open && st.reveal.target() <= 0.001 && k_raw <= 0.004 {
            ctx.data_mut(|d| d.remove::<SheetState>(state_key));
            unregister_overlay(ctx, self.id);
            let _ = take_close_request(ctx, self.id);
            return SheetOutput::default();
        }
        if !st.reveal.settled(now) || st.drag.is_some() {
            ctx.request_repaint();
        }

        let screen = ctx.content_rect();
        let ime = crate::ime_bottom(ctx);
        let safe_bottom = bottom_inset(ctx);
        let floor = screen.bottom() - ime;
        let max_h = (floor - screen.top() - 24.0).max(120.0);
        let base_h = self
            .height
            .unwrap_or_else(|| (screen.height() * 0.6).min(560.0));
        let extra_bottom = if ime > 0.0 { 0.0 } else { safe_bottom };
        let h = (base_h + extra_bottom).min(max_h).max(120.0);
        let w = self.max_width.min(screen.width());
        let k_visual = k_raw.clamp(0.0, 1.04);
        let shown = k_raw.clamp(0.0, 1.0);
        let top = (floor - h * k_visual).max(screen.top() + 8.0);
        let left = screen.center().x - w * 0.5;
        let visible_rect = Rect::from_min_size(pos2(left, top), vec2(w, h));
        // Skirt extends past the screen bottom so expressive spring overshoot or
        // IME transitions never expose a gap below the sheet.
        let panel_rect = Rect::from_min_max(
            pos2(left, top),
            pos2(left + w, (screen.bottom() + 40.0).max(top + 40.0)),
        );

        let mut out = SheetOutput::default();
        if was_open {
            super::dialog::note_modal_open(ctx);
        }
        if was_open && take_close_request(ctx, self.id) {
            out.dismissed = true;
        }

        let id = self.id;
        let scrim_id = id.with("scrim");
        let sheet_id = id.with("sheet");
        if was_open {
            ctx.move_to_top(LayerId::new(Order::Foreground, scrim_id));
            ctx.move_to_top(LayerId::new(Order::Foreground, sheet_id));
        }

        // Scrim on Order::Foreground with opacity proportional to open fraction.
        let scrim_color = crate::glass::surface::scrim(&theme, shown)
            .unwrap_or_else(|| s.scrim_overlay().gamma_multiply(shown));
        let scrim_resp = Area::new(scrim_id)
            .fade_in(false)
            .order(Order::Foreground)
            .fixed_pos(screen.min)
            .constrain(false)
            .interactable(was_open)
            .show(ctx, |ui| {
                let (rect, resp) = ui.allocate_exact_size(screen.size(), Sense::click_and_drag());
                ui.painter().rect_filled(rect, 0.0, scrim_color);
                resp
            })
            .inner;
        if was_open && scrim_resp.clicked() {
            out.dismissed = true;
        }

        let radii = Radii::top(shape::EXTRA_LARGE);
        let fill = self.surface.unwrap_or(s.surface_container_low);
        let scrollable = self.scrollable;
        let pad_x = self.pad_x;
        let pad_top = self.pad_top;
        let pad_bottom = self.pad_bottom + extra_bottom;
        let header_height = self.header_height;
        let external_scroll = self.external_scroll;
        let mut ended_drag = false;

        Area::new(sheet_id)
            .fade_in(false)
            .order(Order::Foreground)
            .fixed_pos(panel_rect.min)
            .constrain(false)
            .interactable(was_open)
            .show(ctx, |ui| {
                let (r, _) = ui.allocate_exact_size(panel_rect.size(), Sense::hover());
                if theme.glass.is_some() {
                    let panel = Rect::from_min_max(
                        r.min + vec2(8.0, 0.0),
                        r.max + vec2(-8.0, crate::glass::SHEET_RADIUS),
                    );
                    crate::glass::Glass::new(panel)
                        .squircle(crate::glass::SHEET_RADIUS)
                        .large(true)
                        .paint(ui.painter());
                } else {
                    paint::shadow(ui.painter(), r, radii, Elevation::Level1);
                    paint::container(ui.painter(), r, radii, fill, Stroke::NONE);
                }
                ui.interact(r, id.with("sheet-bg"), Sense::click());

                let strip = Rect::from_min_size(r.min, vec2(w, HANDLE_H));
                let grab_id = id.with("grab");
                let grab = ui.interact(strip, grab_id, Sense::drag());
                let header_bottom = r.top() + HANDLE_H + pad_top + header_height;

                // Determine active scroll offset for the scroll-vs-drag arbiter.
                let scroll_salt = id.with("body-scroll");
                let inner_rect = Rect::from_min_max(
                    pos2(r.left() + pad_x, r.top() + HANDLE_H + pad_top),
                    pos2(r.right() - pad_x, (visible_rect.bottom() - pad_bottom).max(r.top() + HANDLE_H + pad_top + 1.0)),
                );
                let body_salt = id.with("sheet-body");
                let own_scroll_id = if scrollable {
                    st.scroll_id.or_else(|| Some(ui.id().with(body_salt).with(scroll_salt)))
                } else {
                    external_scroll
                };
                if !scrollable
                    && let Some(ext_id) = external_scroll
                {
                    let ext_y = egui::containers::scroll_area::State::load(ctx, ext_id)
                        .map_or(0.0, |state| state.offset.y);
                    st.scroll_y = ext_y;
                }
                let own_scroll_drag_id = own_scroll_id.map(|sid| sid.with("area"));

                // Pointer-level scroll-vs-drag arbiter: swipe down from handle,
                // header, OR anywhere on the body when `scroll_y <= 1.0`.
                let (pressed, down, press_origin, pos, latest, pvy) = ctx.input(|i| {
                    (
                        i.pointer.primary_pressed(),
                        i.pointer.primary_down(),
                        i.pointer.press_origin(),
                        i.pointer.interact_pos(),
                        i.pointer.latest_pos(),
                        i.pointer.velocity().y,
                    )
                });
                if was_open
                    && pressed
                    && let Some(origin) = press_origin
                    && visible_rect.contains(origin)
                {
                    let in_header = origin.y < header_bottom;
                    if in_header || st.scroll_y <= 1.0 {
                        st.drag = Some(DragState {
                            origin,
                            in_header,
                            active: false,
                            last_y: 0.0,
                            last_at: now,
                            vel_y: 0.0,
                        });
                    }
                }
                if let Some(mut d) = st.drag {
                    let delta = pos.or(latest).map_or(vec2(0.0, d.last_y), |p| p - d.origin);
                    let mut cancelled = false;
                    let other_control_drag = !d.active
                        && (crate::is_control_drag(ctx)
                            || ctx.dragged_id().is_some_and(|did| {
                                Some(did) != own_scroll_drag_id && did != grab_id
                            }));
                    if !d.active {
                        if !d.in_header && (other_control_drag || crate::is_horizontal_drag(ctx)) {
                            cancelled = true;
                        } else if d.in_header
                            && delta.y > DEAD_ZONE
                            && delta.y >= delta.x.abs() * 0.85
                        {
                            d.active = true;
                        } else if !d.in_header
                            && st.scroll_y <= 1.0
                            && delta.y > DEAD_ZONE
                            && delta.y > delta.x.abs() * 1.1
                        {
                            d.active = true;
                        } else if !d.in_header
                            && (delta.y < -DEAD_ZONE
                                || delta.x.abs() > DEAD_ZONE
                                || (st.scroll_y > 1.0 && delta.y > DEAD_ZONE))
                        {
                            cancelled = true;
                        }
                    }
                    if d.active && !cancelled {
                        crate::set_control_drag(ctx);
                        if let Some(ext_id) = external_scroll {
                            crate::halt_scroll_momentum(ctx, ext_id);
                        }
                        let dt = (now - d.last_at) as f32;
                        if dt > 1e-4 && (delta.y - d.last_y).abs() > 1e-4 {
                            let v = (delta.y - d.last_y) / dt;
                            d.vel_y = if dt > 0.08 {
                                v
                            } else {
                                d.vel_y * 0.45 + v * 0.55
                            };
                            d.last_y = delta.y;
                            d.last_at = now;
                        } else if dt > 0.10 {
                            d.vel_y = 0.0;
                        }
                        let next_k = (1.0 - delta.y.max(0.0) / h.max(1.0)).clamp(0.0, 1.0);
                        st.reveal.hold(next_k, now);
                        ctx.request_repaint();
                    }
                    if down && !cancelled {
                        st.drag = Some(d);
                    } else {
                        st.drag = None;
                        if d.active && !cancelled {
                            ended_drag = true;
                            let vy = if now - d.last_at <= 0.12 && d.vel_y.abs() > pvy.abs() {
                                d.vel_y
                            } else {
                                pvy
                            };
                            let at = st.reveal.value(now).clamp(0.0, 1.0);
                            let v = -vy / h.max(1.0);
                            let dismiss = at < DISMISS_AT || vy > FLING_VELOCITY;
                            if dismiss {
                                st.reveal.release(at, v, 0.0, close_spring, now);
                                out.dismissed = true;
                            } else {
                                st.reveal.release(at, v, 1.0, open_spring, now);
                            }
                            ctx.request_repaint();
                        }
                    }
                }
                let dragging_sheet = st.drag.is_some_and(|d| d.active);
                set_sheet_dragging(ctx, id, dragging_sheet || ended_drag);

                // Drag handle pill.
                let handle_c = pos2(r.center().x, r.top() + HANDLE_H * 0.5);
                let handle_alpha = if dragging_sheet
                    || (!crate::suppress_hover(ctx) && grab.hovered())
                    || grab.dragged()
                {
                    0.95
                } else {
                    0.4
                };
                let handle_ink = if theme.glass.is_some() {
                    crate::glass::label_variant(&theme)
                } else {
                    s.on_surface_variant
                };
                paint::container(
                    ui.painter(),
                    Rect::from_center_size(handle_c, vec2(36.0, 4.0)),
                    Radii::all(shape::FULL),
                    common::fade(handle_ink, handle_alpha),
                    Stroke::NONE,
                );
                grab.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Drag to dismiss")
                });

                let mut child = ui.new_child(UiBuilder::new().max_rect(inner_rect).id_salt(body_salt));
                child.set_clip_rect(inner_rect.intersect(screen));

                let run_content = |cui: &mut Ui| {
                    if scrollable {
                        let reset = std::mem::take(&mut st.needs_scroll_reset);
                        let allow_drag = !dragging_sheet;
                        let so = crate::vertical_scroll(cui, scroll_salt, reset, allow_drag).show(
                            cui,
                            |ui| {
                                content(ui, inner_rect);
                            },
                        );
                        st.scroll_id = Some(so.id);
                        let pin_watching = st.drag.is_some_and(|d| !d.active)
                            && crate::drag_axis(ctx) == crate::DragAxis::Undecided;
                        if !pin_watching {
                            st.scroll_y = so.state.offset.y;
                        }
                    } else {
                        st.needs_scroll_reset = false;
                        content(cui, inner_rect);
                    }
                };
                if theme.glass.is_some() {
                    crate::glass::with_glass_scope(ctx, || run_content(&mut child));
                } else {
                    run_content(&mut child);
                }
            });

        if was_open
            && self.escape
            && !out.dismissed
            && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape))
        {
            out.dismissed = true;
        }

        if out.dismissed {
            *open = false;
            st.drag = None;
            if st.reveal.target() > 0.001 {
                st.reveal.go(0.0, close_spring, now);
            }
            ctx.request_repaint();
        }

        let dragging_now = st.drag.is_some_and(|d| d.active) || ended_drag;
        ctx.data_mut(|d| d.insert_temp(state_key, st));
        register_overlay(ctx, self.id, self.kind, *open, dragging_now);
        out
    }
}

/// The container of a supporting pane (360 / 412 wide on large windows): a
/// `surface-container-low` rounded rectangle filling the available space,
/// with the content inset by `padding`. It draws no overlay.
#[must_use = "call .show(ui, |ui| ...)"]
pub struct SupportingPane {
    radius: f32,
    padding: f32,
}

impl SupportingPane {
    pub fn new() -> Self {
        Self {
            radius: shape::EXTRA_LARGE,
            padding: 16.0,
        }
    }

    pub fn radius(mut self, r: f32) -> Self {
        self.radius = r;
        self
    }

    pub fn padding(mut self, p: f32) -> Self {
        self.padding = p;
        self
    }

    pub fn show<R>(self, ui: &mut Ui, content: impl FnOnce(&mut Ui) -> R) -> R {
        let theme = Theme::get(ui.ctx());
        let rect = ui.available_rect_before_wrap();
        if let Some(ct) = crate::glass::surface::card(&theme, 0, false) {
            paint::container(
                ui.painter(),
                rect,
                Radii::all(self.radius.min(ct.radius)),
                ct.fill,
                ct.stroke,
            );
        } else {
            paint::container(
                ui.painter(),
                rect,
                Radii::all(self.radius),
                theme.scheme.surface_container_low,
                Stroke::NONE,
            );
        }
        let inner = rect.shrink(self.padding);
        let mut child = ui.new_child(UiBuilder::new().max_rect(inner));
        child.set_clip_rect(rect.intersect(ui.clip_rect()));
        let r = content(&mut child);
        ui.advance_cursor_after_rect(rect);
        r
    }
}

impl Default for SupportingPane {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, PointerButton, RawInput};

    fn test_ctx() -> Context {
        let ctx = Context::default();
        let mut fonts = egui::FontDefinitions::default();
        crate::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        crate::icons::install(&ctx);
        Theme::default().install(&ctx);
        crate::set_phone(&ctx, true);
        ctx
    }

    const SCREEN: Rect = Rect {
        min: Pos2::ZERO,
        max: Pos2 { x: 392.0, y: 852.0 },
    };

    fn press(pos: Pos2) -> Vec<Event> {
        vec![
            Event::PointerMoved(pos),
            Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
        ]
    }

    fn release(pos: Pos2) -> Vec<Event> {
        vec![Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed: false,
            modifiers: Modifiers::NONE,
        }]
    }

    fn step_sheet(
        ctx: &Context,
        id: &str,
        height: f32,
        open: &mut bool,
        t: &mut f64,
        dt: f64,
        events: Vec<Event>,
        body_height: f32,
    ) -> SheetOutput {
        *t += dt;
        let mut out = SheetOutput::default();
        let mut done = ctx.run_ui(
            RawInput {
                screen_rect: Some(SCREEN),
                time: Some(*t),
                events,
                ..Default::default()
            },
            |ui| {
                crate::update_drag_axis(ui.ctx(), 6.0);
                out = BottomSheet::new(id)
                    .height(height)
                    .max_width(SCREEN.width())
                    .show(ui.ctx(), open, |ui| {
                        let _ = ui.allocate_exact_size(
                            vec2(ui.available_width(), body_height),
                            Sense::hover(),
                        );
                    });
            },
        );
        done.textures_delta.clear();
        out
    }

    #[test]
    fn swipe_down_from_content_body_at_top_dismisses_sheet() {
        let ctx = test_ctx();
        let mut open = true;
        let mut t = 0.0;
        let h = 400.0;

        // Open and let the spring settle.
        for _ in 0..40 {
            step_sheet(&ctx, "body-drag", h, &mut open, &mut t, 0.025, Vec::new(), 1200.0);
        }
        assert!(open);
        assert!(any_overlay_open(&ctx));

        // Start drag well below the handle strip, directly on the scrollable body (scroll_y == 0).
        let start = pos2(196.0, SCREEN.bottom() - h + 180.0);
        step_sheet(&ctx, "body-drag", h, &mut open, &mut t, 0.05, press(start), 1200.0);
        // Drag down slowly past 35% of sheet height (~150 dp).
        step_sheet(
            &ctx,
            "body-drag",
            h,
            &mut open,
            &mut t,
            0.05,
            vec![Event::PointerMoved(pos2(196.0, start.y + 40.0))],
            1200.0,
        );
        step_sheet(
            &ctx,
            "body-drag",
            h,
            &mut open,
            &mut t,
            0.05,
            vec![Event::PointerMoved(pos2(196.0, start.y + 150.0))],
            1200.0,
        );
        let out = step_sheet(
            &ctx,
            "body-drag",
            h,
            &mut open,
            &mut t,
            0.05,
            release(pos2(196.0, start.y + 150.0)),
            1200.0,
        );
        assert!(out.dismissed, "pulling body down past threshold must dismiss");
        assert!(!open);
    }

    #[test]
    fn downward_fling_dismisses_even_on_short_drag() {
        let ctx = test_ctx();
        let mut open = true;
        let mut t = 0.0;
        let h = 420.0;

        for _ in 0..40 {
            step_sheet(&ctx, "fling-sheet", h, &mut open, &mut t, 0.025, Vec::new(), 200.0);
        }
        assert!(open);

        // Short 48 dp swipe in 0.032 s (~1500 dp/s > FLING_VELOCITY).
        let start = pos2(196.0, SCREEN.bottom() - h + 120.0);
        step_sheet(&ctx, "fling-sheet", h, &mut open, &mut t, 0.016, press(start), 200.0);
        step_sheet(
            &ctx,
            "fling-sheet",
            h,
            &mut open,
            &mut t,
            0.016,
            vec![Event::PointerMoved(pos2(196.0, start.y + 24.0))],
            200.0,
        );
        step_sheet(
            &ctx,
            "fling-sheet",
            h,
            &mut open,
            &mut t,
            0.016,
            vec![Event::PointerMoved(pos2(196.0, start.y + 48.0))],
            200.0,
        );
        let out = step_sheet(
            &ctx,
            "fling-sheet",
            h,
            &mut open,
            &mut t,
            0.016,
            release(pos2(196.0, start.y + 48.0)),
            200.0,
        );
        assert!(out.dismissed, "fast downward fling must dismiss sheet");
        assert!(!open);
    }

    #[test]
    fn short_slow_drag_springs_back_open() {
        let ctx = test_ctx();
        let mut open = true;
        let mut t = 0.0;
        let h = 420.0;

        for _ in 0..40 {
            step_sheet(&ctx, "spring-back", h, &mut open, &mut t, 0.025, Vec::new(), 200.0);
        }
        let start = pos2(196.0, SCREEN.bottom() - h + 100.0);
        step_sheet(&ctx, "spring-back", h, &mut open, &mut t, 0.1, press(start), 200.0);
        step_sheet(
            &ctx,
            "spring-back",
            h,
            &mut open,
            &mut t,
            0.1,
            vec![Event::PointerMoved(pos2(196.0, start.y + 24.0))],
            200.0,
        );
        // Pause briefly so velocity decays, then release well above dismiss threshold.
        step_sheet(
            &ctx,
            "spring-back",
            h,
            &mut open,
            &mut t,
            0.15,
            vec![Event::PointerMoved(pos2(196.0, start.y + 24.0))],
            200.0,
        );
        let out = step_sheet(
            &ctx,
            "spring-back",
            h,
            &mut open,
            &mut t,
            0.05,
            release(pos2(196.0, start.y + 24.0)),
            200.0,
        );
        assert!(!out.dismissed);
        assert!(open);
    }

    #[test]
    fn overlay_tracker_closes_top_sheet_on_request() {
        let ctx = test_ctx();
        let mut open = true;
        let mut t = 0.0;

        step_sheet(&ctx, "tracked", 360.0, &mut open, &mut t, 0.05, Vec::new(), 200.0);
        assert!(any_overlay_open(&ctx));
        assert!(request_close_top_overlay(&ctx));
        assert!(!any_overlay_open(&ctx));

        let out = step_sheet(&ctx, "tracked", 360.0, &mut open, &mut t, 0.05, Vec::new(), 200.0);
        assert!(out.dismissed);
        assert!(!open);
    }

    #[test]
    fn cancel_sheet_drags_clears_active_drag_cleanly() {
        let ctx = test_ctx();
        let mut open = true;
        let mut t = 0.0;
        let h = 400.0;

        for _ in 0..40 {
            step_sheet(&ctx, "cancel-drag", h, &mut open, &mut t, 0.025, Vec::new(), 200.0);
        }
        let start = pos2(196.0, SCREEN.bottom() - h + 100.0);
        step_sheet(&ctx, "cancel-drag", h, &mut open, &mut t, 0.016, press(start), 200.0);
        step_sheet(
            &ctx,
            "cancel-drag",
            h,
            &mut open,
            &mut t,
            0.016,
            vec![Event::PointerMoved(pos2(196.0, start.y + 80.0))],
            200.0,
        );
        assert!(sheet_dragging(&ctx));

        cancel_sheet_drags(&ctx);
        step_sheet(&ctx, "cancel-drag", h, &mut open, &mut t, 0.016, Vec::new(), 200.0);
        assert!(!sheet_dragging(&ctx));
        assert!(open);
    }

    #[test]
    fn scrolled_body_scrolls_back_up_instead_of_dismissing() {
        let ctx = test_ctx();
        let mut open = true;
        let mut t = 0.0;
        let h = 400.0;

        for _ in 0..40 {
            step_sheet(&ctx, "scrolled-body", h, &mut open, &mut t, 0.025, Vec::new(), 1600.0);
        }

        // Scroll body down (swipe finger upward).
        let mid = pos2(196.0, SCREEN.bottom() - h + 200.0);
        step_sheet(&ctx, "scrolled-body", h, &mut open, &mut t, 0.05, press(mid), 1600.0);
        step_sheet(
            &ctx,
            "scrolled-body",
            h,
            &mut open,
            &mut t,
            0.05,
            vec![Event::PointerMoved(pos2(196.0, mid.y - 20.0))],
            1600.0,
        );
        step_sheet(
            &ctx,
            "scrolled-body",
            h,
            &mut open,
            &mut t,
            0.05,
            vec![Event::PointerMoved(pos2(196.0, mid.y - 160.0))],
            1600.0,
        );
        step_sheet(
            &ctx,
            "scrolled-body",
            h,
            &mut open,
            &mut t,
            0.05,
            release(pos2(196.0, mid.y - 160.0)),
            1600.0,
        );
        // Let momentum settle.
        for _ in 0..20 {
            step_sheet(&ctx, "scrolled-body", h, &mut open, &mut t, 0.05, Vec::new(), 1600.0);
        }
        let scrolled_y = ctx
            .data(|d| d.get_temp::<SheetState>(Id::new("scrolled-body").with("sheet-state")))
            .expect("sheet state")
            .scroll_y;
        assert!(scrolled_y > 50.0, "body should be scrolled down: {scrolled_y}");

        // Now swipe down on the scrolled body: should scroll up, NOT dismiss the sheet.
        step_sheet(&ctx, "scrolled-body", h, &mut open, &mut t, 0.05, press(mid), 1600.0);
        step_sheet(
            &ctx,
            "scrolled-body",
            h,
            &mut open,
            &mut t,
            0.05,
            vec![Event::PointerMoved(pos2(196.0, mid.y + 80.0))],
            1600.0,
        );
        let out = step_sheet(
            &ctx,
            "scrolled-body",
            h,
            &mut open,
            &mut t,
            0.05,
            release(pos2(196.0, mid.y + 80.0)),
            1600.0,
        );
        assert!(!out.dismissed, "downward swipe on scrolled body must not dismiss");
        assert!(open);
    }

    #[test]
    fn side_sheet_consumes_escape_after_inner_content() {
        let ctx = test_ctx();
        Theme::default().with_reduced_motion(true).install(&ctx);
        let esc = || {
            vec![Event::Key {
                key: Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            }]
        };
        let mut t = 0.0;
        let mut step = |open: &mut bool, events: Vec<Event>, swallow_esc: bool| {
            t += 0.1;
            let mut out = SheetOutput::default();
            let mut ran = ctx.run_ui(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 700.0))),
                    time: Some(t),
                    events,
                    ..Default::default()
                },
                |ui| {
                    out = SideSheet::new("esc-order-side").show(ui.ctx(), open, |ui| {
                        if swallow_esc {
                            let _ = ui.ctx().input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
                        }
                    });
                },
            );
            ran.textures_delta.clear();
            out
        };

        let mut open = true;
        step(&mut open, vec![], false);
        step(&mut open, vec![], false);

        let inner = step(&mut open, esc(), true);
        assert!(!inner.dismissed);
        assert!(open);

        let outer = step(&mut open, esc(), false);
        assert!(outer.dismissed);
        assert!(!open);
    }
}
