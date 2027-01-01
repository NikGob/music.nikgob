//! Overlays launched from the full-screen player:
//! - [`SleepSheet`] — MD3 Expressive sleep timer bottom sheet with stepped dot
//!   slider (5..=120 min), save-as-default button, end-of-track / end-of-queue
//!   shortcuts, reset/cancel/OK actions, and spring swipe-down dismissal.
//! - [`LyricsSheet`] — lyrics source selector, inline highlight style / unit /
//!   alignment / timing offset controls, save/restore, and full-body swipe-down
//!   to dismiss (opened from `•••`).

use std::time::{Duration, Instant};

use egui::{
    Area, Color32, Context, Id, Key, LayerId, Modifiers, Order, Pos2, Rect, Sense, Stroke, Ui,
    UiBuilder, pos2, vec2,
};
use nikgob_core::i18n::{Locale, karaoke_in, lyrics_in, mobile_in, plural_forms, screens as i18n_screens, screens_in};
use nikgob_md3e::components::paint::{self, Radii};
use nikgob_md3e::components::{BottomSheet, Size, Switch, anim};
use nikgob_md3e::screens::phone;
use nikgob_md3e::tokens::Elevation;
use nikgob_md3e::{Icon, Theme, TypeRole};
use nikgob_view::{Command, LyricsAvail, PrefPatch, SleepChoice, SleepContext, ViewState};

use crate::gesture::{self, Sprung};
use crate::text;

const ROW_H: f32 = 54.0;
const SUB_ROW_H: f32 = 64.0;
const SEG_ROW_H: f32 = 84.0;
const ROW_GAP: f32 = 3.0;
const GROUP_END: f32 = 20.0;
const GROUP_INNER: f32 = 6.0;

const SLEEP_MIN: u16 = 5;
const SLEEP_MAX: u16 = 120;
const SLEEP_STEP: u16 = 5;
const SLEEP_TICKS: usize = 24; // 5..=120 in steps of 5

fn row_radii(i: usize, n: usize) -> Radii {
    let top = if i == 0 { GROUP_END } else { GROUP_INNER };
    let bottom = if i + 1 >= n { GROUP_END } else { GROUP_INNER };
    Radii([top, top, bottom, bottom])
}

fn snap_sleep_minutes(raw: u16) -> u16 {
    let clamped = raw.clamp(SLEEP_MIN, SLEEP_MAX);
    ((clamped + SLEEP_STEP / 2) / SLEEP_STEP * SLEEP_STEP).clamp(SLEEP_MIN, SLEEP_MAX)
}

fn fmt_sleep_minutes(loc: Locale, m: u16) -> String {
    let scr = screens_in(loc);
    if m % 60 == 0 {
        let h = u64::from(m / 60);
        format!("{h} {}", plural_forms(loc, h, &scr.hours))
    } else if m > 60 && m % 30 == 0 {
        i18n_screens::fmt_half_hour_in(loc, u64::from(m / 60))
    } else {
        format!("{m} {}", plural_forms(loc, u64::from(m), &scr.minutes))
    }
}

/// MD3 Expressive sleep timer bottom sheet.
pub struct SleepSheet {
    open: bool,
    minutes: u16,
    needs_init: bool,
    dragging: bool,
}

impl Default for SleepSheet {
    fn default() -> Self {
        Self { open: false, minutes: 30, needs_init: true, dragging: false }
    }
}

impl SleepSheet {
    pub fn open(&mut self) {
        self.open = true;
        self.needs_init = true;
        self.dragging = false;
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn close(&mut self) {
        self.open = false;
        self.dragging = false;
    }

    pub fn cancel_drag(&mut self) {
        self.dragging = false;
    }

    pub fn show(&mut self, ctx: &Context, state: &ViewState, out: &mut Vec<Command>) {
        if self.open && self.needs_init {
            self.needs_init = false;
            self.minutes = snap_sleep_minutes(state.prefs.sleep_default_mins);
        }

        let id = Id::new("phone-sleep-sheet");
        let theme = Theme::get(ctx);
        let (s, motion) = (theme.scheme, theme.motion);
        let screen = ctx.content_rect();
        let loc = state.prefs.resolved_locale();
        let m = mobile_in(loc);
        let scr = screens_in(loc);
        let p = &state.player;
        let running = p.sleep.as_ref().map(|sl| sl.choice);
        let context = SleepContext::of(p);
        let countdown_text = p.sleep.as_ref().map(|sl| {
            sl.left(p, Instant::now())
                .map(|d| i18n_screens::fmt_sleep_left_in(loc, d.as_secs()))
                .unwrap_or_else(|| phone::sleep_choice_label(sl.choice, context))
        });

        let mut close_now = false;
        let mut picked: Option<SleepChoice> = None;
        let countdown_h = if countdown_text.is_some() { 36.0 } else { 0.0 };
        let sheet_h = 36.0 + 32.0 + countdown_h + 48.0 + 58.0 + 52.0 + 50.0 + 64.0 + 16.0;

        let mut open = self.open;
        let _ = BottomSheet::with_id(id)
            .height(sheet_h)
            .max_width(screen.width().min(520.0))
            .header_height(36.0)
            .padding(20.0, 16.0)
            .show(ctx, &mut open, |ui| {
                let inner_w = ui.available_width().max(200.0);
                ui.spacing_mut().item_spacing.y = 0.0;

                // 1) Centered title + optional active countdown pill.
                let title_style = TypeRole::HeadlineSmall.style();
                let (tr, _) = ui.allocate_exact_size(vec2(inner_w, title_style.line_height), Sense::hover());
                let tg = text::line(ui, scr.sleep_timer, title_style, s.on_surface, inner_w);
                ui.painter().galley(
                    pos2(tr.center().x - tg.size().x * 0.5, tr.center().y - tg.size().y * 0.5),
                    tg,
                    s.on_surface,
                );

                if let Some(left) = &countdown_text {
                    ui.add_space(8.0);
                    let (pr, _) = ui.allocate_exact_size(vec2(inner_w, 28.0), Sense::hover());
                    let ps = TypeRole::LabelLarge.emphasized();
                    let g = text::line(ui, left.clone(), ps, s.on_primary_container, inner_w - 48.0);
                    let icon_sz = 16.0;
                    let pw = (12.0 + icon_sz + 6.0 + g.size().x + 12.0).min(inner_w);
                    let pill = Rect::from_center_size(pr.center(), vec2(pw, 28.0));
                    paint::container(ui.painter(), pill, Radii::all(14.0), s.primary_container, Stroke::NONE);
                    let ic_x = pill.left() + 12.0 + icon_sz * 0.5;
                    Icon::Bedtime
                        .widget(true, s.on_primary_container, icon_sz)
                        .paint_at(ui, Rect::from_center_size(pos2(ic_x, pill.center().y), vec2(icon_sz, icon_sz)));
                    ui.painter().galley(
                        pos2(pill.left() + 12.0 + icon_sz + 6.0, pill.center().y - g.size().y * 0.5),
                        g,
                        s.on_primary_container,
                    );
                }

                // 2) Centered live value readout.
                ui.add_space(16.0);
                let readout = fmt_sleep_minutes(loc, self.minutes);
                let rs = TypeRole::HeadlineSmall.emphasized();
                let (vr, _) = ui.allocate_exact_size(vec2(inner_w, rs.line_height), Sense::hover());
                let vg = text::line(ui, readout, rs, s.primary, inner_w);
                ui.painter().galley(
                    pos2(vr.center().x - vg.size().x * 0.5, vr.center().y - vg.size().y * 0.5),
                    vg,
                    s.primary,
                );

                // 3) Stepped dot slider (5..=120 min, step 5, 24 discrete ticks).
                ui.add_space(10.0);
                self.paint_stepped_slider(ui, id.with("slider"), inner_w);

                // 4) Centered "Set as default" + End-of-track / End-of-queue pills.
                ui.add_space(14.0);
                let is_default = state.prefs.sleep_default_mins == self.minutes;
                let def_label = if is_default { m.sleep_default_saved } else { m.sleep_set_default };
                let (def_row, _) = ui.allocate_exact_size(vec2(inner_w, 38.0), Sense::hover());
                let ls = TypeRole::LabelLarge.emphasized();
                let def_g = text::line(
                    ui,
                    def_label,
                    ls,
                    if is_default { s.on_secondary_container } else { s.primary },
                    inner_w - 48.0,
                );
                let def_icon_w = if is_default { 22.0 } else { 0.0 };
                let def_w = (def_g.size().x + def_icon_w + 32.0).min(inner_w);
                let def_rect = Rect::from_center_size(def_row.center(), vec2(def_w, 36.0));
                let def_id = id.with("set-default");
                let def_resp = ui.interact(def_rect.expand2(vec2(4.0, 6.0)), def_id, Sense::click());
                let def_radii = Radii::all(18.0);
                let (def_fill, def_stroke, def_ink) = if is_default {
                    (s.secondary_container, Stroke::NONE, s.on_secondary_container)
                } else {
                    (Color32::TRANSPARENT, Stroke::new(1.0, s.outline_variant), s.primary)
                };
                paint::container(ui.painter(), def_rect, def_radii, def_fill, def_stroke);
                let def_layer = anim::fraction(
                    ui.ctx(),
                    def_id.with("l"),
                    if def_resp.is_pointer_button_down_on() { 0.10 } else { 0.0 },
                    motion.fast_effects,
                );
                paint::state_layer(ui.painter(), def_rect, def_radii, def_ink, def_layer);
                let content_w = def_icon_w + def_g.size().x;
                let mut cx = def_rect.center().x - content_w * 0.5;
                if is_default {
                    Icon::Check
                        .widget(true, def_ink, 16.0)
                        .paint_at(ui, Rect::from_center_size(pos2(cx + 8.0, def_rect.center().y), vec2(16.0, 16.0)));
                    cx += def_icon_w;
                }
                ui.painter().galley(pos2(cx, def_rect.center().y - def_g.size().y * 0.5), def_g, def_ink);
                if def_resp.clicked() && !is_default {
                    out.push(Command::SetPref(PrefPatch::SleepDefaultMins(self.minutes)));
                }

                // End of track / End of queue side-by-side tonal pills.
                ui.add_space(10.0);
                let has_track = p.current.is_some();
                let (end_row, _) = ui.allocate_exact_size(vec2(inner_w, 40.0), Sense::hover());
                let gap = 8.0;
                let half_w = ((inner_w - gap) * 0.5).max(48.0);
                let track_r = Rect::from_min_size(end_row.min, vec2(half_w, 40.0));
                let queue_r = Rect::from_min_size(pos2(track_r.right() + gap, end_row.top()), vec2(half_w, 40.0));
                if dialog_pill(ui, track_r, id.with("track-end"), m.sleep_track_end, running == Some(SleepChoice::TrackEnd), has_track) {
                    picked = Some(SleepChoice::TrackEnd);
                }
                if dialog_pill(ui, queue_r, id.with("queue-end"), m.sleep_queue_end, running == Some(SleepChoice::ContextEnd), has_track) {
                    picked = Some(SleepChoice::ContextEnd);
                }

                // 5) Bottom action row: Reset (left) | Cancel, OK (right).
                ui.add_space(16.0);
                let (act_row, _) = ui.allocate_exact_size(vec2(inner_w, 48.0), Sense::hover());
                let act_style = TypeRole::LabelLarge.emphasized();
                let max_button = (inner_w - 12.0) / 3.0;
                let reset_on = running.is_some();
                let reset_ink = if reset_on { s.error } else { s.on_surface_variant.gamma_multiply(0.45) };
                let rg = text::line(ui, m.sleep_reset, act_style, reset_ink, 110.0);
                let reset_w = (rg.size().x + 20.0).max(64.0).min(max_button);
                let reset_rect = Rect::from_min_size(pos2(act_row.left(), act_row.center().y - 18.0), vec2(reset_w, 36.0));
                if action_button(ui, reset_rect, id.with("reset"), m.sleep_reset, Color32::TRANSPARENT, reset_ink, reset_on) {
                    picked = Some(SleepChoice::Off);
                }

                let ok_g = text::line(ui, m.sleep_ok, act_style, s.on_primary, 88.0);
                let ok_w = (ok_g.size().x + 28.0).max(64.0).min(max_button);
                let ok_rect = Rect::from_min_size(pos2(act_row.right() - ok_w, act_row.center().y - 18.0), vec2(ok_w, 36.0));
                if action_button(ui, ok_rect, id.with("ok"), m.sleep_ok, s.primary, s.on_primary, true) {
                    picked = Some(SleepChoice::Minutes(self.minutes));
                }

                let cancel_g = text::line(ui, m.sleep_cancel, act_style, s.primary, 100.0);
                let cancel_w = (cancel_g.size().x + 20.0).max(64.0).min(inner_w - reset_w - ok_w - 12.0);
                let cancel_rect = Rect::from_min_size(pos2(ok_rect.left() - 6.0 - cancel_w, act_row.center().y - 18.0), vec2(cancel_w, 36.0));
                if action_button(ui, cancel_rect, id.with("cancel"), m.sleep_cancel, Color32::TRANSPARENT, s.primary, true) {
                    close_now = true;
                }
            });

        self.open = open;
        if let Some(c) = picked {
            out.push(Command::SleepTimer(c));
            self.close();
            ctx.request_repaint();
        } else if close_now || !self.open {
            self.close();
            if close_now {
                ctx.request_repaint();
            }
        }
        if running.is_some() && self.open {
            ctx.request_repaint_after(Duration::from_secs(1));
        }
    }

    fn paint_stepped_slider(&mut self, ui: &mut Ui, id: Id, width: f32) {
        let ctx = ui.ctx().clone();
        let theme = Theme::get(&ctx);
        let s = theme.scheme;
        let touch = nikgob_md3e::is_touch_mode(&ctx);
        let size = vec2(width, 48.0);
        let (rect, resp) = if touch {
            let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
            (rect, ui.interact(rect, id, Sense::click()))
        } else {
            ui.allocate_exact_size(size, Sense::click_and_drag())
        };
        let pad = 8.0;
        let track_l = rect.left() + pad;
        let track_r = rect.right() - pad;
        let track_w = (track_r - track_l).max(1.0);
        let cy = rect.center().y;

        let pos = if touch {
            let (live, commit) = nikgob_md3e::components::slider::scroll_slider_touch(ui, id, rect, vec2(12.0, 4.0));
            self.dragging = live.is_some();
            live.or(commit)
        } else {
            self.dragging = resp.dragged() || resp.is_pointer_button_down_on();
            if self.dragging {
                nikgob_md3e::set_control_drag(&ctx);
            }
            let active = resp.drag_started() || resp.dragged() || resp.clicked()
                || (resp.is_pointer_button_down_on() && ctx.input(|i| i.pointer.primary_pressed()));
            ctx.input(|i| i.pointer.interact_pos().or(i.pointer.latest_pos())).filter(|_| active)
        };
        if let Some(pos) = pos {
            let f = ((pos.x - track_l) / track_w).clamp(0.0, 1.0);
            let idx = (f * (SLEEP_TICKS - 1) as f32).round().clamp(0.0, (SLEEP_TICKS - 1) as f32) as u16;
            self.minutes = SLEEP_MIN + idx * SLEEP_STEP;
        }
        let target_f = f32::from(self.minutes.saturating_sub(SLEEP_MIN)) / f32::from(SLEEP_MAX - SLEEP_MIN);
        let frac = if self.dragging {
            anim::snap_f32(&ctx, id.with("f"), target_f);
            target_f
        } else {
            anim::f32(&ctx, id.with("f"), target_f, theme.motion.fast_spatial).clamp(0.0, 1.0)
        };
        let thumb_x = track_l + frac * track_w;
        let track_h = 12.0;
        let half_h = track_h * 0.5;
        let gap = 6.0;
        let painter = ui.painter();

        // Active track (left of handle).
        let act_r = (thumb_x - gap).clamp(track_l, track_r);
        if act_r - track_l > 2.0 {
            let active = Rect::from_min_max(pos2(track_l, cy - half_h), pos2(act_r, cy + half_h));
            paint::container(painter, active, Radii::sides(half_h, 2.0), s.primary, Stroke::NONE);
        }

        // Inactive track (right of handle).
        let inact_l = (thumb_x + gap).clamp(track_l, track_r);
        if track_r - inact_l > 2.0 {
            let inactive = Rect::from_min_max(pos2(inact_l, cy - half_h), pos2(track_r, cy + half_h));
            paint::container(painter, inactive, Radii::sides(2.0, half_h), s.secondary_container, Stroke::NONE);
        }

        // 24 discrete step dots along both active & inactive track segments.
        for i in 0..SLEEP_TICKS {
            let tick_x = track_l + (i as f32 / (SLEEP_TICKS - 1) as f32) * track_w;
            if (tick_x - thumb_x).abs() < gap + 2.5 {
                continue;
            }
            let dot_color = if tick_x < thumb_x {
                s.on_primary.gamma_multiply(0.55)
            } else {
                s.on_secondary_container.gamma_multiply(0.45)
            };
            painter.circle_filled(pos2(tick_x, cy), 1.6, dot_color);
        }

        // Vertical rounded pill handle (4x32 dp, narrows gently to 3 dp while pressed).
        let hw = anim::f32(&ctx, id.with("hw"), if self.dragging { 3.0 } else { 4.0 }, theme.motion.fast_spatial);
        let handle = Rect::from_center_size(pos2(thumb_x, cy), vec2(hw, 32.0));
        paint::container(painter, handle, Radii::all(hw * 0.5), s.primary, Stroke::NONE);
    }
}

fn dialog_pill(ui: &mut Ui, rect: Rect, id: Id, label: &str, selected: bool, enabled: bool) -> bool {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let resp = ui.interact(rect.expand2(vec2(0.0, 4.0)), id, if enabled { Sense::click() } else { Sense::hover() });
    let radii = Radii::all(rect.height() * 0.5);
    let alpha = if enabled { 1.0 } else { 0.38 };
    let (fill, ink) = if selected {
        (s.primary_container, s.on_primary_container)
    } else {
        (s.secondary_container.gamma_multiply(0.85), s.on_secondary_container)
    };
    paint::container(ui.painter(), rect, radii, fill.gamma_multiply(alpha), Stroke::NONE);
    if enabled {
        let layer = anim::fraction(ui.ctx(), id.with("l"), if resp.is_pointer_button_down_on() { 0.10 } else { 0.0 }, theme.motion.fast_effects);
        paint::state_layer(ui.painter(), rect, radii, ink, layer);
    }
    let st = TypeRole::LabelLarge.emphasized();
    let g = text::line(ui, label, st, ink.gamma_multiply(alpha), (rect.width() - 20.0).max(16.0));
    ui.painter().galley(pos2(rect.center().x - g.size().x * 0.5, rect.center().y - g.size().y * 0.5), g, ink.gamma_multiply(alpha));
    enabled && resp.clicked()
}

#[cfg(test)]
#[test]
fn sleep_slider_adjusts_sideways_and_yields_a_downward_swipe_to_the_sheet() {
    use crate::gesture::touch_test::{button, context, frame};
    use egui::Event::PointerMoved;

    let ctx = context();
    let mut state = ViewState::default();
    state.prefs.sleep_default_mins = 30;
    let mut sheet = SleepSheet::default();
    sheet.open();
    let mut step = |events| frame(&ctx, events, |ui| {
        let mut out = vec![];
        sheet.show(ui.ctx(), &state, &mut out);
        assert!(out.is_empty());
        (sheet.minutes, sheet.dragging, nikgob_md3e::is_control_drag(ui.ctx()), sheet.is_open())
    });
    for _ in 0..40 {
        step(vec![]);
    }
    let slider = Id::new("phone-sleep-sheet").with("slider");
    let rect = ctx.read_response(slider).unwrap().rect;
    let start = rect.center();
    assert_eq!(step(button(start, true)), (30, false, false, true));
    let end = rect.right_center() - vec2(8.0, 0.0);
    assert_eq!(step(vec![PointerMoved(end)]), (120, true, true, true));
    assert_eq!(step(button(end, false)).0, 120);
    step(vec![]);
    step(vec![]);
    assert_eq!(step(button(start, true)).0, 120);
    let down = start + vec2(3.0, 148.0);
    let (minutes, dragging, _, _) = step(vec![PointerMoved(down)]);
    assert_eq!((minutes, dragging), (120, false));
    let (minutes, _, _, open) = step(button(down, false));
    assert_eq!(minutes, 120);
    assert!(!open);
}

fn action_button(ui: &mut Ui, rect: Rect, id: Id, label: &str, fill: Color32, ink: Color32, enabled: bool) -> bool {
    let theme = Theme::get(ui.ctx());
    let resp = ui.interact(rect.expand2(vec2(2.0, 6.0)), id, if enabled { Sense::click() } else { Sense::hover() });
    let radii = Radii::all(rect.height() * 0.5);
    if fill.a() > 0 {
        paint::container(ui.painter(), rect, radii, fill, Stroke::NONE);
    }
    if enabled {
        let layer = anim::fraction(ui.ctx(), id.with("l"), if resp.is_pointer_button_down_on() { 0.10 } else { 0.0 }, theme.motion.fast_effects);
        paint::state_layer(ui.painter(), rect, radii, ink, layer);
    }
    let st = TypeRole::LabelLarge.emphasized();
    let g = text::line(ui, label, st, ink, (rect.width() - 12.0).max(16.0));
    ui.painter().galley(pos2(rect.center().x - g.size().x * 0.5, rect.center().y - g.size().y * 0.5), g, ink);
    enabled && resp.clicked()
}

#[derive(Clone, Copy, Debug)]
struct LyricsDrag {
    origin: Pos2,
    in_header: bool,
    active: bool,
    last_y: f32,
    last_at: f64,
    vel_y: f32,
}

/// Mobile lyrics options bottom sheet (opened from `•••` on the lyrics screen).
pub struct LyricsSheet {
    open: bool,
    /// Animated reveal progress: 0.0 closed .. 1.0 open.
    reveal: Sprung,
    drag: Option<LyricsDrag>,
    scroll_y: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LyricsSheetAction {
    None,
    OpenSettings,
    OpenKaraoke,
}

impl Default for LyricsSheet {
    fn default() -> Self {
        Self { open: false, reveal: Sprung::at(0.0), drag: None, scroll_y: 0.0 }
    }
}

impl LyricsSheet {
    pub fn open(&mut self) {
        self.open = true;
        self.drag = None;
        self.scroll_y = 0.0;
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn is_visible(&self, now: f64) -> bool {
        self.is_open() || self.reveal.value(now) > 0.004
    }

    pub fn close(&mut self) {
        self.open = false;
        self.drag = None;
    }

    pub fn cancel_drag(&mut self, ctx: &Context) {
        if self.drag.take().is_some_and(|d| d.active) {
            let now = anim::now(ctx);
            let spring = Theme::get(ctx).motion.default_spatial;
            self.reveal.go(if self.open { 1.0 } else { 0.0 }, spring, now);
        }
    }

    pub fn show(&mut self, ctx: &Context, state: &ViewState, min_top: f32, out: &mut Vec<Command>) -> LyricsSheetAction {
        let now = anim::now(ctx);
        let theme = Theme::get(ctx);
        let s = theme.scheme;
        let spring = theme.motion.default_spatial;

        if self.open && self.drag.is_none() && self.reveal.target() <= 0.001 {
            self.reveal.go(1.0, spring, now);
        } else if !self.open && self.drag.is_none() && self.reveal.target() > 0.001 {
            self.reveal.go(0.0, spring, now);
        }
        let k = self.reveal.value(now).clamp(0.0, 1.05);
        if !self.reveal.settled(now) || self.drag.is_some() {
            ctx.request_repaint();
        }
        if !self.open && k <= 0.004 && self.reveal.settled(now) {
            return LyricsSheetAction::None;
        }

        let l = &state.lyrics;
        let loc = state.prefs.resolved_locale();
        let m = mobile_in(loc);
        let li = lyrics_in(loc);
        let shows = phone::lyrics_shows(state);
        let seen = phone::lyrics_seen(l);
        let has_own = phone::lyrics_has_own(l);
        let searching = l.loading || l.sources.iter().any(|o| o.state == LyricsAvail::Loading);

        let screen = ctx.content_rect();
        let h = (screen.height() * 0.84).min(740.0).min((screen.bottom() - min_top).max(1.0));
        let top = screen.bottom() - h * k.min(1.0);
        let rect = Rect::from_min_max(pos2(screen.left(), top), pos2(screen.right(), screen.bottom() + 40.0));
        let shown = k.clamp(0.0, 1.0);

        let mut close_now = false;
        let mut open_settings = false;
        let mut open_karaoke = false;
        let scrim_id = Id::new("phone-lyrics-sheet-scrim");
        let sheet_id = Id::new("phone-lyrics-sheet");
        if self.open {
            ctx.move_to_top(LayerId::new(Order::Foreground, scrim_id));
            ctx.move_to_top(LayerId::new(Order::Foreground, sheet_id));
        }

        Area::new(scrim_id)
            .order(Order::Foreground)
            .fixed_pos(screen.min)
            .fade_in(false)
            .constrain(false)
            .interactable(self.open)
            .show(ctx, |ui| {
                ui.painter().rect_filled(screen, 0.0, Color32::from_black_alpha((0.36 * 255.0 * shown) as u8));
                if ui.interact(screen, Id::new("phone-lyrics-sheet-scrim-tap"), Sense::click_and_drag()).clicked() {
                    close_now = true;
                }
            });
        if self.open && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            close_now = true;
        }

        Area::new(sheet_id)
            .order(Order::Foreground)
            .fixed_pos(rect.min)
            .fade_in(false)
            .constrain(false)
            .interactable(self.open)
            .show(ctx, |ui| {
                let radii = Radii::top(28.0);
                paint::shadow(ui.painter(), rect, radii, Elevation::Level1);
                paint::container(ui.painter(), rect, radii, s.surface_container_low, Stroke::NONE);
                ui.interact(rect, Id::new("phone-lyrics-sheet-bg"), Sense::click());

                let handle_h = 28.0;
                let head_h = 44.0;
                let strip = Rect::from_min_size(rect.min, vec2(rect.width(), handle_h));
                let head = Rect::from_min_size(pos2(rect.left() + 20.0, strip.bottom()), vec2(rect.width() - 40.0, head_h));

                // Allow swiping down from the handle/header OR anywhere on the
                // body when scrolled to the top (`self.scroll_y <= 1.0`).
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
                if self.open && pressed && let Some(origin) = press_origin && rect.contains(origin) {
                    let in_header = origin.y < head.bottom();
                    if in_header || self.scroll_y <= 1.0 {
                        self.drag = Some(LyricsDrag {
                            origin,
                            in_header,
                            active: false,
                            last_y: 0.0,
                            last_at: now,
                            vel_y: 0.0,
                        });
                    }
                }
                let mut ended_drag = false;
                if let Some(mut d) = self.drag {
                    let delta = pos.or(latest).map_or(vec2(0.0, d.last_y), |p| p - d.origin);
                    let mut cancelled = false;
                    if !d.active {
                        if d.in_header && delta.y > 6.0 && delta.y >= delta.x.abs() * 0.85 {
                            d.active = true;
                        } else if !d.in_header && self.scroll_y <= 1.0 && delta.y > 6.0 && delta.y > delta.x.abs() * 1.1 {
                            d.active = true;
                        } else if !d.in_header && (delta.y < -6.0 || delta.x.abs() > 8.0 || (self.scroll_y > 1.0 && delta.y > 6.0)) {
                            cancelled = true;
                        }
                    }
                    if d.active && !cancelled {
                        nikgob_md3e::set_control_drag(ctx);
                        let dt = (now - d.last_at) as f32;
                        if dt > 1e-4 && (delta.y - d.last_y).abs() > 1e-4 {
                            let v = (delta.y - d.last_y) / dt;
                            d.vel_y = if dt > 0.08 { v } else { d.vel_y * 0.45 + v * 0.55 };
                            d.last_y = delta.y;
                            d.last_at = now;
                        }
                        let next_k = (1.0 - delta.y.max(0.0) / h.max(1.0)).clamp(0.0, 1.0);
                        self.reveal.hold(next_k, now);
                        ctx.request_repaint();
                    }
                    if down && !cancelled {
                        self.drag = Some(d);
                    } else {
                        self.drag = None;
                        if d.active && !cancelled {
                            ended_drag = true;
                            let vy = if now - d.last_at <= 0.12 && d.vel_y.abs() > pvy.abs() { d.vel_y } else { pvy };
                            let at = self.reveal.value(now).clamp(0.0, 1.0);
                            let v = -vy / h.max(1.0);
                            let dismiss = at < 0.78 || vy > gesture::FLING;
                            let dst = if dismiss { 0.0 } else { 1.0 };
                            self.reveal.release(at, v, dst, spring, now);
                            if dismiss {
                                self.open = false;
                            }
                        }
                    }
                }
                let dragging_sheet = self.drag.is_some_and(|d| d.active);
                let suppress_clicks = dragging_sheet || ended_drag;

                paint::container(
                    ui.painter(),
                    Rect::from_center_size(pos2(strip.center().x, strip.top() + 14.0), vec2(36.0, 4.0)),
                    Radii::all(2.0),
                    s.on_surface_variant.gamma_multiply(if dragging_sheet { 0.9 } else { 0.4 }),
                    Stroke::NONE,
                );
                Icon::Lyrics
                    .widget(true, s.primary, 22.0)
                    .paint_at(ui, Rect::from_center_size(pos2(head.left() + 12.0, head.center().y), vec2(22.0, 22.0)));
                let ts = TypeRole::TitleLarge.emphasized();
                text::paint_line(
                    ui,
                    pos2(head.left() + 34.0, head.center().y - ts.line_height * 0.5),
                    m.lyrics_sources,
                    ts,
                    s.on_surface,
                    (head.width() - 38.0).max(24.0),
                );

                let body = Rect::from_min_max(pos2(rect.left() + 16.0, head.bottom() + 4.0), pos2(rect.right() - 16.0, screen.bottom()));
                let mut bui = ui.new_child(UiBuilder::new().max_rect(body).id_salt("phone-lyrics-sheet-body"));
                bui.set_clip_rect(body.intersect(screen));
                let so = crate::scroll_drag(&bui, "phone-lyrics-sheet-scroll", false, !dragging_sheet).show(&mut bui, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;

                    if state.karaoke.available && state.player.current.is_some() {
                        let k = karaoke_in(loc);
                        let status = karaoke_short_status(state);
                        if sheet_row(
                            ui,
                            Id::new("phone-lyrics-karaoke"),
                            0,
                            1,
                            k.title,
                            Some(status.as_str()),
                            Some(Icon::ChevronRight),
                            false,
                            true,
                            false,
                        ) && !suppress_clicks {
                            open_karaoke = true;
                            close_now = true;
                        }
                        ui.add_space(10.0);
                    }

                    // Quick inline controls: highlight style, unit, alignment,
                    // syllable-only fallback, and timing lead offset.
                    let prefs = &state.prefs;
                    section_label(ui, m.lyrics_display);
                    let (style_at, unit_at) = crate::settings::lyrics_indices(prefs);
                    if let Some(idx) = sheet_segmented_row(
                        ui,
                        Id::new("phone-lyr-quick-style"),
                        0,
                        5,
                        m.group_lyrics_style,
                        &[m.lyrics_style_karaoke, m.lyrics_style_focus, m.lyrics_style_wave],
                        style_at,
                    ) && !suppress_clicks
                    {
                        out.push(Command::SetPref(PrefPatch::LyricsStyle(idx as u8)));
                    }
                    if let Some(idx) = sheet_segmented_row(
                        ui,
                        Id::new("phone-lyr-quick-unit"),
                        1,
                        5,
                        m.lyrics_unit,
                        &[m.lyrics_unit_letters, m.lyrics_unit_syllables, m.lyrics_unit_words],
                        unit_at,
                    ) && !suppress_clicks
                    {
                        if prefs.lyrics_style == 3 {
                            out.push(Command::SetPref(PrefPatch::LyricsStyle(2)));
                        }
                        if prefs.lyrics_unit != idx as u8 {
                            out.push(Command::SetPref(PrefPatch::LyricsUnit(idx as u8)));
                        }
                    }
                    if let Some(on) = sheet_switch_row(
                        ui,
                        Id::new("phone-lyr-quick-center"),
                        2,
                        5,
                        m.lyrics_center,
                        None,
                        prefs.lyrics_align_center,
                    ) && !suppress_clicks
                    {
                        out.push(Command::SetPref(PrefPatch::LyricsAlignCenter(on)));
                    }
                    if let Some(on) = sheet_switch_row(
                        ui,
                        Id::new("phone-lyr-quick-syllables-only"),
                        3,
                        5,
                        m.lyrics_wave_syllables_only,
                        Some(m.lyrics_wave_syllables_only_sub),
                        prefs.wave_syllables_only,
                    ) && !suppress_clicks
                    {
                        out.push(Command::SetPref(PrefPatch::WaveSyllablesOnly(on)));
                    }
                    if let Some(next_lead) = sheet_lead_row(
                        ui,
                        Id::new("phone-lyr-quick-lead"),
                        4,
                        5,
                        m.lyrics_lead_label,
                        prefs.lyrics_lead,
                        loc,
                    ) && !suppress_clicks
                    {
                        out.push(Command::SetPref(PrefPatch::LyricsLead(next_lead)));
                    }

                    // Sources section.
                    if let Some(track) = l.track {
                        ui.add_space(10.0);
                        section_label(ui, m.lyrics_sources);
                        let n = 1 + l.sources.len() + 1;
                        let auto_sub = l.source.filter(|_| !l.picked).map(|src| phone::lyrics_source_name(l, src));
                        if sheet_row(
                            ui,
                            Id::new("phone-lyr-auto"),
                            0,
                            n,
                            li.auto,
                            auto_sub,
                            (!l.picked).then_some(Icon::Check),
                            !l.picked,
                            true,
                            false,
                        ) && !suppress_clicks
                        {
                            out.push(Command::PickLyricsSource(track, None));
                            close_now = true;
                        }
                        for (idx, o) in l.sources.iter().enumerate() {
                            let name = phone::lyrics_source_name(l, o.source);
                            let st = phone::lyrics_source_state(l, o.source);
                            let sub = (!st.is_empty()).then_some(st.as_str());
                            let ready = matches!(o.state, LyricsAvail::Ready(_));
                            let selected = l.picked && l.source == Some(o.source);
                            if sheet_row(
                                ui,
                                Id::new(("phone-lyr-src", idx)),
                                idx + 1,
                                n,
                                name,
                                sub,
                                selected.then_some(Icon::Check),
                                selected,
                                ready,
                                false,
                            ) && !suppress_clicks
                            {
                                out.push(Command::PickLyricsSource(track, Some(o.source)));
                                close_now = true;
                            }
                        }
                        if sheet_row(
                            ui,
                            Id::new("phone-lyr-again"),
                            n - 1,
                            n,
                            li.search_again,
                            None,
                            Some(Icon::Refresh),
                            false,
                            !searching,
                            false,
                        ) && !suppress_clicks
                        {
                            out.push(Command::SearchLyricsAgain(track));
                            close_now = true;
                        }
                        if l.caption_langs.len() > 1 {
                            ui.add_space(10.0);
                            section_label(ui, li.caption_language);
                            let cn = l.caption_langs.len();
                            for (ci, info) in l.caption_langs.iter().enumerate() {
                                let selected = l.source == Some(nikgob_view::LyricsSource::YoutubeCaptions)
                                    && l.caption_lang.as_deref().is_some_and(|c| c.eq_ignore_ascii_case(&info.lang));
                                let label = phone::lyrics_caption_lang_label(info);
                                if sheet_row(
                                    ui,
                                    Id::new(("phone-lyr-cap", ci)),
                                    ci,
                                    cn,
                                    &label,
                                    None,
                                    selected.then_some(Icon::Check),
                                    selected,
                                    true,
                                    false,
                                ) && !suppress_clicks
                                {
                                    out.push(Command::PickCaptionLanguage(track, info.lang.clone()));
                                    close_now = true;
                                }
                            }
                        }
                    }

                    // Sync mode & actions section.
                    ui.add_space(10.0);
                    let total = shows.len() + usize::from(has_own) + 1;
                    let mut row_i = 0;
                    for (sync, label) in &shows {
                        let selected = *sync == seen;
                        if sheet_row(
                            ui,
                            Id::new(("phone-lyr-show", row_i)),
                            row_i,
                            total,
                            label,
                            None,
                            selected.then_some(Icon::Check),
                            selected,
                            true,
                            false,
                        ) && !suppress_clicks
                        {
                            phone::lyrics_show_as(state, *sync, out);
                            close_now = true;
                        }
                        row_i += 1;
                    }
                    if has_own {
                        if sheet_row(
                            ui,
                            Id::new("phone-lyr-restore"),
                            row_i,
                            total,
                            li.restore_found,
                            None,
                            Some(Icon::Refresh),
                            false,
                            true,
                            false,
                        ) && !suppress_clicks
                        {
                            if let Some(track) = l.track {
                                out.push(Command::DropOwnLyrics(track));
                            }
                            close_now = true;
                        }
                        row_i += 1;
                    }
                    if sheet_row(
                        ui,
                        Id::new("phone-lyr-settings"),
                        row_i,
                        total,
                        m.lyrics_settings,
                        None,
                        Some(Icon::Tune),
                        false,
                        true,
                        false,
                    ) && !suppress_clicks
                    {
                        open_settings = true;
                        close_now = true;
                    }
                    ui.add_space(24.0 + nikgob_md3e::components::sheet::bottom_inset(ui.ctx()));
                });

                let pin_watching = self.drag.is_some_and(|d| !d.active)
                    && nikgob_md3e::drag_axis(ui.ctx()) == nikgob_md3e::DragAxis::Undecided;
                if !pin_watching {
                    self.scroll_y = so.state.offset.y;
                }
                crate::parts::scroll_divider(ui, body, so.state.offset.y);
            });

        if close_now {
            self.open = false;
            self.drag = None;
            self.reveal.go(0.0, spring, now);
        }
        if open_karaoke {
            LyricsSheetAction::OpenKaraoke
        } else if open_settings {
            LyricsSheetAction::OpenSettings
        } else {
            LyricsSheetAction::None
        }
    }
}

fn karaoke_short_status(state: &ViewState) -> String {
    let k = karaoke_in(state.prefs.resolved_locale());
    if !state.karaoke.active {
        return k.off.to_owned();
    }
    match &state.karaoke.phase {
        nikgob_view::KaraokePhase::NeedsPeer => k.peer_disconnected.to_owned(),
        nikgob_view::KaraokePhase::Error(message) => message.clone(),
        nikgob_view::KaraokePhase::Unavailable => k.status_unavailable.to_owned(),
        nikgob_view::KaraokePhase::Separating { progress, .. }
        | nikgob_view::KaraokePhase::DownloadingModel { progress } => {
            format!("{}%", (progress.clamp(0.0, 1.0) * 100.0).round() as u8)
        }
        _ if state.karaoke.solo_vocal => k.solo_vocal.to_owned(),
        _ => format!("{}%", (state.karaoke.vocal_level.clamp(0.0, 1.0) * 100.0).round() as u8),
    }
}

fn section_label(ui: &mut Ui, title: &str) {
    let s = Theme::get(ui.ctx()).scheme;
    let sec = TypeRole::TitleSmall.emphasized();
    let (sr, _) = ui.allocate_exact_size(vec2(ui.available_width(), sec.line_height + 10.0), Sense::hover());
    text::paint_line(ui, pos2(sr.left() + 8.0, sr.top() + 2.0), title, sec, s.primary, (sr.width() - 16.0).max(24.0));
}

fn sheet_segmented_row(ui: &mut Ui, id: Id, i: usize, n: usize, label: &str, options: &[&str], selected: usize) -> Option<usize> {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let (slot, _) = ui.allocate_exact_size(vec2(ui.available_width(), SEG_ROW_H + ROW_GAP), Sense::hover());
    let card = Rect::from_min_size(slot.min, vec2(slot.width(), SEG_ROW_H));
    paint::container(ui.painter(), card, row_radii(i, n), s.surface_container_high, Stroke::NONE);
    let ts = TypeRole::BodyMedium.emphasized();
    text::paint_line(ui, pos2(card.left() + 16.0, card.top() + 10.0), label, ts, s.on_surface, (card.width() - 32.0).max(24.0));

    let bar = Rect::from_min_max(pos2(card.left() + 10.0, card.top() + 36.0), pos2(card.right() - 10.0, card.bottom() - 8.0));
    let count = options.len();
    if count == 0 || bar.width() < 1.0 {
        return None;
    }
    let inner_r = Size::S.connected_inner();
    let full = bar.height() * 0.5;
    let gap = 2.0;
    let w = ((bar.width() - gap * (count as f32 - 1.0)) / count as f32).max(1.0);
    let ls = TypeRole::LabelLarge.emphasized();
    let mut picked = None;
    for (k, opt) in options.iter().enumerate() {
        let sel = k == selected;
        let slice = Rect::from_min_size(pos2(bar.left() + k as f32 * (w + gap), bar.top()), vec2(w, bar.height()));
        let resp = ui.interact(slice.expand2(vec2(0.0, 4.0)), id.with(k), Sense::click());
        let radii = Radii::sides(if k == 0 || sel { full } else { inner_r }, if k + 1 == count || sel { full } else { inner_r });
        let (bg, fg) = if sel { (s.secondary, s.on_secondary) } else { (s.secondary_container, s.on_secondary_container) };
        let bg = anim::color(ui.ctx(), id.with((k, "bg")), bg, theme.motion.fast_effects);
        let fg = anim::color(ui.ctx(), id.with((k, "fg")), fg, theme.motion.fast_effects);
        paint::container(ui.painter(), slice, radii, bg, Stroke::NONE);
        let layer = anim::fraction(ui.ctx(), id.with((k, "l")), if resp.is_pointer_button_down_on() { 0.10 } else { 0.0 }, theme.motion.fast_effects);
        paint::state_layer(ui.painter(), slice, radii, fg, layer);
        let g = text::line(ui, *opt, ls, fg, (w - 14.0).max(1.0));
        ui.painter().galley(pos2(slice.center().x - g.size().x * 0.5, slice.center().y - g.size().y * 0.5), g, fg);
        if resp.clicked() && !sel {
            picked = Some(k);
        }
    }
    picked
}

fn sheet_switch_row(ui: &mut Ui, id: Id, i: usize, n: usize, label: &str, sub: Option<&str>, value: bool) -> Option<bool> {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let h = if sub.is_some() { SUB_ROW_H } else { ROW_H };
    let (slot, _) = ui.allocate_exact_size(vec2(ui.available_width(), h + ROW_GAP), Sense::hover());
    let card = Rect::from_min_size(slot.min, vec2(slot.width(), h));
    let resp = ui.interact(card, id, Sense::click());
    let radii = row_radii(i, n);
    paint::container(ui.painter(), card, radii, s.surface_container_high, Stroke::NONE);
    let layer = anim::fraction(ui.ctx(), id.with("l"), if resp.is_pointer_button_down_on() { 0.10 } else { 0.0 }, theme.motion.fast_effects);
    paint::state_layer(ui.painter(), card, radii, s.on_surface, layer);
    let tw = (card.width() - 16.0 - 76.0).max(24.0);
    let ts = TypeRole::BodyLarge.style();
    if let Some(sub) = sub {
        let ss = TypeRole::BodySmall.style();
        let y = card.center().y - (ts.line_height + ss.line_height + 2.0) * 0.5;
        text::paint_line(ui, pos2(card.left() + 16.0, y), label, ts, s.on_surface, tw);
        text::paint_line(ui, pos2(card.left() + 16.0, y + ts.line_height + 2.0), sub, ss, s.on_surface_variant, tw);
    } else {
        text::paint_line(ui, pos2(card.left() + 16.0, card.center().y - ts.line_height * 0.5), label, ts, s.on_surface, tw);
    }
    let mut v = value;
    let sw = Rect::from_min_size(pos2(card.right() - 14.0 - 52.0, card.center().y - 16.0), vec2(52.0, 32.0));
    crate::parts::put(ui, sw, Switch::new(&mut v).id_salt(id.with("sw")));
    if v != value {
        Some(v)
    } else if resp.clicked() {
        Some(!value)
    } else {
        None
    }
}

fn sheet_lead_row(ui: &mut Ui, id: Id, i: usize, n: usize, label: &str, lead: f32, loc: Locale) -> Option<f32> {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let (slot, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H + ROW_GAP), Sense::hover());
    let card = Rect::from_min_size(slot.min, vec2(slot.width(), ROW_H));
    paint::container(ui.painter(), card, row_radii(i, n), s.surface_container_high, Stroke::NONE);

    let steps = (lead.clamp(crate::settings::LEAD_MIN, crate::settings::LEAD_MAX) * 20.0).round() as i32;
    let btn_d = 34.0;
    let val_w = 64.0;
    let stepper_w = btn_d * 2.0 + val_w + 8.0;
    let stepper_l = card.right() - 12.0 - stepper_w;

    let ts = TypeRole::BodyLarge.style();
    text::paint_line(
        ui,
        pos2(card.left() + 16.0, card.center().y - ts.line_height * 0.5),
        label,
        ts,
        s.on_surface,
        (stepper_l - 8.0 - (card.left() + 16.0)).max(24.0),
    );

    let minus_r = Rect::from_min_size(pos2(stepper_l, card.center().y - btn_d * 0.5), vec2(btn_d, btn_d));
    let plus_r = Rect::from_min_size(pos2(card.right() - 12.0 - btn_d, card.center().y - btn_d * 0.5), vec2(btn_d, btn_d));
    let val_r = Rect::from_min_max(pos2(minus_r.right() + 4.0, card.top()), pos2(plus_r.left() - 4.0, card.bottom()));

    let mut next = None;
    if step_circle_btn(ui, minus_r, id.with("minus"), "−", steps > -10) {
        next = crate::settings::step_lyrics_lead(lead, -1);
    }
    let vg = text::line(
        ui,
        crate::settings::format_lyrics_lead(lead, loc),
        TypeRole::LabelLarge.emphasized(),
        s.primary,
        val_r.width(),
    );
    ui.painter().galley(pos2(val_r.center().x - vg.size().x * 0.5, val_r.center().y - vg.size().y * 0.5), vg, s.primary);
    if step_circle_btn(ui, plus_r, id.with("plus"), "+", steps < 10) {
        next = crate::settings::step_lyrics_lead(lead, 1);
    }
    next
}

fn step_circle_btn(ui: &mut Ui, rect: Rect, id: Id, glyph: &str, enabled: bool) -> bool {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let hit = Rect::from_center_size(rect.center(), vec2(48.0, 48.0));
    let resp = ui.interact(hit, id, if enabled { Sense::click() } else { Sense::hover() });
    let alpha = if enabled { 1.0 } else { 0.38 };
    let radii = Radii::all(rect.width() * 0.5);
    paint::container(ui.painter(), rect, radii, s.secondary_container.gamma_multiply(alpha), Stroke::NONE);
    if enabled {
        let layer = anim::fraction(ui.ctx(), id.with("l"), if resp.is_pointer_button_down_on() { 0.10 } else { 0.0 }, theme.motion.fast_effects);
        paint::state_layer(ui.painter(), rect, radii, s.on_secondary_container, layer);
    }
    let st = TypeRole::TitleMedium.emphasized();
    let ink = s.on_secondary_container.gamma_multiply(alpha);
    let g = text::line(ui, glyph, st, ink, rect.width());
    ui.painter().galley(pos2(rect.center().x - g.size().x * 0.5, rect.center().y - g.size().y * 0.5), g, ink);
    enabled && resp.clicked()
}

#[allow(clippy::too_many_arguments)]
fn sheet_row(
    ui: &mut Ui,
    id: Id,
    i: usize,
    n: usize,
    label: &str,
    sub: Option<&str>,
    trailing: Option<Icon>,
    selected: bool,
    enabled: bool,
    destructive: bool,
) -> bool {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let h = if sub.is_some() { SUB_ROW_H } else { ROW_H };
    let (slot, _) = ui.allocate_exact_size(vec2(ui.available_width(), h + ROW_GAP), Sense::hover());
    let card = Rect::from_min_size(slot.min, vec2(slot.width(), h));
    let resp = ui.interact(card, id, if enabled { Sense::click() } else { Sense::hover() });
    let radii = row_radii(i, n);
    let alpha = if enabled { 1.0 } else { 0.42 };
    let fill = if destructive {
        s.error_container.gamma_multiply(0.55)
    } else if selected {
        s.secondary_container
    } else {
        s.surface_container_high
    };
    let ink = if destructive {
        s.on_error_container
    } else if selected {
        s.on_secondary_container
    } else {
        s.on_surface
    };
    paint::container(ui.painter(), card, radii, fill.gamma_multiply(alpha), Stroke::NONE);
    if enabled {
        let layer = anim::fraction(ui.ctx(), id.with("l"), if resp.is_pointer_button_down_on() { 0.10 } else { 0.0 }, theme.motion.fast_effects);
        paint::state_layer(ui.painter(), card, radii, ink, layer);
    }
    let right_pad = if trailing.is_some() { 48.0 } else { 16.0 };
    let tw = (card.width() - 16.0 - right_pad).max(24.0);
    let ts = TypeRole::BodyLarge.style();
    if let Some(sub) = sub {
        let ss = TypeRole::BodySmall.style();
        let y = card.center().y - (ts.line_height + ss.line_height) * 0.5;
        text::paint_line(ui, pos2(card.left() + 16.0, y), label, ts, ink.gamma_multiply(alpha), tw);
        text::paint_line(ui, pos2(card.left() + 16.0, y + ts.line_height), sub, ss, s.on_surface_variant.gamma_multiply(alpha), tw);
    } else {
        text::paint_line(ui, pos2(card.left() + 16.0, card.center().y - ts.line_height * 0.5), label, ts, ink.gamma_multiply(alpha), tw);
    }
    if let Some(icon) = trailing {
        let ic_col = if selected { s.primary } else { ink };
        icon.widget(selected, ic_col.gamma_multiply(alpha), 22.0)
            .paint_at(ui, Rect::from_center_size(pos2(card.right() - 24.0, card.center().y), vec2(22.0, 22.0)));
    }
    enabled && resp.clicked()
}
