//! The queue as a sheet over the player (Metrolist's queue): two heights
//! (most of the screen, or all but its top), dragged by its handle between
//! them or down to close. Its head names what plays, with «Сохранить как
//! плейлист» and «Очистить»; the song playing first, then what comes, each
//! with its handle to move it and a swipe to the left to take it out.

use std::collections::HashMap;
use std::time::Duration;

use egui::{Area, Context, Id, Order, Pos2, Rect, Sense, Stroke, pos2, vec2};
use nikgob_md3e::components::paint::{self, Radii};
use nikgob_md3e::components::{IconButton, Style, TextInputDialog, TextInputResult, anim};
use nikgob_md3e::tokens::Elevation;
use nikgob_md3e::{Icon, Theme, TypeRole};
use nikgob_view::{Command, Route, TrackRow, ViewState};

use nikgob_core::i18n::{Locale, common_in, mobile_in};

use crate::gesture::{self, Sprung};
use crate::rows::{self, Look, ROW_H};
use crate::text;
use nikgob_motion::{Animated, Spring};

/// The sheet's heights, as parts of the screen.
const LOW: f32 = 0.62;
const HIGH: f32 = 0.92;
const HANDLE_H: f32 = 28.0;
const HEAD_H: f32 = 60.0;
const HEAD_BUTTON: f32 = 48.0;
/// Edge zone (dp) inside the queue list where dragging triggers gentle auto-scroll.
const AUTO_SCROLL_ZONE: f32 = 48.0;
/// Max edge auto-scroll speed (dp/s).
const AUTO_SCROLL_SPEED: f32 = 360.0;
/// Seconds the inline Clear Queue confirmation stays armed before reverting.
const CLEAR_CONFIRM_S: f64 = 4.5;

#[derive(Clone, Copy, Debug)]
struct Reorder {
    entry: u64,
    from: usize,
    is_current: bool,
    /// Pointer offset from the grabbed row's vertical center so the card never jumps on pickup.
    grab_offset_y: f32,
    /// Current pointer y in screen coordinates.
    y: f32,
}

#[derive(Clone, Copy, Debug)]
struct PendingDrop {
    from: usize,
    to: usize,
    at: f64,
}

#[derive(Clone, Copy, Debug)]
struct SheetDrag {
    origin: egui::Pos2,
    from: f32,
    in_header: bool,
    active: bool,
    last_y: f32,
    last_at: f64,
    vel_y: f32,
}

#[derive(Clone, Copy, Debug)]
enum ExternalDrag {
    Moving(f32),
    Released { dy: f32, vel_y: f32, open: bool },
}

pub struct QueueSheet {
    height: Sprung,
    open: bool,
    sheet_drag: Option<SheetDrag>,
    external_drag: Option<ExternalDrag>,
    last_screen_h: f32,
    last_now: f64,
    last_spring: Spring,
    scroll_y: f32,
    auto_scroll_target: Option<f32>,
    /// A fresh open still owes the list the offset that puts the current
    /// track at the top of its viewport: the played history sits above it.
    focus_current: bool,
    reorder: Option<Reorder>,
    pending_drop: Option<PendingDrop>,
    shifts: HashMap<u64, Sprung>,
    prev_y: HashMap<u64, f32>,
    last_order: Vec<u64>,
    naming: bool,
    name: String,
    /// Deadline (`anim::now`) while the header shows an inline Clear Queue confirmation.
    clear_confirm_until: Option<f64>,
}

impl Default for QueueSheet {
    fn default() -> Self {
        Self {
            height: Sprung::at(0.0),
            open: false,
            sheet_drag: None,
            external_drag: None,
            last_screen_h: 800.0,
            last_now: 0.0,
            last_spring: Spring::new(0.85, 380.0),
            scroll_y: 0.0,
            auto_scroll_target: None,
            focus_current: false,
            reorder: None,
            pending_drop: None,
            shifts: HashMap::new(),
            prev_y: HashMap::new(),
            last_order: Vec::new(),
            naming: false,
            name: String::new(),
            clear_confirm_until: None,
        }
    }
}

/// The stop a sheet let go at `at` (part of the screen) moving at `v`
/// (parts per second, up positive) settles on: a fling goes to the next
/// stop its way (down from the lower one closes), past a stop it is
/// still at ([`AT_STOP`]: one pulled a little off its stop and flung goes
/// on, not back to where it was); else the nearest.
pub fn stop_for(at: f32, v: f32) -> f32 {
    const FLING: f32 = 0.45;
    let stops = [0.0, LOW, HIGH];
    if v > FLING {
        stops.into_iter().find(|s| *s > at + AT_STOP).unwrap_or(HIGH)
    } else if v < -FLING {
        stops.into_iter().rev().find(|s| *s < at - AT_STOP).unwrap_or(0.0)
    } else {
        stops.into_iter().min_by(|a, b| (a - at).abs().total_cmp(&(b - at).abs())).unwrap_or(0.0)
    }
}

/// A stop this near where the sheet was let go is the one it is at.
const AT_STOP: f32 = 0.05;

/// Where a row moved by its handle lands: the row under `y` of a list at
/// `top` of `n` rows.
pub fn drop_index(y: f32, top: f32, n: usize) -> usize {
    if n == 0 {
        return 0;
    }
    (((y - top) / ROW_H).floor().max(0.0) as usize).min(n - 1)
}

struct QueueItem<'a> {
    entry: Option<u64>,
    key: u64,
    track: &'a TrackRow,
    is_current: bool,
}

/// Row appearance for a single queue entry: only the exact active queue
/// position is marked as playing, never duplicate occurrences of the same
/// track elsewhere in `prev` or `next`.
fn queue_row_look(it: &QueueItem<'_>, state: &ViewState, has_mesh_peer: bool, handle: bool, lifted: bool) -> Look {
    Look {
        playing: it.is_current,
        swipe_next: false,
        swipe_remove: !lifted && !it.is_current,
        more: false,
        handle: lifted || handle,
        ..Look::list_with_peer(it.track, state, has_mesh_peer)
    }
}

impl QueueSheet {
    pub fn is_open(&self) -> bool {
        self.open || self.naming
    }

    pub fn is_visible(&self, now: f64) -> bool {
        self.is_open() || self.height.value(now) > 0.004
    }

    pub fn open(&mut self, ctx: &Context) {
        self.open = true;
        self.external_drag = None;
        self.clear_confirm_until = None;
        let now = anim::now(ctx);
        let spring = Theme::get(ctx).motion.default_spatial;
        self.height.go(LOW, spring, now);
        self.focus_current = true;
    }

    pub fn close(&mut self, ctx: &Context) {
        let now = anim::now(ctx);
        let spring = Theme::get(ctx).motion.default_spatial;
        self.height.go(0.0, spring, now);
        // Off at once, like TrackMenu: an arriving Back press must ask the
        // sheet, not spend itself on one already going. The height keeps
        // settling in the background; the sheet still paints while it does.
        self.open = false;
        self.naming = false;
        self.clear_confirm_until = None;
        self.sheet_drag = None;
        self.external_drag = None;
        self.reorder = None;
        self.pending_drop = None;
        self.auto_scroll_target = None;
        self.shifts.clear();
        self.prev_y.clear();
        self.last_order.clear();
    }

    /// Cancels any active sheet drag or row reorder so the sheet settles cleanly.
    pub fn cancel_drag(&mut self, ctx: &Context) {
        let now = anim::now(ctx);
        let spring = Theme::get(ctx).motion.default_spatial;
        let was_sheet = self.sheet_drag.take().is_some_and(|d| d.active);
        let was_external = matches!(self.external_drag.take(), Some(ExternalDrag::Moving(_)));
        self.reorder = None;
        self.auto_scroll_target = None;
        if was_sheet || was_external {
            let at = self.height.value(now);
            let dst = if was_external {
                let target = stop_for(at, 0.0);
                if target <= 0.001 {
                    self.open = false;
                }
                target
            } else if self.open {
                if at > (LOW + HIGH) * 0.5 { HIGH } else { LOW }
            } else {
                0.0
            };
            self.height.go(dst, spring, now);
        }
    }

    /// Interactively raises the Queue sheet from the bottom of the screen as
    /// the user swipes up on Now Playing (`dy` in dp, negative upward).
    pub fn external_drag_move(&mut self, dy: f32) {
        let was_moving = matches!(self.external_drag, Some(ExternalDrag::Moving(_)));
        if !was_moving && !self.open {
            self.focus_current = true;
        }
        self.open = true;
        self.sheet_drag = None;
        self.external_drag = Some(ExternalDrag::Moving(dy));
        let h = (-dy / self.last_screen_h.max(1.0)).clamp(0.0, HIGH + 0.04);
        self.height.hold(h, self.last_now);
    }

    /// Finishes an interactive upward drag from Now Playing, springing open if
    /// pulled past the threshold or flung upward, otherwise snapping closed.
    pub fn external_drag_end(&mut self, dy: f32, vel_y: f32) {
        let should_open = dy < -56.0 || vel_y < -gesture::FLING;
        let screen_h = self.last_screen_h.max(1.0);
        let at = (-dy / screen_h).clamp(0.0, HIGH + 0.04);
        let v = -vel_y / screen_h;
        let dst = if should_open {
            if at > (LOW + HIGH) * 0.5 { HIGH } else { LOW }
        } else {
            0.0
        };
        self.open = should_open;
        self.sheet_drag = None;
        self.height.release(at, v, dst, self.last_spring, self.last_now);
        self.external_drag = Some(ExternalDrag::Released { dy, vel_y, open: should_open });
    }

    /// Draws the sheet; a long press on a row asks for its menu.
    pub fn show(&mut self, ctx: &Context, state: &ViewState, min_top: f32, out: &mut Vec<Command>) -> Option<(TrackRow, Route)> {
        if self.naming {
            let mut open = true;
            let loc = state.prefs.resolved_locale();
            let m = mobile_in(loc);
            let c = common_in(loc);
            let r = TextInputDialog::new("phone-save-queue", m.save_queue_title, m.name_placeholder)
                .icon(Icon::PlaylistAdd)
                .buttons(c.save, c.cancel)
                .validate(|t| t.trim().is_empty().then(|| m.enter_name.to_owned()))
                .show(ctx, &mut open, &mut self.name);
            if matches!(r, Some(TextInputResult::Confirmed)) {
                out.push(Command::SaveQueueAsPlaylist(self.name.trim().to_owned()));
            }
            if r.is_some() || !open {
                self.naming = false;
            }
        }
        let now = anim::now(ctx);
        let theme = Theme::get(ctx);
        let s = theme.scheme;
        let screen = ctx.content_rect();
        let screen_h = screen.height().max(1.0);
        self.last_now = now;
        self.last_screen_h = screen_h;
        self.last_spring = theme.motion.default_spatial;
        if matches!(self.external_drag, Some(ExternalDrag::Moving(_)))
            && !ctx.input(|i| i.pointer.any_down())
        {
            self.cancel_drag(ctx);
        }
        let ext_moving = match self.external_drag {
            Some(ExternalDrag::Moving(dy)) => {
                self.height.hold((-dy / screen_h).clamp(0.0, HIGH + 0.04), now);
                ctx.request_repaint();
                true
            }
            Some(ExternalDrag::Released { dy, vel_y, open }) => {
                self.external_drag = None;
                let at = (-dy / screen_h).clamp(0.0, HIGH + 0.04);
                let v = -vel_y / screen_h;
                let dst = if open {
                    if at > (LOW + HIGH) * 0.5 { HIGH } else { LOW }
                } else {
                    0.0
                };
                self.height.release(at, v, dst, theme.motion.default_spatial, now);
                ctx.request_repaint();
                false
            }
            None => false,
        };
        let k = self.height.value(now).max(0.0);
        if !self.height.settled(now) {
            ctx.request_repaint();
        }
        if self.height.target() == 0.0 && self.height.settled(now) && !ext_moving {
            self.open = false;
            self.clear_confirm_until = None;
            self.reorder = None;
            self.pending_drop = None;
            self.auto_scroll_target = None;
            self.shifts.clear();
            self.prev_y.clear();
            self.last_order.clear();
            return None;
        }
        if k <= 0.0005 && ext_moving {
            return None;
        }
        let h = screen.height() * k;
        let rect = Rect::from_min_max(pos2(screen.left(), (screen.bottom() - h).max(min_top)), pos2(screen.right(), screen.bottom() + 40.0));
        let mut menu = None;
        let mut close = false;
        let shown = (k / LOW).clamp(0.0, 1.0);
        let scrim_id = Id::new("phone-queue-scrim");
        let sheet_id = Id::new("phone-queue");
        let scrim_layer = egui::LayerId::new(Order::Foreground, scrim_id);
        let sheet_layer = egui::LayerId::new(Order::Foreground, sheet_id);
        let interactive = self.open && !self.naming;
        let covered_by_other = |p: Pos2| {
            ctx.layer_id_at(p)
                .is_some_and(|top| top != sheet_layer && top != scrim_layer && top.order >= Order::Foreground)
        };
        let press_covered = ctx
            .input(|i| i.pointer.press_origin())
            .is_some_and(covered_by_other);
        let drag_covered = self.sheet_drag.is_some_and(|d| covered_by_other(d.origin));
        if interactive {
            ctx.move_to_top(scrim_layer);
            ctx.move_to_top(sheet_layer);
        }
        Area::new(scrim_id)
            .order(Order::Foreground)
            .fixed_pos(screen.min)
            .constrain(false)
            .fade_in(false)
            .interactable(interactive)
            .show(ctx, |ui| {
                ui.allocate_exact_size(screen.size(), Sense::hover());
                ui.painter().rect_filled(screen, 0.0, egui::Color32::from_black_alpha((0.32 * 255.0 * shown) as u8));
                if interactive
                    && ui.interact(screen, Id::new("phone-queue-scrim-tap"), Sense::click_and_drag()).clicked()
                {
                    close = true;
                }
            });
        Area::new(sheet_id)
            .order(Order::Foreground)
            .fixed_pos(rect.min)
            .fade_in(false)
            .constrain(false)
            .interactable(interactive)
            .show(ctx, |ui| {
            ui.allocate_exact_size(rect.size(), Sense::hover());
            let radii = Radii::top(28.0);
            paint::shadow(ui.painter(), rect, radii, Elevation::Level1);
            paint::container(ui.painter(), rect, radii, s.surface_container_low, Stroke::NONE);
            ui.interact(rect, Id::new("phone-queue-bg"), Sense::click());
            let strip = Rect::from_min_size(rect.min, vec2(rect.width(), HANDLE_H));
            let head = Rect::from_min_size(pos2(rect.left() + 16.0, strip.bottom()), vec2(rect.width() - 24.0, HEAD_H));

            // Allow dragging the sheet by its handle/header (up or down),
            // expanding from anywhere on the list body while below full height,
            // or pulling down directly on the song list when scrolled to the top.
            let visible_k = (screen.bottom() - rect.top()) / screen_h;
            let can_expand = k < HIGH - 0.02 && rect.top() > min_top + 1.0;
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
            let has_next = !state.queue.next.is_empty();
            if !has_next || self.clear_confirm_until.is_some_and(|until| now >= until) {
                self.clear_confirm_until = None;
            }
            let confirming_clear = self.clear_confirm_until.is_some();
            if let Some(until) = self.clear_confirm_until {
                ctx.request_repaint_after(Duration::from_secs_f64((until - now).clamp(0.05, 0.25)));
            }
            if !interactive || drag_covered {
                if self.sheet_drag.take().is_some_and(|d| d.active) {
                    let at = self.height.value(now);
                    let dst = if self.open {
                        if at > (LOW + HIGH) * 0.5 { HIGH } else { LOW }
                    } else {
                        0.0
                    };
                    self.height.go(dst, theme.motion.default_spatial, now);
                }
            } else if !ext_moving
                && pressed
                && self.reorder.is_none()
                && let Some(origin) = press_origin
                && rect.contains(origin)
                && !press_covered
            {
                let in_header = origin.y < head.bottom();
                let on_head_buttons = in_header
                    && origin.y >= strip.bottom()
                    && (confirming_clear || origin.x >= head.right() - 3.0 * HEAD_BUTTON);
                let on_reorder_handle = !in_header && origin.x >= rect.right() - 54.0;
                if !on_head_buttons && !on_reorder_handle && (in_header || can_expand || self.scroll_y <= 1.0) {
                    self.sheet_drag = Some(SheetDrag {
                        origin,
                        from: visible_k,
                        in_header,
                        active: false,
                        last_y: 0.0,
                        last_at: now,
                        vel_y: 0.0,
                    });
                }
            }
            let mut ended_sheet_drag = false;
            if let Some(mut d) = self.sheet_drag {
                if self.reorder.is_some() || nikgob_md3e::is_horizontal_drag(ctx) {
                    self.sheet_drag = None;
                } else {
                    let delta = pos.or(latest).map_or(vec2(0.0, d.last_y), |p| p - d.origin);
                    let mut cancelled = false;
                    if !d.active {
                        if d.in_header && delta.y.abs() > 6.0 && delta.y.abs() >= delta.x.abs() * 0.85 {
                            d.active = true;
                        } else if !d.in_header && can_expand && delta.y < -6.0 && delta.y.abs() > delta.x.abs() * 1.1 {
                            d.active = true;
                        } else if !d.in_header && self.scroll_y <= 1.0 && delta.y > 6.0 && delta.y > delta.x.abs() * 1.1 {
                            d.active = true;
                        } else if !d.in_header && self.scroll_y > 1.0 && delta.y > 6.0 && delta.y > delta.x.abs() * 1.1 {
                            // The list body is scrolled: a downward swipe
                            // scrolls the list back up instead of holding
                            // both the sheet and its list still.
                            cancelled = true;
                        } else if !d.in_header && (delta.y < -6.0 || delta.x.abs() > 8.0) {
                            cancelled = true;
                        }
                    }
                    if d.active && !cancelled {
                        let dt = (now - d.last_at) as f32;
                        if dt > 1e-4 && (delta.y - d.last_y).abs() > 1e-4 {
                            let v = (delta.y - d.last_y) / dt;
                            d.vel_y = if dt > 0.08 { v } else { d.vel_y * 0.45 + v * 0.55 };
                            d.last_y = delta.y;
                            d.last_at = now;
                        }
                        self.height.hold((d.from - delta.y / screen.height().max(1.0)).clamp(0.0, HIGH + 0.04), now);
                        ctx.request_repaint();
                    }
                    if down && !cancelled {
                        self.sheet_drag = Some(d);
                    } else {
                        self.sheet_drag = None;
                        if d.active && !cancelled {
                            ended_sheet_drag = true;
                            let vy = if now - d.last_at <= 0.12 && d.vel_y.abs() > pvy.abs() { d.vel_y } else { pvy };
                            let v = -vy / screen.height().max(1.0);
                            let at = self.height.value(now);
                            let dst = stop_for(at, v);
                            self.height.release(at, v, dst, theme.motion.default_spatial, now);
                            if dst <= 0.001 {
                                self.open = false;
                            }
                        }
                    }
                }
            }
            let dragging_sheet = self.sheet_drag.is_some_and(|d| d.active);
            if dragging_sheet {
                self.clear_confirm_until = None;
            }
            let suppress_clicks = dragging_sheet || ended_sheet_drag;

            paint::container(
                ui.painter(),
                Rect::from_center_size(pos2(strip.center().x, strip.top() + 14.0), vec2(32.0, 4.0)),
                Radii::all(2.0),
                s.on_surface_variant.gamma_multiply(if dragging_sheet { 1.0 } else { 0.4 }),
                Stroke::NONE,
            );
            // The head: context title, track count & total duration, and Shuffle / Save / Clear actions.
            let raw_title = state.queue.radio.as_ref().map_or_else(|| state.player.cached_context().0, |r| r.header_text.as_str());
            let (title, kind_prefix) = compact_queue_title(raw_title);
            let mut total_count: u64 = 0;
            let mut total_dur = Duration::ZERO;
            for tr in state
                .queue
                .prev
                .iter()
                .map(|e| &e.track)
                .chain(state.queue.current.iter())
                .chain(state.queue.next.iter().map(|e| &e.track))
            {
                total_count += 1;
                if let Some(d) = tr.duration {
                    total_dur += d;
                }
            }
            let loc = state.prefs.resolved_locale();
            if confirming_clear && self.clear_confirm_until.is_some() {
                let bar = head.shrink2(vec2(0.0, 4.0));
                paint::container(
                    ui.painter(),
                    bar,
                    Radii::all(18.0),
                    s.error_container.gamma_multiply(if theme.dark { 0.28 } else { 0.72 }),
                    Stroke::new(1.0, s.error.gamma_multiply(0.32)),
                );
                let cancel_r = Rect::from_center_size(pos2(bar.right() - 24.0, bar.center().y), vec2(48.0, 48.0));
                if crate::parts::put(ui, cancel_r, IconButton::new(Icon::Close).id_salt("phone-queue-clear-cancel")).clicked()
                    && !suppress_clicks
                {
                    self.clear_confirm_until = None;
                }
                let clear_lbl = common_in(loc).clear;
                let pill_style = TypeRole::LabelLarge.emphasized();
                let clear_g = text::line(ui, clear_lbl, pill_style, s.on_error, 100.0);
                let prompt_x = bar.left() + 14.0;
                let prompt_title = format!("{} {}?", clear_lbl, text::tracks_in(loc, state.queue.next.len() as u64));
                let pt_style = TypeRole::TitleSmall.emphasized();
                let pill_right = cancel_r.left() - 4.0;
                let room = pill_right - prompt_x - 8.0;
                let label_w = clear_g.size().x + 24.0;
                // Drop the decorative trash icon before shortening the track count.
                let full_w = (label_w + 24.0).max(84.0);
                let mut prompt = text::line(ui, &prompt_title, pt_style, s.on_error_container, room - full_w);
                let show_icon = !prompt.elided;
                let pill_w = if show_icon { full_w } else { label_w.max(64.0) };
                let prompt_w = room - pill_w;
                if !show_icon {
                    prompt = text::line(ui, prompt_title, pt_style, s.on_error_container, prompt_w);
                }
                let pill_rect = Rect::from_min_size(
                    pos2(pill_right - pill_w, bar.center().y - 18.0),
                    vec2(pill_w, 36.0),
                );
                let pill_hit = Rect::from_center_size(pill_rect.center(), vec2(pill_w, 48.0));
                let confirm_id = Id::new("phone-queue-clear-confirm");
                let confirm_resp = ui.interact(pill_hit, confirm_id, Sense::click());
                let pill_radii = Radii::all(18.0);
                paint::container(ui.painter(), pill_rect, pill_radii, s.error, Stroke::NONE);
                let press_layer = anim::fraction(
                    ui.ctx(),
                    confirm_id.with("l"),
                    if confirm_resp.is_pointer_button_down_on() { 0.14 } else { 0.0 },
                    theme.motion.fast_effects,
                );
                paint::state_layer(ui.painter(), pill_rect, pill_radii, s.on_error, press_layer);
                let icon_w = if show_icon { 24.0 } else { 0.0 };
                let content_w = icon_w + clear_g.size().x;
                let cx = pill_rect.center().x - content_w * 0.5;
                if show_icon {
                    Icon::Delete
                        .widget(false, s.on_error, 18.0)
                        .paint_at(ui, Rect::from_center_size(pos2(cx + 9.0, pill_rect.center().y), vec2(18.0, 18.0)));
                }
                ui.painter().galley(
                    pos2(cx + icon_w, pill_rect.center().y - clear_g.size().y * 0.5),
                    clear_g,
                    s.on_error,
                );
                if confirm_resp.clicked() && !suppress_clicks {
                    self.clear_confirm_until = None;
                    out.push(Command::ClearQueue);
                }

                let prompt_sub = match loc {
                    Locale::Ru => "Нажми ещё раз",
                    Locale::En => "Tap Clear again",
                };
                let ps_style = TypeRole::BodySmall.style();
                let block_h = pt_style.line_height + 1.0 + ps_style.line_height;
                let ty = bar.center().y - block_h * 0.5;
                ui.painter().galley(pos2(prompt_x, ty), prompt, s.on_error_container);
                text::paint_line(ui, pos2(prompt_x, ty + pt_style.line_height + 1.0), prompt_sub, ps_style, s.on_surface_variant, prompt_w);
            } else {
                let count_dur = if total_count == 0 {
                    String::new()
                } else if total_dur >= Duration::from_secs(60) {
                    format!("{} • {}", text::tracks_in(loc, total_count), text::total_in(loc, total_dur))
                } else if !total_dur.is_zero() {
                    format!("{} • {}", text::tracks_in(loc, total_count), text::duration(total_dur))
                } else {
                    text::tracks_in(loc, total_count)
                };
                let sub = match (kind_prefix, count_dur.is_empty()) {
                    (Some(k), false) => format!("{k} • {count_dur}"),
                    (Some(k), true) => k.to_owned(),
                    (None, _) => count_dur,
                };
                let btn_w = HEAD_BUTTON;
                let btn_y = head.center().y - btn_w * 0.5;
                let clear = Rect::from_min_size(pos2(head.right() - btn_w, btn_y), vec2(btn_w, btn_w));
                let save = clear.translate(vec2(-btn_w, 0.0));
                let shuffle = save.translate(vec2(-btn_w, 0.0));
                let title_style = TypeRole::TitleMedium.emphasized();
                let sub_style = TypeRole::BodySmall.style();
                let text_w = (shuffle.left() - head.left() - 8.0).max(24.0);
                if sub.is_empty() {
                    text::paint_line(ui, pos2(head.left(), head.center().y - title_style.line_height * 0.5), title, title_style, s.on_surface, text_w);
                } else {
                    let block_h = title_style.line_height + 2.0 + sub_style.line_height;
                    let ty = head.center().y - block_h * 0.5;
                    text::paint_line(ui, pos2(head.left(), ty), title, title_style, s.on_surface, text_w);
                    text::paint_line(ui, pos2(head.left(), ty + title_style.line_height + 2.0), &sub, sub_style, s.on_surface_variant, text_w);
                }
                let shuffle_btn = IconButton::new(Icon::Shuffle)
                    .style(if state.player.shuffle { Style::Filled } else { Style::Standard })
                    .selected(state.player.shuffle)
                    .id_salt("phone-queue-shuffle");
                if crate::parts::put(ui, shuffle, shuffle_btn).clicked() && !suppress_clicks {
                    out.push(Command::ToggleShuffle);
                }
                if crate::parts::put(ui, save, IconButton::new(Icon::PlaylistAdd).enabled(state.queue.current.is_some()).id_salt("phone-queue-save")).clicked()
                    && !suppress_clicks
                    && state.queue.current.is_some()
                {
                    self.name.clear();
                    self.naming = true;
                }
                if crate::parts::put(ui, clear, IconButton::new(Icon::Delete).enabled(has_next).id_salt("phone-queue-clear")).clicked()
                    && !suppress_clicks
                    && has_next
                {
                    self.clear_confirm_until = Some(now + CLEAR_CONFIRM_S);
                    ctx.request_repaint();
                }
            }
            let bottom_inset = nikgob_md3e::components::sheet::bottom_inset(ctx);
            let list_bottom = (screen.bottom() - bottom_inset).max(head.bottom() + 1.0);
            let list = Rect::from_min_max(pos2(rect.left(), head.bottom()), pos2(rect.right(), list_bottom));
            // A fresh open with played history above the current track
            // starts with the current row cleanly at the viewport's top.
            if self.focus_current {
                self.focus_current = false;
                let above = state.queue.prev.len() as f32 * ROW_H;
                if above > 0.5 {
                    self.auto_scroll_target = Some(above);
                }
            }
            let mut lui = ui.new_child(egui::UiBuilder::new().max_rect(list));
            lui.set_clip_rect(list);
            if self.reorder.is_some() {
                nikgob_md3e::set_control_drag(ctx);
            }
            let lock_list_for_expand = can_expand && self.sheet_drag.is_some();
            let on_handle_col = (pressed || down)
                && press_origin.is_some_and(|p| p.y >= head.bottom() && p.x >= rect.right() - 56.0);
            let drag = !dragging_sheet && !lock_list_for_expand && !on_handle_col && self.reorder.is_none() && !nikgob_md3e::is_horizontal_drag(ctx);
            let mut scroll_area = crate::scroll_drag(&lui, "phone-queue-list", false, drag);
            let forced = self.auto_scroll_target.take();
            if let Some(y) = forced {
                scroll_area = scroll_area.vertical_scroll_offset(y);
            }
            let so = scroll_area.show(&mut lui, |ui| {
                let row_menu = self.queue_rows(ui, list, state, out, suppress_clicks);
                if !suppress_clicks {
                    menu = menu.take().or(row_menu);
                }
                ui.add_space(16.0);
            });
            // While a press on the list body is still watching for the axis
            // it commits to, the list is pinned to where it was pressed;
            // sub-threshold jitter belongs to that pin, not to scroll_y,
            // which decides whether the body pulls the sheet down.
            let pin_watching = self.sheet_drag.is_some_and(|d| !d.active)
                && nikgob_md3e::drag_axis(ctx) == nikgob_md3e::DragAxis::Undecided;
            if !pin_watching {
                self.scroll_y = so.state.offset.y;
            }
            crate::parts::scroll_divider(ui, list, so.state.offset.y);
            // Edge auto-scroll moves the list under the axis lock's feet:
            // keep its anchor with the real offset, or releasing the handle
            // teleports the list back to where the drag was pinned.
            if forced.is_some() || self.reorder.is_some() {
                nikgob_md3e::sync_scroll_lock_anchor(&lui, "phone-queue-list", so.state.offset.y);
            }
        });
        if close {
            self.close(ctx);
        }
        menu
    }

    /// The whole queue (history, current track, upcoming), all reorderable via
    /// their drag handles with spring-smoothed sibling displacement, FLIP drop
    /// settle, and gentle edge auto-scroll.
    fn queue_rows(&mut self, ui: &mut egui::Ui, viewport: Rect, state: &ViewState, out: &mut Vec<Command>, suppress_clicks: bool) -> Option<(TrackRow, Route)> {
        let ctx = ui.ctx().clone();
        let now = anim::now(&ctx);
        let theme = Theme::get(&ctx);
        let s = theme.scheme;
        let spring = theme.motion.default_spatial;

        // Index the three queue sections directly, including when a drag
        // carries the current track across the history boundary.
        let queue = &state.queue;
        let current = queue.prev.len();
        let upcoming = current + usize::from(queue.current.is_some());
        let n = upcoming + queue.next.len();
        let item = |i: usize| {
            if i == current && let Some(track) = queue.current.as_ref() {
                return QueueItem {
                    entry: queue.current_entry,
                    key: queue.current_entry.unwrap_or(0),
                    track,
                    is_current: true,
                };
            }
            let e = if i < current { &queue.prev[i] } else { &queue.next[i - upcoming] };
            QueueItem { entry: Some(e.entry), key: e.entry, track: &e.track, is_current: false }
        };
        let width = ui.available_width();
        let (area, _) = ui.allocate_exact_size(vec2(width, n as f32 * ROW_H), Sense::hover());
        if n == 0 {
            self.reorder = None;
            self.pending_drop = None;
            self.last_order.clear();
            self.shifts.clear();
            self.prev_y.clear();
            if viewport.height() >= 84.0 {
                let center = viewport.center();
                let icon = Rect::from_center_size(center - vec2(0.0, 18.0), vec2(44.0, 44.0));
                Icon::QueueMusic.widget(false, s.primary, 44.0).paint_at(ui, icon);
                let label = nikgob_core::i18n::screens_in(state.prefs.resolved_locale()).nothing_next;
                let g = text::centred(ui, label, TypeRole::TitleMedium.style(), s.on_surface_variant, viewport.width() - 32.0, 1);
                ui.painter().galley(center + vec2(0.0, 16.0), g, s.on_surface_variant);
            }
            return None;
        }

        // Detect queue order updates (including after drop) and launch FLIP
        // settle springs from each row's last painted y so rows glide smoothly
        // into their new slots without a jump or double-bounce.
        let keys = || (0..n).map(|i| item(i).key);
        let changed = self.last_order.len() != n || keys().ne(self.last_order.iter().copied());
        if changed && !self.last_order.is_empty() {
            self.pending_drop = None;
            if self.reorder.is_none() {
                for (i, it) in (0..n).map(item).enumerate() {
                    let new_y = i as f32 * ROW_H;
                    if let Some(&old_y) = self.prev_y.get(&it.key) {
                        let delta = old_y - new_y;
                        if delta.abs() > 1.0 && !theme.reduced_motion {
                            let mut sp = Sprung::at(delta);
                            sp.go(0.0, spring, now);
                            self.shifts.insert(it.key, sp);
                        } else {
                            self.shifts.remove(&it.key);
                        }
                    }
                }
            }
        }
        if changed {
            self.last_order.clear();
            self.last_order.extend(keys());
        }

        // Expire stale pending drop if runtime did not change the order.
        if let Some(pd) = self.pending_drop
            && now - pd.at > 0.25
        {
            self.pending_drop = None;
        }

        // Keep active reorder index aligned with its entry id.
        if let Some(r) = self.reorder.as_mut() {
            if let Some(pos) = (0..n).find(|&i| item(i).entry == Some(r.entry)) {
                r.from = pos;
                r.is_current = item(pos).is_current;
            } else {
                self.reorder = None;
            }
        }

        // The slot a dragged row lands in: the row under the finger, over
        // the whole queue, so the current track drags down past «Далее»
        // and any row moves back up above the played history.
        let target_for = |r: Reorder| -> usize { drop_index(r.y - r.grab_offset_y, area.top(), n) };
        let active_target = self.reorder.map(target_for);

        // Edge auto-scroll while dragging near the top/bottom of the queue viewport.
        if let Some(r) = self.reorder {
            let dt = ctx.input(|i| i.stable_dt).clamp(0.0, 0.05);
            let max_scroll = (area.height() + 24.0 - viewport.height()).max(0.0);
            let top_dist = r.y - viewport.top();
            let bot_dist = viewport.bottom() - r.y;
            let mut scroll_delta = 0.0;
            if top_dist < AUTO_SCROLL_ZONE && self.scroll_y > 0.5 {
                let k = (1.0 - (top_dist / AUTO_SCROLL_ZONE).clamp(0.0, 1.0)).powi(2);
                scroll_delta = -AUTO_SCROLL_SPEED * k * dt;
            } else if bot_dist < AUTO_SCROLL_ZONE && self.scroll_y < max_scroll - 0.5 {
                let k = (1.0 - (bot_dist / AUTO_SCROLL_ZONE).clamp(0.0, 1.0)).powi(2);
                scroll_delta = AUTO_SCROLL_SPEED * k * dt;
            }
            if scroll_delta.abs() > 0.01 {
                self.auto_scroll_target = Some((self.scroll_y + scroll_delta).clamp(0.0, max_scroll));
                ctx.request_repaint();
            }
        }

        // Paint subtle recessed drop-target highlight behind the moving rows.
        if let (Some(r), Some(j)) = (self.reorder, active_target) {
            let slot_rect = Rect::from_min_size(pos2(area.left(), area.top() + j as f32 * ROW_H), vec2(width, ROW_H))
                .shrink2(vec2(rows::CURRENT_INSET, 3.0));
            let accent = if j != r.from { 0.10 } else { 0.05 };
            paint::container(
                ui.painter(),
                slot_rect,
                Radii::all(rows::CURRENT_R),
                s.primary.gamma_multiply(accent),
                Stroke::NONE,
            );
        }

        let range = rows::in_sight(ui.clip_rect(), area.top(), ROW_H, n);
        let first = range.start.saturating_sub(1);
        let last = (range.end + 1).min(n);
        let mut menu = None;
        let mut started: Option<Reorder> = None;
        let mut moving: Option<f32> = None;
        let mut dropped = false;
        let mut any_animating = false;
        let can_reorder = n > 1;
        let has_mesh_peer = rows::has_mesh_peer(state);
        // The dragged row floats wherever the pointer carries it, clamped
        // into the sheet's list: it may or may not be among the rows in
        // sight (edge auto-scroll can scroll it far out of the viewport),
        // so it never depends on the sight range to be painted, moved,
        // or let go of.
        let lifted = self.reorder.filter(|r| r.from < n).map(|r| r.from);

        for i in first..last {
            let it = item(i);
            if lifted == Some(i) {
                continue;
            }
            let target_shift = if let (Some(r), Some(j)) = (self.reorder, active_target) {
                if r.from < j && i > r.from && i <= j {
                    -ROW_H
                } else if j < r.from && i >= j && i < r.from {
                    ROW_H
                } else {
                    0.0
                }
            } else if let Some(pd) = self.pending_drop {
                if pd.from == i {
                    (pd.to as f32 - pd.from as f32) * ROW_H
                } else if pd.from < pd.to && i > pd.from && i <= pd.to {
                    -ROW_H
                } else if pd.to < pd.from && i >= pd.to && i < pd.from {
                    ROW_H
                } else {
                    0.0
                }
            } else {
                0.0
            };

            let shift = if theme.reduced_motion {
                self.shifts.remove(&it.key);
                target_shift
            } else if let Some(entry_shift) = self.shifts.get_mut(&it.key) {
                entry_shift.go(target_shift, spring, now);
                let val = entry_shift.value(now);
                let settled = entry_shift.settled(now);
                if !settled {
                    any_animating = true;
                } else if target_shift == 0.0 {
                    self.shifts.remove(&it.key);
                }
                val
            } else if target_shift == 0.0 {
                // At rest rows leave the spring map alone: an idle sheet
                // must not churn a HashMap entry per row per frame.
                0.0
            } else {
                let mut sp = Sprung::at(0.0);
                sp.go(target_shift, spring, now);
                let val = sp.value(now);
                self.shifts.insert(it.key, sp);
                any_animating = true;
                val
            };

            let y_rel = i as f32 * ROW_H + shift;
            self.prev_y.insert(it.key, y_rel);
            let r = Rect::from_min_size(pos2(area.left(), area.top() + y_rel), vec2(width, ROW_H));
            let row_id = Id::new(("phone-queue-row", it.key));
            let mut cui = ui.new_child(egui::UiBuilder::new().max_rect(r).id_salt(("phone-queue-row", it.key)));
            let handle = can_reorder && it.entry.is_some();
            let look = queue_row_look(&it, state, has_mesh_peer, handle, false);
            let o = rows::track(&mut cui, r, row_id, it.track, look, state);
            if !suppress_clicks {
                if o.tap && !it.is_current
                    && let Some(entry) = it.entry
                {
                    self.clear_confirm_until = None;
                    out.push(Command::PlayQueueEntry(entry));
                }
                if o.remove && !it.is_current
                    && let Some(entry) = it.entry
                {
                    self.clear_confirm_until = None;
                    out.push(Command::RemoveFromQueue(entry));
                }
                if o.menu {
                    self.clear_confirm_until = None;
                    menu = Some((it.track.clone(), Route::Home));
                }
            }
            if let Some(h) = o.handle
                && (h.drag_started() || (self.reorder.is_none() && h.dragged()))
                && let Some(entry) = it.entry
            {
                let py = ctx.input(|inp| inp.pointer.interact_pos().or(inp.pointer.latest_pos())).map_or(r.center().y, |p| p.y);
                started = Some(Reorder {
                    entry,
                    from: i,
                    is_current: it.is_current,
                    grab_offset_y: (py - r.center().y).clamp(-ROW_H * 0.45, ROW_H * 0.45),
                    y: py,
                });
            }
        }

        // The lifted row, painted last so it floats cleanly above all
        // siblings — always, whether or not it is among the rows in sight.
        if let (Some(i), Some(r)) = (lifted, self.reorder) {
            let it = item(i);
            let min_top = area.top();
            let max_top = (area.bottom() - ROW_H).max(min_top);
            let top_y = (r.y - r.grab_offset_y - ROW_H * 0.5).clamp(min_top, max_top);
            self.prev_y.insert(it.key, top_y - area.top());
            let lift = anim::fraction(&ctx, Id::new(("phone-queue-lift", it.key)), 1.0, theme.motion.fast_spatial);
            let rect = Rect::from_min_size(pos2(area.left(), top_y), vec2(width, ROW_H));
            let inset_x = (rows::CURRENT_INSET * (1.0 - 0.35 * lift)).max(4.0);
            let plate = rect.shrink2(vec2(inset_x, -1.5 * lift));
            let radii = Radii::all(rows::CURRENT_R + 4.0 * lift);
            paint::shadow(ui.painter(), plate, radii, Elevation::Level3);
            paint::container(
                ui.painter(),
                plate,
                radii,
                s.surface_container_high,
                Stroke::NONE,
            );
            let row_id = Id::new(("phone-queue-row", it.key));
            let mut cui = ui.new_child(egui::UiBuilder::new().max_rect(rect).id_salt(("phone-queue-row", it.key)));
            let look = queue_row_look(&it, state, has_mesh_peer, true, true);
            let o = rows::track(&mut cui, rect, row_id, it.track, look, state);
            if let Some(h) = o.handle {
                if h.dragged() || h.drag_stopped() {
                    moving = ctx.input(|inp| inp.pointer.interact_pos().or(inp.pointer.latest_pos())).map(|p| p.y);
                }
                if h.drag_stopped() {
                    dropped = true;
                }
            }
            if !ctx.input(|inp| inp.pointer.primary_down()) {
                dropped = true;
            }
        }

        if let Some(r) = started {
            self.clear_confirm_until = None;
            self.pending_drop = None;
            self.reorder = Some(r);
            nikgob_md3e::set_control_drag(&ctx);
            // The lift fade springs up from zero on each pick, not from
            // whatever the last drag of this row left behind.
            ctx.data_mut(|d| {
                d.insert_temp(
                    Id::new(("phone-queue-lift", r.entry)),
                    Animated::new(0.0, Spring::new(1.0, 1.0)).with_threshold(0.001),
                );
            });
        }
        if let (Some(r), Some(y)) = (self.reorder.as_mut(), moving) {
            r.y = y;
        }
        if dropped && let Some(r) = self.reorder.take() {
            let j = target_for(r);
            if j != r.from
                && let Some(anchor) = item(j).entry
            {
                let after = j > r.from;
                out.push(Command::MoveInQueue { entry: r.entry, anchor, after });
                // Hold the visual layout for ~1 frame until runtime replies, and
                // glide the dropped row from its lifted position to the target slot.
                let from_rel = self.prev_y.get(&r.entry).copied().unwrap_or(r.from as f32 * ROW_H);
                let base_rel = r.from as f32 * ROW_H;
                let mut sp = Sprung::at(from_rel - base_rel);
                sp.go((j as f32 - r.from as f32) * ROW_H, spring, now);
                self.shifts.insert(r.entry, sp);
                self.pending_drop = Some(PendingDrop { from: r.from, to: j, at: now });
                any_animating = true;
            } else {
                // Dropped back in its original slot: glide gently back home.
                let from_rel = self.prev_y.get(&r.entry).copied().unwrap_or(r.from as f32 * ROW_H);
                let delta = from_rel - r.from as f32 * ROW_H;
                if delta.abs() > 1.0 && !theme.reduced_motion {
                    let mut sp = Sprung::at(delta);
                    sp.go(0.0, spring, now);
                    self.shifts.insert(r.entry, sp);
                    any_animating = true;
                }
            }
        }
        if self.reorder.is_some() || any_animating {
            ctx.request_repaint();
        }
        menu
    }
}

/// Extracts the album/playlist/artist name from verbose playback context
/// headers (e.g. `Играет из альбома «Selected Ambient Works»`) so narrow
/// mobile Queue headers show the actual title instead of truncating the prefix.
fn compact_queue_title(raw: &str) -> (&str, Option<&'static str>) {
    for (prefix, close, kind) in [
        ("Играет из альбома «", '»', "Альбом"),
        ("Играет из плейлиста «", '»', "Плейлист"),
        ("Playing from album “", '”', "Album"),
        ("Playing from album \"", '"', "Album"),
        ("Playing from playlist “", '”', "Playlist"),
        ("Playing from playlist \"", '"', "Playlist"),
    ] {
        if let Some(rest) = raw.strip_prefix(prefix) {
            let trimmed = rest.strip_suffix(close).unwrap_or(rest).trim();
            if !trimmed.is_empty() {
                return (trimmed, Some(kind));
            }
        }
    }
    (raw, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_let_go_sheet_goes_to_the_nearest_stop_or_the_way_it_was_flung() {
        assert_eq!(stop_for(0.6, 0.0), LOW);
        assert_eq!(stop_for(0.85, 0.0), HIGH);
        assert_eq!(stop_for(0.2, 0.0), 0.0);
        assert_eq!(stop_for(0.6, 2.0), HIGH);
        assert_eq!(stop_for(0.6, -2.0), 0.0);
        assert_eq!(stop_for(0.9, -2.0), LOW);
        assert_eq!(stop_for(0.3, 2.0), LOW);
        // Below the low stop by more than a pull, a fling up stops there.
        assert_eq!(stop_for(0.45, 2.0), LOW);
        // Nothing further its way: the last stop.
        assert_eq!(stop_for(0.95, 2.0), HIGH);
        assert_eq!(stop_for(0.03, -2.0), 0.0);
    }

    #[test]
    fn a_moved_row_lands_on_the_row_under_the_finger() {
        assert_eq!(drop_index(100.0, 100.0, 5), 0);
        assert_eq!(drop_index(100.0 + ROW_H * 2.5, 100.0, 5), 2);
        assert_eq!(drop_index(5000.0, 100.0, 5), 4);
        assert_eq!(drop_index(0.0, 100.0, 5), 0);
        assert_eq!(drop_index(0.0, 100.0, 0), 0);
    }

    #[test]
    fn swipe_up_on_list_body_expands_sheet_without_scrolling_list() {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        nikgob_md3e::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        nikgob_md3e::icons::install(&ctx);
        Theme::default().install(&ctx);

        let mut state = ViewState::default();
        for i in 0..20 {
            let t = TrackRow {
                id: nikgob_view::TrackId::new(),
                title: format!("Track {i}"),
                artist: "Artist".into(),
                album: None,
                release_id: None,
                artists: nikgob_view::ArtistLinks::default(),
                disc_no: 1,
                track_no: i + 1,
                duration: None,
                quality: None,
                source: None,
                has_local: true, recording_local: false,
                liked: false,
                cover: None,
                clip: false,
                in_library: true,
                temporary: false,
            };
            if i == 0 {
                state.queue.current = Some(t);
            } else {
                state.queue.next.push(nikgob_view::QueueEntry { entry: i as u64, track: t, why: None });
            }
        }

        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(392.0, 852.0));
        let mut sheet = QueueSheet::default();
        sheet.open = true;
        sheet.height.hold(LOW, 0.0);
        let mut t = 0.0;
        let step = |sheet: &mut QueueSheet, t: &mut f64, events: Vec<egui::Event>| {
            *t += 0.016;
            let mut out = Vec::new();
            let mut done = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), time: Some(*t), events, ..Default::default() },
                |ui| {
                    nikgob_md3e::update_drag_axis(ui.ctx(), 6.0);
                    sheet.show(ui.ctx(), &state, 0.0, &mut out);
                },
            );
            done.textures_delta.clear();
        };

        // Initial render at LOW height (~y=323..852).
        step(&mut sheet, &mut t, Vec::new());
        // Swipe UP starting directly on the list body (y=600, well below header).
        let press = |pos: egui::Pos2| {
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE },
            ]
        };
        let release = |pos: egui::Pos2| {
            vec![egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE }]
        };
        step(&mut sheet, &mut t, press(pos2(160.0, 620.0)));
        step(&mut sheet, &mut t, vec![egui::Event::PointerMoved(pos2(160.0, 600.0))]);
        step(&mut sheet, &mut t, vec![egui::Event::PointerMoved(pos2(160.0, 440.0))]);
        assert_eq!(sheet.scroll_y, 0.0, "list must not scroll while expanding sheet");
        assert!(sheet.height.value(t) > LOW + 0.1, "sheet must expand upward");
        step(&mut sheet, &mut t, release(pos2(160.0, 440.0)));
        assert_eq!(sheet.height.target(), HIGH, "releasing upward swipe on list body must settle to HIGH");
    }

    fn track_row(i: u32) -> TrackRow {
        TrackRow {
            id: nikgob_view::TrackId::new(),
            title: format!("Track {i}"),
            artist: "Artist".into(),
            album: None,
            release_id: None,
            artists: nikgob_view::ArtistLinks::default(),
            disc_no: 1,
            track_no: i + 1,
            duration: None,
            quality: None,
            source: None,
            has_local: true, recording_local: false,
            liked: false,
            cover: None,
            clip: false,
            in_library: true,
            temporary: false,
        }
    }

    fn queue_entry(entry: u64, track: u32) -> nikgob_view::QueueEntry {
        nikgob_view::QueueEntry { entry, track: track_row(track), why: None }
    }

    fn test_ctx() -> egui::Context {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        nikgob_md3e::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        nikgob_md3e::icons::install(&ctx);
        Theme::default().install(&ctx);
        ctx
    }

    const SCREEN: Rect = Rect { min: egui::Pos2::ZERO, max: egui::Pos2 { x: 392.0, y: 852.0 } };

    #[test]
    fn empty_queue_centers_its_message_below_the_header_and_toast() {
        let ctx = test_ctx();
        let state = ViewState::default();
        let mut sheet = QueueSheet::default();
        sheet.open(&ctx);
        sheet.height.hold(HIGH, 0.0);
        let mut out = Vec::new();
        let mut frame = egui::FullOutput::default();
        let min_top = 116.0;
        nikgob_md3e::components::sheet::set_bottom_inset(&ctx, 24.0);
        for time in [0.0, 0.05, 0.1] {
            frame = ctx.run_ui(egui::RawInput { screen_rect: Some(SCREEN), time: Some(time), ..Default::default() }, |ui| {
                let _ = sheet.show(ui.ctx(), &state, min_top, &mut out);
            });
            frame.textures_delta.clear();
        }
        let sheet_rect = ctx.read_response(Id::new("phone-queue-bg")).expect("queue sheet").rect;
        assert_eq!(sheet_rect.top(), min_top);
        let label = nikgob_core::i18n::screens_in(state.prefs.resolved_locale()).nothing_next;
        let message = frame.shapes.iter().find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.text() == label => Some(t.pos),
            _ => None,
        }).expect("empty queue message");
        let middle = (min_top + HANDLE_H + HEAD_H + SCREEN.bottom() - 24.0) * 0.5;
        assert!(message.distance(pos2(SCREEN.center().x, middle + 16.0)) < 1.0);
        assert!(out.is_empty());
    }

    /// Runs one frame of the sheet on `state`; returns what it asked for.
    fn step(ctx: &egui::Context, sheet: &mut QueueSheet, state: &ViewState, t: &mut f64, events: Vec<egui::Event>) -> Vec<Command> {
        *t += 0.016;
        let mut out = Vec::new();
        let mut done = ctx.run_ui(
            egui::RawInput { screen_rect: Some(SCREEN), time: Some(*t), events, ..Default::default() },
            |ui| {
                nikgob_md3e::update_drag_axis(ui.ctx(), 6.0);
                sheet.show(ui.ctx(), state, 0.0, &mut out);
            },
        );
        done.textures_delta.clear();
        out
    }

    fn press(pos: egui::Pos2) -> Vec<egui::Event> {
        vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE },
        ]
    }

    fn release(pos: egui::Pos2) -> Vec<egui::Event> {
        vec![egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE }]
    }

    fn move_to(pos: egui::Pos2) -> Vec<egui::Event> {
        vec![egui::Event::PointerMoved(pos)]
    }

    #[test]
    fn dragging_current_track_down_emits_move_in_queue() {
        let ctx = test_ctx();
        let mut state = ViewState::default();
        state.queue.current = Some(track_row(0));
        state.queue.current_entry = Some(100);
        for k in 1..=5 {
            state.queue.next.push(queue_entry(100 + k, k as u32));
        }

        let mut sheet = QueueSheet::default();
        sheet.open = true;
        sheet.height.hold(HIGH, 0.0);
        let mut t = 0.0;

        step(&ctx, &mut sheet, &state, &mut t, Vec::new());
        let list_top = SCREEN.bottom() - SCREEN.height() * HIGH + HANDLE_H + HEAD_H;
        let handle_x = SCREEN.right() - 28.0;
        let start = pos2(handle_x, list_top + ROW_H * 0.5);
        let target = pos2(handle_x, list_top + ROW_H * 2.5);
        step(&ctx, &mut sheet, &state, &mut t, move_to(start));
        step(&ctx, &mut sheet, &state, &mut t, Vec::new());
        step(&ctx, &mut sheet, &state, &mut t, press(start));
        step(&ctx, &mut sheet, &state, &mut t, move_to(pos2(handle_x, start.y + 12.0)));
        assert!(sheet.reorder.is_some(), "reorder should start when dragging current track handle");
        step(&ctx, &mut sheet, &state, &mut t, move_to(target));
        let mut out = step(&ctx, &mut sheet, &state, &mut t, release(target));
        out.extend(step(&ctx, &mut sheet, &state, &mut t, Vec::new()));
        assert!(
            out.contains(&Command::MoveInQueue { entry: 100, anchor: 102, after: true }),
            "expected MoveInQueue for current track 100 after 102, got {out:?}"
        );

        // The runtime answers: the two tracks it passed move into the
        // played history, the current track stays. Nothing the sheet shows
        // may vanish with them, and the current track stays in its slot.
        let mut updated = ViewState::default();
        updated.queue.prev = vec![queue_entry(101, 1), queue_entry(102, 2)];
        updated.queue.current = Some(track_row(0));
        updated.queue.current_entry = Some(100);
        for k in 3..=5 {
            updated.queue.next.push(queue_entry(100 + k, k as u32));
        }
        step(&ctx, &mut sheet, &updated, &mut t, Vec::new());
        step(&ctx, &mut sheet, &updated, &mut t, Vec::new());
        assert_eq!(sheet.last_order, vec![101, 102, 100, 103, 104, 105], "passed tracks stay on the sheet above the current one");
        let current_y = sheet.prev_y.get(&100).copied().expect("the current row stays painted");
        for passed in [101, 102] {
            let y = sheet.prev_y.get(&passed).copied().unwrap_or_else(|| panic!("passed track {passed} vanished"));
            assert!(y < current_y, "passed track {passed} must stay above the current one: {y} vs {current_y}");
        }
    }

    #[test]
    fn a_drag_scrolled_out_of_sight_still_lands() {
        let ctx = test_ctx();
        let mut state = ViewState::default();
        state.queue.current = Some(track_row(0));
        state.queue.current_entry = Some(100);
        for k in 1..=40 {
            state.queue.next.push(queue_entry(100 + k, k as u32));
        }

        let mut sheet = QueueSheet::default();
        sheet.open = true;
        sheet.height.hold(HIGH, 0.0);
        let mut t = 0.0;

        step(&ctx, &mut sheet, &state, &mut t, Vec::new());
        let list_top = SCREEN.bottom() - SCREEN.height() * HIGH + HANDLE_H + HEAD_H;
        let handle_x = SCREEN.right() - 28.0;
        // Grab the current track, the first row.
        let start = pos2(handle_x, list_top + ROW_H * 0.5);
        step(&ctx, &mut sheet, &state, &mut t, move_to(start));
        step(&ctx, &mut sheet, &state, &mut t, Vec::new());
        step(&ctx, &mut sheet, &state, &mut t, press(start));
        step(&ctx, &mut sheet, &state, &mut t, move_to(pos2(handle_x, start.y + 12.0)));
        assert!(sheet.reorder.is_some(), "reorder should start on the handle");

        // The list scrolls far under the drag: the grabbed row leaves the
        // rows in sight, which must not end the drag or lose its row.
        sheet.auto_scroll_target = Some(1400.0);
        let held = pos2(handle_x - 120.0, 400.0);
        step(&ctx, &mut sheet, &state, &mut t, move_to(held));
        assert!(sheet.scroll_y > 700.0, "the list should have scrolled: {}", sheet.scroll_y);
        assert!(sheet.reorder.is_some(), "the drag must survive its row leaving the viewport");

        sheet.auto_scroll_target = None;
        let mut out = step(&ctx, &mut sheet, &state, &mut t, release(held));
        out.extend(step(&ctx, &mut sheet, &state, &mut t, Vec::new()));
        assert!(
            out.iter().any(|c| matches!(c, Command::MoveInQueue { entry: 100, after: true, .. })),
            "letting go far from the grabbed row must still move it, got {out:?}"
        );
        assert!(sheet.reorder.is_none(), "the drop must clear the drag");
        assert!(sheet.scroll_y > 700.0, "the drop must not teleport the list back to the press offset: {}", sheet.scroll_y);
    }

    #[test]
    fn a_scrolled_low_sheet_lets_a_downward_swipe_scroll_its_list() {
        let ctx = test_ctx();
        let mut state = ViewState::default();
        for k in 1..=20 {
            state.queue.next.push(queue_entry(k, k as u32));
        }

        let mut sheet = QueueSheet::default();
        sheet.open = true;
        sheet.height.hold(LOW, 0.0);
        let mut t = 0.0;

        step(&ctx, &mut sheet, &state, &mut t, Vec::new());
        sheet.auto_scroll_target = Some(800.0);
        step(&ctx, &mut sheet, &state, &mut t, Vec::new());
        assert!(sheet.scroll_y > 700.0, "the list should start scrolled: {}", sheet.scroll_y);

        // A downward swipe on the scrolled list body scrolls it back up
        // instead of freezing both the sheet and the list.
        step(&ctx, &mut sheet, &state, &mut t, move_to(pos2(160.0, 500.0)));
        step(&ctx, &mut sheet, &state, &mut t, press(pos2(160.0, 500.0)));
        step(&ctx, &mut sheet, &state, &mut t, move_to(pos2(160.0, 540.0)));
        step(&ctx, &mut sheet, &state, &mut t, move_to(pos2(160.0, 580.0)));
        assert!(sheet.scroll_y < 780.0, "the list must scroll with the swipe: {}", sheet.scroll_y);
        assert!((sheet.height.value(t) - LOW).abs() < 0.02, "the sheet must stay at LOW, got {}", sheet.height.value(t));
        step(&ctx, &mut sheet, &state, &mut t, release(pos2(160.0, 580.0)));
        assert_eq!(sheet.height.target(), LOW, "the released swipe must not change the stop");
    }

    #[test]
    fn opening_over_played_history_puts_the_current_track_at_the_top() {
        let ctx = test_ctx();
        let mut state = ViewState::default();
        state.queue.prev = vec![queue_entry(1, 1), queue_entry(2, 2), queue_entry(3, 3)];
        state.queue.current = Some(track_row(4));
        state.queue.current_entry = Some(4);
        state.queue.next = vec![queue_entry(5, 5), queue_entry(6, 6)];

        let mut sheet = QueueSheet::default();
        sheet.open(&ctx);
        let mut t = 0.0;
        step(&ctx, &mut sheet, &state, &mut t, Vec::new());
        for _ in 0..4 {
            step(&ctx, &mut sheet, &state, &mut t, Vec::new());
        }
        assert!(
            (sheet.scroll_y - 3.0 * ROW_H).abs() < 2.0,
            "the list should start with the history above: expected {}, got {}",
            3.0 * ROW_H,
            sheet.scroll_y
        );
        assert_eq!(sheet.last_order, vec![1, 2, 3, 4, 5, 6], "the history, the current track and what comes next");
    }

    #[test]
    fn clear_confirmation_fits_a_narrow_phone_in_both_languages() {
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(360.0, 800.0));
        for (language, dark, title, hint) in [
            (nikgob_view::LangPref::Ru, false, "Очистить 128 треков?", "Нажми ещё раз"),
            (nikgob_view::LangPref::En, true, "Clear 128 tracks?", "Tap Clear again"),
        ] {
            let ctx = test_ctx();
            let scheme = nikgob_md3e::ColorScheme::baseline(dark);
            Theme::new(scheme, dark).install(&ctx);
            let mut state = ViewState::default();
            state.prefs.language = language;
            state.queue.next.extend((1..=128).map(|i| queue_entry(i, i as u32)));
            let mut sheet = QueueSheet::default();
            sheet.open(&ctx);
            sheet.height.hold(HIGH, 0.0);
            sheet.clear_confirm_until = Some(CLEAR_CONFIRM_S);
            let mut out = Vec::new();
            let mut frame = egui::FullOutput::default();
            for time in [0.0, 0.1] {
                frame = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(time), ..Default::default() }, |ui| {
                    let _ = sheet.show(ui.ctx(), &state, 0.0, &mut out);
                });
                frame.textures_delta.clear();
            }
            let confirm = ctx.read_response(Id::new("phone-queue-clear-confirm")).expect("Clear").rect;
            assert!(confirm.height() >= 48.0 && confirm.right() <= screen.right() - 8.0 - 48.0);
            for label in [title, hint] {
                let text = frame.shapes.iter().find_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.text() == label => Some(t),
                    _ => None,
                }).expect("confirmation text");
                assert!(!text.galley.elided, "{label}");
                let bounds = text.galley.rect.translate(text.pos.to_vec2());
                assert!(bounds.left() >= 28.0 && bounds.right() <= confirm.left() - 7.0, "{label}: {bounds:?}");
            }
            assert!(out.is_empty());
        }
    }

    #[test]
    fn clear_queue_requires_inline_confirmation_and_supports_cancel_and_timeout() {
        let ctx = test_ctx();
        let mut state = ViewState::default();
        state.prefs.language = nikgob_view::LangPref::En;
        state.queue.current = Some(track_row(0));
        state.queue.current_entry = Some(10);
        for k in 1..=3 {
            state.queue.next.push(queue_entry(10 + k, k as u32));
        }

        let mut sheet = QueueSheet::default();
        sheet.open = true;
        sheet.height.hold(HIGH, 0.0);
        let mut t = 0.0;
        step(&ctx, &mut sheet, &state, &mut t, Vec::new());

        let sheet_rect = ctx.read_response(Id::new("phone-queue-bg")).expect("queue sheet").rect;
        let head = Rect::from_min_size(
            pos2(sheet_rect.left() + 16.0, sheet_rect.top() + HANDLE_H),
            vec2(sheet_rect.width() - 24.0, HEAD_H),
        );
        let clear_pos = pos2(head.right() - HEAD_BUTTON * 0.5, head.center().y);
        let cancel_pos = pos2(head.right() - 24.0, head.center().y);

        let mut out = Vec::new();
        out.extend(step(&ctx, &mut sheet, &state, &mut t, move_to(clear_pos)));
        out.extend(step(&ctx, &mut sheet, &state, &mut t, press(clear_pos)));
        out.extend(step(&ctx, &mut sheet, &state, &mut t, release(clear_pos)));
        assert!(out.is_empty(), "single tap on trash must NOT emit ClearQueue immediately: {out:?}");
        assert!(sheet.clear_confirm_until.is_some(), "single tap must arm inline confirmation");

        // Render confirmation state, verify upcoming track count prompt, and tap Cancel.
        t += 0.016;
        let mut confirm_frame = ctx.run_ui(
            egui::RawInput { screen_rect: Some(SCREEN), time: Some(t), ..Default::default() },
            |ui| {
                nikgob_md3e::update_drag_axis(ui.ctx(), 6.0);
                sheet.show(ui.ctx(), &state, 0.0, &mut out);
            },
        );
        confirm_frame.textures_delta.clear();
        let texts: Vec<String> = confirm_frame
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(txt) => Some(txt.galley.text().to_owned()),
                _ => None,
            })
            .collect();
        assert!(texts.iter().any(|x| x == "Clear 3 tracks?"), "{texts:?}");

        out.extend(step(&ctx, &mut sheet, &state, &mut t, move_to(cancel_pos)));
        out.extend(step(&ctx, &mut sheet, &state, &mut t, press(cancel_pos)));
        out.extend(step(&ctx, &mut sheet, &state, &mut t, release(cancel_pos)));
        assert!(out.is_empty(), "cancelling must not emit ClearQueue: {out:?}");
        assert!(sheet.clear_confirm_until.is_none(), "cancel must disarm confirmation");

        // Re-arm and advance time past CLEAR_CONFIRM_S -> auto-reverts without clearing.
        step(&ctx, &mut sheet, &state, &mut t, Vec::new());
        step(&ctx, &mut sheet, &state, &mut t, move_to(clear_pos));
        step(&ctx, &mut sheet, &state, &mut t, press(clear_pos));
        step(&ctx, &mut sheet, &state, &mut t, release(clear_pos));
        assert!(sheet.clear_confirm_until.is_some());
        t += CLEAR_CONFIRM_S + 0.5;
        out.extend(step(&ctx, &mut sheet, &state, &mut t, Vec::new()));
        assert!(out.is_empty());
        assert!(sheet.clear_confirm_until.is_none(), "confirmation must auto-expire");

        // Re-arm and tap the Confirm pill -> emits Command::ClearQueue.
        step(&ctx, &mut sheet, &state, &mut t, move_to(clear_pos));
        step(&ctx, &mut sheet, &state, &mut t, press(clear_pos));
        step(&ctx, &mut sheet, &state, &mut t, release(clear_pos));
        step(&ctx, &mut sheet, &state, &mut t, Vec::new());
        let confirm_rect = ctx
            .read_response(Id::new("phone-queue-clear-confirm"))
            .expect("inline confirm pill")
            .rect;
        out.extend(step(&ctx, &mut sheet, &state, &mut t, move_to(confirm_rect.center())));
        out.extend(step(&ctx, &mut sheet, &state, &mut t, press(confirm_rect.center())));
        out.extend(step(&ctx, &mut sheet, &state, &mut t, release(confirm_rect.center())));
        assert_eq!(out, vec![Command::ClearQueue]);
        assert!(sheet.clear_confirm_until.is_none());
    }

    #[test]
    fn duplicate_tracks_in_queue_highlight_only_the_active_entry() {
        let ctx = test_ctx();
        let scheme = Theme::get(&ctx).scheme;
        let track_a = track_row(0);
        let track_b = track_row(1);
        assert_ne!(track_a.id, track_b.id);

        // Queue: [track_a (entry 10), track_b (entry 20), track_a (entry 30)].
        // Case 1: entry 10 at index 0 is active; entry 30 at index 2 is a duplicate.
        let mut state_at_0 = ViewState::default();
        state_at_0.player.status = nikgob_view::Status::Playing;
        state_at_0.player.current = Some(track_a.clone());
        state_at_0.queue.current = Some(track_a.clone());
        state_at_0.queue.current_entry = Some(10);
        state_at_0.queue.next = vec![
            nikgob_view::QueueEntry { entry: 20, track: track_b.clone(), why: None },
            nikgob_view::QueueEntry { entry: 30, track: track_a.clone(), why: None },
        ];

        // Case 2: same three entries, now entry 30 at index 2 is active; entry 10 is in prev.
        let mut state_at_2 = ViewState::default();
        state_at_2.player.status = nikgob_view::Status::Playing;
        state_at_2.player.current = Some(track_a.clone());
        state_at_2.queue.prev = vec![
            nikgob_view::QueueEntry { entry: 10, track: track_a.clone(), why: None },
            nikgob_view::QueueEntry { entry: 20, track: track_b.clone(), why: None },
        ];
        state_at_2.queue.current = Some(track_a.clone());
        state_at_2.queue.current_entry = Some(30);

        // Lists outside the queue still highlight by track_id.
        assert!(Look::list_with_peer(&track_a, &state_at_0, false).playing);
        assert!(!Look::list_with_peer(&track_b, &state_at_0, false).playing);

        let mut sheet = QueueSheet::default();
        sheet.open = true;
        sheet.height.hold(HIGH, 0.0);
        let mut t = 0.0;

        let run_frame = |sheet: &mut QueueSheet,
                         state: &ViewState,
                         t: &mut f64,
                         dt: f64,
                         events: Vec<egui::Event>|
         -> (egui::FullOutput, Vec<Command>, HashMap<u64, Rect>) {
            *t += dt;
            let mut out = Vec::new();
            let mut rects = HashMap::new();
            let mut frame = ctx.run_ui(
                egui::RawInput { screen_rect: Some(SCREEN), time: Some(*t), events, ..Default::default() },
                |ui| {
                    nikgob_md3e::update_drag_axis(ui.ctx(), 6.0);
                    sheet.show(ui.ctx(), state, 0.0, &mut out);
                    // Read each row's rect before `end_pass` swaps `this_pass` and `prev_pass`,
                    // so moving rows never compare against the previous pass's rect.
                    for entry in [10_u64, 20, 30] {
                        if let Some(resp) = ui.ctx().read_response(Id::new(("phone-queue-row", entry))) {
                            rects.insert(
                                entry,
                                Rect::from_min_max(pos2(SCREEN.left(), resp.rect.top()), pos2(SCREEN.right(), resp.rect.bottom())),
                            );
                        }
                    }
                },
            );
            frame.textures_delta.clear();
            (frame, out, rects)
        };

        let near_color = |a: egui::Color32, b: egui::Color32| {
            a.r().abs_diff(b.r()) <= 2
                && a.g().abs_diff(b.g()) <= 2
                && a.b().abs_diff(b.b()) <= 2
                && a.a().abs_diff(b.a()) <= 2
        };

        let inspect_row = |frame: &egui::FullOutput, row: Rect| -> (bool, bool, usize) {
            let mark = rows::current_mark(row);
            let thumb = rows::thumb_rect(row);
            let scrim_fill = egui::Color32::from_black_alpha(110);
            let mut has_bg = false;
            let mut has_scrim = false;
            let mut eq_bars = 0usize;
            for clipped in &frame.shapes {
                match &clipped.shape {
                    egui::Shape::Rect(r) => {
                        if near_color(r.fill, scheme.secondary_container)
                            && (r.rect.width() - mark.width()).abs() < 1.5
                            && (r.rect.height() - mark.height()).abs() < 1.5
                            && (r.rect.center() - mark.center()).length() < 1.5
                        {
                            has_bg = true;
                        }
                        if r.fill == scrim_fill
                            && (r.rect.width() - thumb.width()).abs() < 1.5
                            && (r.rect.height() - thumb.height()).abs() < 1.5
                            && (r.rect.center() - thumb.center()).length() < 1.5
                        {
                            has_scrim = true;
                        }
                        if r.fill == egui::Color32::WHITE
                            && r.rect.width() < 8.0
                            && thumb.contains_rect(r.rect)
                        {
                            eq_bars += 1;
                        }
                    }
                    egui::Shape::Path(p) => {
                        if p.fill == egui::Color32::WHITE
                            && !p.points.is_empty()
                            && p.points.iter().all(|pt| thumb.contains(*pt))
                        {
                            eq_bars += 1;
                        }
                    }
                    _ => {}
                }
            }
            (has_bg, has_scrim, eq_bars)
        };

        // Case 1: only entry 10 (index 0) is highlighted; duplicate entry 30 (index 2) is not.
        // Frame 0 is egui's invisible Area sizing pass (`AreaState` is not yet cached); frame 1 paints the sheet.
        let _ = run_frame(&mut sheet, &state_at_0, &mut t, 0.016, Vec::new());
        let (frame0, _, rects0) = run_frame(&mut sheet, &state_at_0, &mut t, 0.016, Vec::new());
        let r10 = rects0[&10];
        let r20 = rects0[&20];
        let r30 = rects0[&30];
        assert_eq!(inspect_row(&frame0, r10), (true, true, 4), "active entry 10 must be highlighted with equalizer");
        assert_eq!(inspect_row(&frame0, r20), (false, false, 0), "entry 20 must not be highlighted");
        assert_eq!(inspect_row(&frame0, r30), (false, false, 0), "duplicate entry 30 must not be highlighted");

        // Tapping the duplicate row jumps to entry 30 specifically.
        let tap_30 = pos2(r30.left() + 120.0, r30.center().y);
        let _ = run_frame(&mut sheet, &state_at_0, &mut t, 0.016, move_to(tap_30));
        let _ = run_frame(&mut sheet, &state_at_0, &mut t, 0.016, press(tap_30));
        let (_, tap_out, _) = run_frame(&mut sheet, &state_at_0, &mut t, 0.016, release(tap_30));
        assert_eq!(tap_out, vec![Command::PlayQueueEntry(30)]);

        // Lifting (dragging) the duplicate row must also never mark it as playing.
        let handle_30 = pos2(r30.right() - 28.0, r30.center().y);
        let lifted_pos = pos2(handle_30.x, handle_30.y - 12.0);
        let _ = run_frame(&mut sheet, &state_at_0, &mut t, 0.016, move_to(handle_30));
        let _ = run_frame(&mut sheet, &state_at_0, &mut t, 0.016, Vec::new());
        let _ = run_frame(&mut sheet, &state_at_0, &mut t, 0.016, press(handle_30));
        let _ = run_frame(&mut sheet, &state_at_0, &mut t, 0.016, move_to(lifted_pos));
        assert_eq!(sheet.reorder.map(|r| r.entry), Some(30), "duplicate entry 30 should be lifted");
        let (drag_frame, _, drag_rects) = run_frame(&mut sheet, &state_at_0, &mut t, 0.016, move_to(lifted_pos));
        assert_eq!(inspect_row(&drag_frame, drag_rects[&10]), (true, true, 4), "active entry 10 stays highlighted during drag");
        assert_eq!(inspect_row(&drag_frame, drag_rects[&30]), (false, false, 0), "lifted duplicate entry 30 must not be highlighted");
        let _ = run_frame(&mut sheet, &state_at_0, &mut t, 0.016, release(lifted_pos));
        let _ = run_frame(&mut sheet, &state_at_0, &mut t, 0.016, Vec::new());
        assert!(sheet.reorder.is_none());

        // Case 2: active entry moves to entry 30 (index 2); settle highlight & drop springs and verify
        // only entry 30 is highlighted while former active duplicate entry 10 in prev is not.
        let _ = run_frame(&mut sheet, &state_at_2, &mut t, 0.016, Vec::new());
        let (frame2, _, rects2) = run_frame(&mut sheet, &state_at_2, &mut t, 1.0, Vec::new());
        let r10_after = rects2[&10];
        let r20_after = rects2[&20];
        let r30_after = rects2[&30];
        assert_eq!(inspect_row(&frame2, r10_after), (false, false, 0), "played duplicate entry 10 must no longer be highlighted");
        assert_eq!(inspect_row(&frame2, r20_after), (false, false, 0), "entry 20 must not be highlighted");
        assert_eq!(inspect_row(&frame2, r30_after), (true, true, 4), "active entry 30 must be highlighted with equalizer");

        // Tapping the earlier duplicate in prev jumps back to entry 10 specifically.
        let tap_10 = pos2(r10_after.left() + 120.0, r10_after.center().y);
        let _ = run_frame(&mut sheet, &state_at_2, &mut t, 0.016, move_to(tap_10));
        let _ = run_frame(&mut sheet, &state_at_2, &mut t, 0.016, press(tap_10));
        let (_, tap_back_out, _) = run_frame(&mut sheet, &state_at_2, &mut t, 0.016, release(tap_10));
        assert_eq!(tap_back_out, vec![Command::PlayQueueEntry(10)]);
    }

    #[test]
    fn swipe_down_dismiss_clears_open_and_stops_swallowing_taps_while_closing() {
        let ctx = test_ctx();
        let mut state = ViewState::default();
        state.queue.current = Some(track_row(0));
        state.queue.current_entry = Some(10);
        let mut sheet = QueueSheet::default();
        sheet.open = true;
        sheet.height.hold(LOW, 0.0);
        let mut t = 0.0;

        step(&ctx, &mut sheet, &state, &mut t, Vec::new());
        step(&ctx, &mut sheet, &state, &mut t, Vec::new());
        let handle = pos2(196.0, SCREEN.bottom() - SCREEN.height() * LOW + 14.0);
        step(&ctx, &mut sheet, &state, &mut t, press(handle));
        step(&ctx, &mut sheet, &state, &mut t, move_to(pos2(196.0, handle.y + 80.0)));
        step(&ctx, &mut sheet, &state, &mut t, move_to(pos2(196.0, handle.y + 280.0)));
        step(&ctx, &mut sheet, &state, &mut t, release(pos2(196.0, handle.y + 280.0)));
        assert!(!sheet.is_open(), "swipe-down dismiss must clear open immediately");

        // While animating out, scrim and sheet areas must be non-interactable.
        step(&ctx, &mut sheet, &state, &mut t, Vec::new());
        let scrim_layer = egui::LayerId::new(Order::Foreground, Id::new("phone-queue-scrim"));
        let sheet_layer = egui::LayerId::new(Order::Foreground, Id::new("phone-queue"));
        assert_ne!(ctx.layer_id_at(pos2(196.0, 200.0)), Some(scrim_layer));
        assert_ne!(ctx.layer_id_at(pos2(196.0, 780.0)), Some(sheet_layer));
    }

    #[test]
    fn abandoned_external_drag_without_pointer_down_cancels_and_settles() {
        let ctx = test_ctx();
        let state = ViewState::default();
        let mut sheet = QueueSheet::default();
        let mut t = 0.0;
        sheet.external_drag_move(-40.0);
        assert!(sheet.is_open());

        // No pointer down: abandoned external drag cancels and settles closed.
        step(&ctx, &mut sheet, &state, &mut t, Vec::new());
        assert!(!sheet.is_open());
        assert_eq!(sheet.height.target(), 0.0);
    }

    #[test]
    fn reorder_handle_hold_and_swipe_never_triggers_row_menu_or_remove() {
        let ctx = test_ctx();
        let mut state = ViewState::default();
        state.queue.current = Some(track_row(0));
        state.queue.current_entry = Some(100);
        state.queue.next.push(queue_entry(101, 1));
        state.queue.next.push(queue_entry(102, 2));

        let mut sheet = QueueSheet::default();
        sheet.open = true;
        sheet.height.hold(HIGH, 0.0);
        let mut t = 0.0;
        let run = |sheet: &mut QueueSheet, t: &mut f64, events: Vec<egui::Event>| {
            *t += 0.02;
            let mut out = Vec::new();
            let mut opened_menu = None;
            let mut done = ctx.run_ui(
                egui::RawInput { screen_rect: Some(SCREEN), time: Some(*t), events, ..Default::default() },
                |ui| {
                    nikgob_md3e::update_drag_axis(ui.ctx(), 6.0);
                    opened_menu = sheet.show(ui.ctx(), &state, 0.0, &mut out);
                },
            );
            done.textures_delta.clear();
            (opened_menu, out)
        };

        run(&mut sheet, &mut t, Vec::new());
        run(&mut sheet, &mut t, Vec::new());
        let list_top = SCREEN.bottom() - SCREEN.height() * HIGH + HANDLE_H + HEAD_H;
        let handle = pos2(SCREEN.right() - 28.0, list_top + ROW_H * 1.5);
        run(&mut sheet, &mut t, move_to(handle));
        run(&mut sheet, &mut t, press(handle));
        // Hold past LONG_PRESS on the handle, then swipe left.
        for _ in 0..25 {
            let (menu, out) = run(&mut sheet, &mut t, move_to(handle));
            assert!(menu.is_none(), "holding reorder handle must not open row menu");
            assert!(out.is_empty());
        }
        let swiped = pos2(handle.x - 90.0, handle.y);
        run(&mut sheet, &mut t, move_to(swiped));
        let (menu, out) = run(&mut sheet, &mut t, release(swiped));
        assert!(menu.is_none());
        assert!(!out.iter().any(|c| matches!(c, Command::RemoveFromQueue(_))), "handle swipe must not remove row: {out:?}");
    }
}

