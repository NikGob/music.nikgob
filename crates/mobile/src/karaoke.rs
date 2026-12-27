use egui::{
    Color32, Context, Id, Key, LayerId, Modifiers, Order, Pos2, Rect, RichText, Sense, Stroke, Ui,
    UiBuilder, pos2, vec2,
};
use nikgob_core::i18n::{KaraokeStrings, Locale, karaoke_in};
use nikgob_md3e::components::paint::{self, Radii};
use nikgob_md3e::components::{anim, wavy_progress, wavy_progress_indeterminate};
use nikgob_md3e::screens::karaoke_ui;
use nikgob_md3e::tokens::Elevation;
use nikgob_md3e::{Icon, Theme, TypeRole};
use nikgob_view::{Command, KaraokePhase, KaraokeScope, KaraokeSource, StemModelUsed, ViewState};

use crate::gesture::{self, Sprung};
use crate::text;

const MIC_SLOT: f32 = 32.0;
const SLIDER_HANDLE_INSET: f32 = 3.0;

fn phase_pct(phase: &KaraokePhase) -> Option<u8> {
    match phase {
        KaraokePhase::Separating { progress, .. } | KaraokePhase::DownloadingModel { progress } => {
            Some((progress.clamp(0.0, 1.0) * 100.0).round() as u8)
        }
        _ => None,
    }
}

fn model_label(model: StemModelUsed, loc: Locale) -> &'static str {
    let k = karaoke_in(loc);
    match model {
        StemModelUsed::RoFormer => k.model_roformer,
        StemModelUsed::KimVocal2 => k.model_kim,
    }
}

fn mic_button(
    ui: &mut Ui,
    rect: Rect,
    state: &ViewState,
    id: Id,
    slider_id: Id,
    suppress_clicks: bool,
    out: &mut Vec<Command>,
) -> bool {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let hit = rect.expand2(vec2(6.0, 6.0));
    let resp = ui.interact(hit, id, Sense::click());
    if resp.is_pointer_button_down_on() {
        paint::container(
            ui.painter(),
            rect,
            Radii::all(rect.width() * 0.5),
            s.on_secondary_container.gamma_multiply(0.16),
            Stroke::NONE,
        );
    }
    let ink = s.on_secondary_container;
    let glyph = rect.shrink(5.0);
    let ready = matches!(state.karaoke.phase, KaraokePhase::Ready { .. } | KaraokePhase::Idle);
    if ready && !state.karaoke.solo_vocal && state.karaoke.vocal_level < 0.02 {
        karaoke_ui::paint_mic_off_glyph(ui.painter(), glyph, ink, s.secondary_container);
    } else {
        karaoke_ui::paint_mic_glyph(ui.painter(), glyph, ink, true);
    }
    karaoke_ui::paint_phase_ring(
        ui.ctx(),
        ui.painter(),
        id,
        rect.center(),
        rect.width() * 0.5 + 2.0,
        &state.karaoke.phase,
        state.karaoke.streaming_progress,
        (s.primary, s.outline_variant.gamma_multiply(0.42)),
    );
    if suppress_clicks || !resp.clicked() {
        return false;
    }
    if ready {
        karaoke_ui::prime_slider_shadow(ui.ctx(), slider_id, state.karaoke.vocal_level);
        out.push(karaoke_ui::mic_click_command(
            ui.ctx(),
            state.karaoke.vocal_level,
            state.karaoke.solo_vocal,
        ));
        false
    } else {
        true
    }
}

fn status_text(state: &ViewState) -> String {
    let loc = state.prefs.resolved_locale();
    let k = karaoke_in(loc);
    match &state.karaoke.phase {
        KaraokePhase::Separating { progress, .. } => {
            let pct = (progress.clamp(0.0, 1.0) * 100.0).round() as u8;
            if let Some(peer) = state.karaoke.peer_name.as_deref() {
                KaraokeStrings::separating_on_peer_pct_in(loc, peer, pct)
            } else {
                KaraokeStrings::separating_pct_in(loc, pct)
            }
        }
        KaraokePhase::DownloadingModel { progress } if *progress > 0.005 => {
            KaraokeStrings::downloading_pct_in(loc, (progress.clamp(0.0, 1.0) * 100.0).round() as u8)
        }
        KaraokePhase::DownloadingModel { .. } => k.status_downloading.to_owned(),
        KaraokePhase::WaitingBuffer => k.status_waiting_buffer.to_owned(),
        KaraokePhase::NeedsPeer => k.peer_disconnected.to_owned(),
        KaraokePhase::Unavailable => k.status_unavailable.to_owned(),
        KaraokePhase::Error(message) => message.clone(),
        KaraokePhase::Ready { .. } | KaraokePhase::Idle => {
            if state.karaoke.solo_vocal {
                k.solo_vocal.to_owned()
            } else {
                format!("{}%", (state.karaoke.vocal_level.clamp(0.0, 1.0) * 100.0).round() as u8)
            }
        }
    }
}

/// Compact karaoke control pill pinned above the lyrics canvas in full-screen
/// Lyrics mode. Returns `true` when the user taps `⋮` (or the status body while
/// preparing/offline) to open [`KaraokeSheet`].
pub fn show_lyrics_pill(ui: &mut Ui, rect: Rect, state: &ViewState, out: &mut Vec<Command>) -> bool {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let id = ui.id().with("karaoke-lyrics-pill");
    let slider_id = id.with("slider");
    paint::container(
        ui.painter(),
        rect,
        Radii::all(rect.height() * 0.5),
        s.secondary_container,
        Stroke::new(1.0, s.outline_variant.gamma_multiply(0.62)),
    );

    let mic = Rect::from_center_size(pos2(rect.left() + 21.0, rect.center().y), vec2(MIC_SLOT, MIC_SLOT));
    let mut open_sheet = mic_button(ui, mic, state, id.with("mic"), slider_id, false, out);

    let more = Rect::from_center_size(pos2(rect.right() - 21.0, rect.center().y), vec2(32.0, 32.0));
    let more_hit = more.expand2(vec2(6.0, 6.0));
    let more_resp = ui.interact(more_hit, id.with("more"), Sense::click());
    if more_resp.is_pointer_button_down_on() {
        paint::container(
            ui.painter(),
            more,
            Radii::all(16.0),
            s.on_secondary_container.gamma_multiply(0.16),
            Stroke::NONE,
        );
    }
    Icon::MoreVert
        .widget(false, s.on_secondary_container, 20.0)
        .paint_at(ui, Rect::from_center_size(more.center(), vec2(20.0, 20.0)));
    if more_resp.clicked() {
        open_sheet = true;
    }

    let ready = matches!(state.karaoke.phase, KaraokePhase::Ready { .. } | KaraokePhase::Idle);
    if ready {
        let solo = Rect::from_min_size(pos2(more.left() - 40.0, rect.center().y - 15.0), vec2(36.0, 30.0));
        let solo_hit = solo.expand2(vec2(4.0, 6.0));
        let solo_resp = ui.interact(solo_hit, id.with("solo"), Sense::click());
        let solo_bg = if state.karaoke.solo_vocal {
            s.primary
        } else if solo_resp.is_pointer_button_down_on() {
            s.on_secondary_container.gamma_multiply(0.16)
        } else {
            Color32::TRANSPARENT
        };
        if solo_bg.a() > 0 {
            paint::container(ui.painter(), solo, Radii::all(15.0), solo_bg, Stroke::NONE);
        }
        let solo_fg = if state.karaoke.solo_vocal { s.on_primary } else { s.on_secondary_container };
        karaoke_ui::paint_solo_vocal_glyph(
            ui.painter(),
            Rect::from_center_size(solo.center(), vec2(20.0, 20.0)),
            solo_fg,
            state.karaoke.solo_vocal,
        );
        if solo_resp.clicked() {
            out.push(Command::KaraokeSetSolo(!state.karaoke.solo_vocal));
        }

        let divider_x = solo.left() - 7.0;
        let divider = Rect::from_min_max(
            pos2(divider_x, rect.top() + 9.0),
            pos2(divider_x + 1.0, rect.bottom() - 9.0),
        );
        ui.painter().rect_filled(divider, 0.0, s.outline_variant.gamma_multiply(0.5));

        let pct_right = divider_x - 6.0;
        let pct_w = 34.0;
        let slider_left = mic.right() + 8.0;
        let slider_right = (pct_right - pct_w - 6.0).max(slider_left + 48.0);
        let slider = Rect::from_min_max(
            pos2(slider_left, rect.center().y - 17.0),
            pos2(slider_right, rect.center().y + 17.0),
        );
        let value = karaoke_ui::vocal_slider(
            ui,
            slider_id,
            slider,
            state.karaoke.vocal_level,
            state.revision,
            state.karaoke.solo_vocal,
            out,
        );
        let pct = format!("{}%", (value.clamp(0.0, 1.0) * 100.0).round() as u8);
        let g = text::line(ui, pct, TypeRole::LabelMedium.emphasized(), s.on_secondary_container, pct_w);
        ui.painter().galley(
            pos2(pct_right - g.size().x, rect.center().y - g.size().y * 0.5),
            g,
            s.on_secondary_container,
        );
    } else {
        let body = Rect::from_min_max(pos2(mic.right() + 8.0, rect.top()), pos2(more.left() - 4.0, rect.bottom()));
        let st = TypeRole::BodyMedium.style();
        text::paint_line(
            ui,
            pos2(body.left(), body.center().y - st.line_height * 0.5),
            status_text(state),
            st,
            s.on_secondary_container,
            body.width().max(24.0),
        );
        if ui.interact(body, id.with("status"), Sense::click()).clicked() {
            open_sheet = true;
        }
    }
    open_sheet
}

/// Passive status chip shown centered above the cover while karaoke is active in
/// Cover mode. Measures its text dynamically and centers itself inside `bounds`.
pub fn show_cover_chip(ui: &mut Ui, bounds: Rect, state: &ViewState) -> bool {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let id = ui.id().with("karaoke-cover-chip");
    let label = status_text(state);
    let style = TypeRole::LabelLarge.emphasized();
    let max_text_w = (bounds.width().min(220.0) - 52.0).max(24.0);
    let g = text::line(ui, label, style, s.on_secondary_container, max_text_w);
    let w = (38.0 + g.size().x + 14.0).clamp(84.0, bounds.width().min(220.0));
    let rect = Rect::from_center_size(bounds.center(), vec2(w, 32.0));

    let hit = rect.expand2(vec2(6.0, 6.0));
    let resp = ui.interact(hit, id.with("hit"), Sense::click());
    let fill = if resp.is_pointer_button_down_on() {
        s.secondary_container.lerp_to_gamma(s.on_secondary_container, 0.12)
    } else {
        s.secondary_container
    };
    paint::container(
        ui.painter(),
        rect,
        Radii::all(16.0),
        fill,
        Stroke::new(1.0, s.outline_variant.gamma_multiply(0.50)),
    );
    let mic_center = pos2(rect.left() + 19.0, rect.center().y);
    let ready = matches!(state.karaoke.phase, KaraokePhase::Ready { .. } | KaraokePhase::Idle);
    if ready && !state.karaoke.solo_vocal && state.karaoke.vocal_level < 0.02 {
        karaoke_ui::paint_mic_off_glyph(
            ui.painter(),
            Rect::from_center_size(mic_center, vec2(18.0, 18.0)),
            s.on_secondary_container,
            fill,
        );
    } else {
        karaoke_ui::paint_mic_glyph(
            ui.painter(),
            Rect::from_center_size(mic_center, vec2(18.0, 18.0)),
            s.on_secondary_container,
            true,
        );
    }
    karaoke_ui::paint_phase_ring(
        ui.ctx(),
        ui.painter(),
        id,
        mic_center,
        12.0,
        &state.karaoke.phase,
        state.karaoke.streaming_progress,
        (s.primary, s.outline_variant.gamma_multiply(0.4)),
    );
    ui.painter().galley(
        pos2(rect.left() + 36.0, rect.center().y - g.size().y * 0.5),
        g,
        s.on_secondary_container,
    );
    resp.clicked()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KaraokeSheetAction {
    None,
    OpenMesh,
}

#[derive(Clone, Copy, Debug)]
struct SheetDrag {
    origin: Pos2,
    in_header: bool,
    active: bool,
    last_y: f32,
    last_at: f64,
    vel_y: f32,
}

pub struct KaraokeSheet {
    open: bool,
    reveal: Sprung,
    drag: Option<SheetDrag>,
    scroll_y: f32,
    slider_rect: Option<Rect>,
}

impl Default for KaraokeSheet {
    fn default() -> Self {
        Self {
            open: false,
            reveal: Sprung::at(0.0),
            drag: None,
            scroll_y: 0.0,
            slider_rect: None,
        }
    }
}

impl KaraokeSheet {
    pub fn open(&mut self) {
        self.open = true;
        self.drag = None;
        self.scroll_y = 0.0;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.drag = None;
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn is_visible(&self, now: f64) -> bool {
        self.open || self.reveal.value(now) > 0.004
    }

    pub fn cancel_drag(&mut self, ctx: &Context) {
        if self.drag.take().is_some() {
            let now = anim::now(ctx);
            self.reveal.go(
                if self.open { 1.0 } else { 0.0 },
                Theme::get(ctx).motion.default_spatial,
                now,
            );
        }
    }

    pub fn show(
        &mut self,
        ctx: &Context,
        state: &ViewState,
        min_top: f32,
        out: &mut Vec<Command>,
    ) -> KaraokeSheetAction {
        let now = anim::now(ctx);
        let theme = Theme::get(ctx);
        let (s, spring) = (theme.scheme, theme.motion.default_spatial);
        if self.open && self.drag.is_none() && self.reveal.target() <= 0.001 {
            self.reveal.go(1.0, spring, now);
        } else if !self.open && self.drag.is_none() && self.reveal.target() > 0.001 {
            self.reveal.go(0.0, spring, now);
        }
        let k = self.reveal.value(now).clamp(0.0, 1.0);
        if !self.reveal.settled(now) || self.drag.is_some() {
            ctx.request_repaint();
        }
        if !self.open && k <= 0.004 && self.reveal.settled(now) {
            return KaraokeSheetAction::None;
        }

        let loc = state.prefs.resolved_locale();
        let kstr = karaoke_in(loc);
        let active = state.karaoke.active;
        let is_preparing = matches!(
            state.karaoke.phase,
            KaraokePhase::Separating { .. }
                | KaraokePhase::DownloadingModel { .. }
                | KaraokePhase::WaitingBuffer
        );
        let is_offline = matches!(state.karaoke.phase, KaraokePhase::NeedsPeer)
            || (!active && state.karaoke.cache_entries == 0 && state.karaoke.peer_name.is_none());
        let is_error = matches!(
            state.karaoke.phase,
            KaraokePhase::Error(_) | KaraokePhase::Unavailable
        );

        let screen = ctx.content_rect();
        let bottom_inset = nikgob_md3e::components::sheet::bottom_inset(ctx);
        let want_h = if is_offline {
            436.0 + bottom_inset
        } else if is_preparing {
            444.0 + bottom_inset
        } else if is_error {
            304.0 + bottom_inset
        } else {
            612.0 + bottom_inset
        };
        let h = want_h
            .min(screen.height() * 0.88)
            .min((screen.bottom() - min_top).max(1.0));
        let top = screen.bottom() - h * k;
        let rect = Rect::from_min_max(pos2(screen.left(), top), pos2(screen.right(), screen.bottom() + 40.0));

        let mut close_now = false;
        let mut action = KaraokeSheetAction::None;
        let scrim = Id::new("phone-karaoke-sheet-scrim");
        let sheet = Id::new("phone-karaoke-sheet");
        if self.open {
            ctx.move_to_top(LayerId::new(Order::Foreground, scrim));
            ctx.move_to_top(LayerId::new(Order::Foreground, sheet));
        }

        egui::Area::new(scrim)
            .order(Order::Foreground)
            .fixed_pos(screen.min)
            .fade_in(false)
            .constrain(false)
            .interactable(self.open)
            .show(ctx, |ui| {
                ui.painter().rect_filled(screen, 0.0, Color32::from_black_alpha((0.52 * 255.0 * k) as u8));
                if ui.interact(screen, scrim.with("tap"), Sense::click_and_drag()).clicked() {
                    close_now = true;
                }
            });
        if self.open && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            close_now = true;
        }

        egui::Area::new(sheet)
            .order(Order::Foreground)
            .fixed_pos(rect.min)
            .fade_in(false)
            .constrain(false)
            .interactable(self.open)
            .show(ctx, |ui| {
                let radii = Radii::top(28.0);
                paint::shadow(ui.painter(), rect, radii, Elevation::Level1);
                paint::container(ui.painter(), rect, radii, s.surface_container_low, Stroke::NONE);
                ui.interact(rect, sheet.with("bg"), Sense::click());

                let handle_h = 24.0;
                let header = Rect::from_min_max(
                    pos2(rect.left() + 20.0, rect.top() + handle_h),
                    pos2(rect.right() - 20.0, rect.top() + handle_h + 52.0),
                );

                // Swipe-down dismissal from handle/header or body at scroll top,
                // excluding the horizontal vocal slider so dragging never fights.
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
                let on_slider = press_origin
                    .is_some_and(|p| self.slider_rect.is_some_and(|r| r.expand(10.0).contains(p)));
                if self.open
                    && pressed
                    && !on_slider
                    && let Some(origin) = press_origin
                    && rect.contains(origin)
                {
                    let in_header = origin.y < header.bottom();
                    if in_header || self.scroll_y <= 1.0 {
                        self.drag = Some(SheetDrag {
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
                        } else if !d.in_header
                            && self.scroll_y <= 1.0
                            && delta.y > 6.0
                            && delta.y > delta.x.abs() * 1.1
                        {
                            d.active = true;
                        } else if !d.in_header
                            && (delta.y < -6.0
                                || delta.x.abs() > 8.0
                                || (self.scroll_y > 1.0 && delta.y > 6.0))
                        {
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
                        self.reveal.hold((1.0 - delta.y.max(0.0) / h.max(1.0)).clamp(0.0, 1.0), now);
                        ctx.request_repaint();
                    }
                    if down && !cancelled {
                        self.drag = Some(d);
                    } else {
                        self.drag = None;
                        if d.active && !cancelled {
                            ended_drag = true;
                            let vy = if now - d.last_at <= 0.12 && d.vel_y.abs() > pvy.abs() {
                                d.vel_y
                            } else {
                                pvy
                            };
                            let at = self.reveal.value(now).clamp(0.0, 1.0);
                            let v = -vy / h.max(1.0);
                            let dismiss = at < 0.78 || vy > gesture::FLING;
                            self.reveal.release(at, v, if dismiss { 0.0 } else { 1.0 }, spring, now);
                            if dismiss {
                                self.open = false;
                            }
                        }
                    }
                }
                let dragging_sheet = self.drag.is_some_and(|d| d.active);
                let suppress_clicks = dragging_sheet || ended_drag;

                let handle = Rect::from_center_size(pos2(rect.center().x, rect.top() + 12.0), vec2(36.0, 4.0));
                paint::container(
                    ui.painter(),
                    handle,
                    Radii::all(2.0),
                    s.on_surface_variant.gamma_multiply(if dragging_sheet { 0.85 } else { 0.4 }),
                    Stroke::NONE,
                );

                let slider_id = sheet.with("slider");
                let mic = Rect::from_center_size(pos2(header.left() + 16.0, header.center().y), vec2(32.0, 32.0));
                mic_button(ui, mic, state, sheet.with("header-mic"), slider_id, suppress_clicks, out);

                let close = Rect::from_min_size(pos2(header.right() - 40.0, header.center().y - 20.0), vec2(40.0, 40.0));
                let close_resp = ui.interact(close, sheet.with("close"), Sense::click());
                if close_resp.is_pointer_button_down_on() {
                    paint::container(
                        ui.painter(),
                        close,
                        Radii::all(20.0),
                        s.on_surface.gamma_multiply(0.12),
                        Stroke::NONE,
                    );
                }
                Icon::Close
                    .widget(false, s.on_surface_variant, 22.0)
                    .paint_at(ui, Rect::from_center_size(close.center(), vec2(22.0, 22.0)));
                if !suppress_clicks && close_resp.clicked() {
                    close_now = true;
                }

                let mut title_right = close.left() - 8.0;
                if active && !is_preparing && !is_offline && !is_error {
                    let save_label = if state.karaoke.saved {
                        match loc {
                            Locale::Ru => "Сохранено",
                            Locale::En => "Saved",
                        }
                    } else {
                        kstr.save_offline
                    };
                    let save_fill = if state.karaoke.saved { s.primary } else { s.secondary_container };
                    let save_ink = if state.karaoke.saved { s.on_primary } else { s.on_secondary_container };
                    let sg = text::line(ui, save_label, TypeRole::LabelMedium.emphasized(), save_ink, 128.0);
                    let save_w = (10.0 + 18.0 + 6.0 + sg.size().x + 12.0).min(156.0);
                    let save = Rect::from_min_size(
                        pos2(close.left() - 8.0 - save_w, header.center().y - 18.0),
                        vec2(save_w, 36.0),
                    );
                    let save_resp = ui.interact(save, sheet.with("header-save"), Sense::click());
                    let bg = if save_resp.is_pointer_button_down_on() {
                        save_fill.lerp_to_gamma(save_ink, 0.14)
                    } else {
                        save_fill
                    };
                    paint::container(ui.painter(), save, Radii::all(18.0), bg, Stroke::NONE);
                    karaoke_ui::paint_bookmark_glyph(
                        ui.painter(),
                        Rect::from_center_size(pos2(save.left() + 19.0, save.center().y), vec2(18.0, 18.0)),
                        save_ink,
                        state.karaoke.saved,
                    );
                    ui.painter().galley(
                        pos2(save.left() + 34.0, save.center().y - sg.size().y * 0.5),
                        sg,
                        save_ink,
                    );
                    if !suppress_clicks && save_resp.clicked() {
                        out.push(Command::KaraokeSetSaved(!state.karaoke.saved));
                    }
                    title_right = save.left() - 8.0;
                }

                let title_style = TypeRole::HeadlineSmall.emphasized();
                text::paint_line(
                    ui,
                    pos2(mic.right() + 10.0, header.center().y - title_style.line_height * 0.5),
                    kstr.title,
                    title_style,
                    s.on_surface,
                    (title_right - (mic.right() + 10.0)).max(60.0),
                );

                self.slider_rect = None;
                let body = Rect::from_min_max(
                    pos2(rect.left() + 16.0, header.bottom() + 6.0),
                    pos2(rect.right() - 16.0, screen.bottom()),
                );
                let mut bui = ui.new_child(UiBuilder::new().max_rect(body).id_salt("phone-karaoke-sheet-body"));
                bui.set_clip_rect(body.intersect(screen));

                let so = crate::scroll_drag(&bui, "phone-karaoke-sheet-scroll", false, !dragging_sheet)
                    .show(&mut bui, |ui| {
                        let w = ui.available_width().max(200.0);
                        ui.spacing_mut().item_spacing.y = 0.0;

                        if is_offline {
                            // 1) Offline peer status card.
                            surface_card(ui, w, s.surface_container_high, |ui| {
                                let badge_g = text::line(
                                    ui,
                                    kstr.peer_offline_badge,
                                    TypeRole::LabelLarge.emphasized(),
                                    s.on_secondary_container,
                                    ui.available_width() - 40.0,
                                );
                                let badge_w = (12.0 + 16.0 + 6.0 + badge_g.size().x + 12.0).min(ui.available_width());
                                let (br, _) = ui.allocate_exact_size(vec2(badge_w, 28.0), Sense::hover());
                                paint::container(
                                    ui.painter(),
                                    br,
                                    Radii::all(14.0),
                                    s.secondary_container,
                                    Stroke::NONE,
                                );
                                Icon::Computer
                                    .widget(false, s.on_secondary_container, 16.0)
                                    .paint_at(ui, Rect::from_center_size(pos2(br.left() + 20.0, br.center().y), vec2(16.0, 16.0)));
                                ui.painter().galley(
                                    pos2(br.left() + 34.0, br.center().y - badge_g.size().y * 0.5),
                                    badge_g,
                                    s.on_secondary_container,
                                );
                                ui.add_space(10.0);
                                wrapped_text(ui, kstr.peer_offline_body, TypeRole::BodyMedium.style(), s.on_surface_variant);
                            });

                            ui.add_space(12.0);

                            // 2) Offline saved stems summary card.
                            surface_card(ui, w, s.surface_container, |ui| {
                                let summary = KaraokeStrings::saved_offline_summary_in(
                                    loc,
                                    state.karaoke.saved_entries,
                                    state.karaoke.saved_bytes,
                                );
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 12.0;
                                    let (ic, _) = ui.allocate_exact_size(vec2(36.0, 36.0), Sense::hover());
                                    paint::container(ui.painter(), ic, Radii::all(18.0), s.secondary_container, Stroke::NONE);
                                    Icon::DownloadDone
                                        .widget(true, s.on_secondary_container, 20.0)
                                        .paint_at(ui, Rect::from_center_size(ic.center(), vec2(20.0, 20.0)));
                                    ui.vertical(|ui| {
                                        ui.spacing_mut().item_spacing.y = 4.0;
                                        wrapped_text(ui, &summary, TypeRole::BodyLarge.emphasized(), s.on_surface);
                                        wrapped_text(ui, kstr.saved_offline_sub, TypeRole::BodySmall.style(), s.on_surface_variant);
                                    });
                                });
                            });

                            ui.add_space(16.0);

                            let (btn_r, _) = ui.allocate_exact_size(vec2(w, 52.0), Sense::hover());
                            if action_button(
                                ui,
                                btn_r,
                                kstr.open_mesh,
                                s.primary,
                                s.on_primary,
                                sheet.with("mesh"),
                                suppress_clicks,
                            ) {
                                close_now = true;
                                action = KaraokeSheetAction::OpenMesh;
                            }
                        } else if is_preparing {
                            surface_card(ui, w, s.surface_container, |ui| {
                                wrapped_text(ui, &status_text(state), TypeRole::BodyLarge.emphasized(), s.on_surface);
                                ui.add_space(14.0);
                                let bar_w = ui.available_width();
                                match state.karaoke.phase {
                                    KaraokePhase::WaitingBuffer => {
                                        let _ = wavy_progress_indeterminate(ui, bar_w);
                                    }
                                    _ => {
                                        let p = phase_pct(&state.karaoke.phase).unwrap_or(0) as f32 / 100.0;
                                        let _ = wavy_progress(ui, "karaoke-progress", p, bar_w);
                                    }
                                }
                                ui.add_space(12.0);
                                let model = match state.karaoke.phase {
                                    KaraokePhase::Separating { model, .. } => model_label(model, loc),
                                    _ => kstr.model_auto,
                                };
                                wrapped_text(ui, model, TypeRole::LabelMedium.style(), s.on_surface_variant);
                            });

                            ui.add_space(12.0);

                            surface_card(ui, w, s.surface_container_high, |ui| {
                                wrapped_text(ui, kstr.keeps_playing_title, TypeRole::BodyMedium.emphasized(), s.on_surface);
                                ui.add_space(4.0);
                                wrapped_text(ui, kstr.keeps_playing_sub, TypeRole::BodySmall.style(), s.on_surface_variant);
                            });

                            ui.add_space(16.0);

                            let cancel_label = match loc {
                                Locale::Ru => "Отмена",
                                Locale::En => "Cancel",
                            };
                            let (btn_r, _) = ui.allocate_exact_size(vec2(w, 52.0), Sense::hover());
                            if action_button(
                                ui,
                                btn_r,
                                cancel_label,
                                s.surface_container_high,
                                s.on_surface,
                                sheet.with("cancel"),
                                suppress_clicks,
                            ) {
                                out.push(Command::KaraokeOff);
                                close_now = true;
                            }
                        } else if is_error {
                            surface_card(ui, w, s.surface_container_high, |ui| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 12.0;
                                    let (ic, _) = ui.allocate_exact_size(vec2(36.0, 36.0), Sense::hover());
                                    paint::container(ui.painter(), ic, Radii::all(18.0), s.error_container, Stroke::NONE);
                                    Icon::Error
                                        .widget(true, s.on_error_container, 20.0)
                                        .paint_at(ui, Rect::from_center_size(ic.center(), vec2(20.0, 20.0)));
                                    ui.vertical(|ui| {
                                        wrapped_text(ui, &status_text(state), TypeRole::BodyLarge.style(), s.on_surface);
                                    });
                                });
                            });

                            ui.add_space(16.0);

                            let (btn_r, _) = ui.allocate_exact_size(vec2(w, 52.0), Sense::hover());
                            if action_button(
                                ui,
                                btn_r,
                                kstr.close_karaoke,
                                s.error_container,
                                s.on_error_container,
                                sheet.with("off"),
                                suppress_clicks,
                            ) {
                                out.push(Command::KaraokeOff);
                                close_now = true;
                            }
                        } else {
                            // 1) Vocal Mix card: live % + vocal slider + aligned detents + solo row.
                            surface_card(ui, w, s.surface_container, |ui| {
                                let inner_w = ui.available_width();
                                let live_val = karaoke_ui::read_shadow_vocal(
                                    ui.ctx(),
                                    slider_id,
                                    state.karaoke.vocal_level,
                                );
                                let head_style = TypeRole::TitleMedium.emphasized();
                                let (hr, _) = ui.allocate_exact_size(vec2(inner_w, head_style.line_height), Sense::hover());
                                text::paint_line(
                                    ui,
                                    hr.min,
                                    kstr.vocal_mix,
                                    head_style,
                                    s.on_surface,
                                    inner_w - 56.0,
                                );
                                let pct = format!("{}%", (live_val.clamp(0.0, 1.0) * 100.0).round() as u8);
                                let pg = text::line(ui, pct, head_style, s.primary, 52.0);
                                ui.painter().galley(
                                    pos2(hr.right() - pg.size().x, hr.center().y - pg.size().y * 0.5),
                                    pg,
                                    s.primary,
                                );

                                ui.add_space(10.0);
                                let (slider_r, _) = ui.allocate_exact_size(vec2(inner_w, 40.0), Sense::hover());
                                self.slider_rect = Some(slider_r);
                                let val = karaoke_ui::vocal_slider(
                                    ui,
                                    slider_id,
                                    slider_r,
                                    state.karaoke.vocal_level,
                                    state.revision,
                                    state.karaoke.solo_vocal,
                                    out,
                                );

                                // Tick labels mathematically aligned to the 4 slider detents.
                                let tick_style = TypeRole::LabelSmall.style();
                                let (tr, _) = ui.allocate_exact_size(vec2(inner_w, tick_style.line_height + 2.0), Sense::hover());
                                let track_left = slider_r.left() + SLIDER_HANDLE_INSET;
                                let track_w = (slider_r.width() - SLIDER_HANDLE_INSET * 2.0).max(1.0);
                                for (tick, lbl) in karaoke_ui::VOCAL_TICKS
                                    .into_iter()
                                    .zip(["0%", "20%", "50%", "100%"])
                                {
                                    let active_tick = !state.karaoke.solo_vocal && (val - tick).abs() < 0.03;
                                    let col = if active_tick { s.primary } else { s.on_surface_variant };
                                    let st = if active_tick { TypeRole::LabelSmall.emphasized() } else { tick_style };
                                    let g = text::line(ui, lbl, st, col, 40.0);
                                    let tx = track_left + tick * track_w;
                                    let gx = if tick <= 0.01 {
                                        slider_r.left()
                                    } else if tick >= 0.99 {
                                        slider_r.right() - g.size().x
                                    } else {
                                        (tx - g.size().x * 0.5).clamp(slider_r.left(), slider_r.right() - g.size().x)
                                    };
                                    ui.painter().galley(pos2(gx, tr.top()), g, col);
                                }

                                ui.add_space(12.0);
                                let (div, _) = ui.allocate_exact_size(vec2(inner_w, 1.0), Sense::hover());
                                ui.painter().rect_filled(div, 0.0, s.outline_variant.gamma_multiply(0.35));
                                ui.add_space(12.0);

                                // Styled «Чисто вокал» toggle row with On/Off pill.
                                let (solo_r, _) = ui.allocate_exact_size(vec2(inner_w, 52.0), Sense::hover());
                                let solo_resp = ui.interact(solo_r, sheet.with("solo"), Sense::click());
                                let solo_fill = if state.karaoke.solo_vocal {
                                    s.secondary_container
                                } else {
                                    s.surface_container_high
                                };
                                let solo_ink = if state.karaoke.solo_vocal {
                                    s.on_secondary_container
                                } else {
                                    s.on_surface
                                };
                                let solo_bg = if solo_resp.is_pointer_button_down_on() {
                                    solo_fill.lerp_to_gamma(solo_ink, 0.10)
                                } else {
                                    solo_fill
                                };
                                paint::container(ui.painter(), solo_r, Radii::all(16.0), solo_bg, Stroke::NONE);
                                karaoke_ui::paint_solo_vocal_glyph(
                                    ui.painter(),
                                    Rect::from_center_size(pos2(solo_r.left() + 24.0, solo_r.center().y), vec2(22.0, 22.0)),
                                    solo_ink,
                                    state.karaoke.solo_vocal,
                                );
                                let badge_lbl = match (loc, state.karaoke.solo_vocal) {
                                    (Locale::Ru, true) => "Вкл",
                                    (Locale::Ru, false) => "Выкл",
                                    (Locale::En, true) => "On",
                                    (Locale::En, false) => "Off",
                                };
                                let badge_fill = if state.karaoke.solo_vocal {
                                    s.primary
                                } else {
                                    s.surface_container_highest
                                };
                                let badge_ink = if state.karaoke.solo_vocal {
                                    s.on_primary
                                } else {
                                    s.on_surface_variant
                                };
                                let bg_g = text::line(ui, badge_lbl, TypeRole::LabelMedium.emphasized(), badge_ink, 56.0);
                                let bw = (bg_g.size().x + 20.0).max(46.0);
                                let br = Rect::from_min_size(
                                    pos2(solo_r.right() - 12.0 - bw, solo_r.center().y - 13.0),
                                    vec2(bw, 26.0),
                                );
                                paint::container(ui.painter(), br, Radii::all(13.0), badge_fill, Stroke::NONE);
                                ui.painter().galley(
                                    pos2(br.center().x - bg_g.size().x * 0.5, br.center().y - bg_g.size().y * 0.5),
                                    bg_g,
                                    badge_ink,
                                );
                                let ls = TypeRole::BodyLarge.emphasized();
                                text::paint_line(
                                    ui,
                                    pos2(solo_r.left() + 46.0, solo_r.center().y - ls.line_height * 0.5),
                                    kstr.solo_vocal,
                                    ls,
                                    solo_ink,
                                    (br.left() - solo_r.left() - 56.0).max(40.0),
                                );
                                if !suppress_clicks && solo_resp.clicked() {
                                    out.push(Command::KaraokeSetSolo(!state.karaoke.solo_vocal));
                                }
                            });

                            ui.add_space(14.0);

                            // 2) Scope section (connected 22/6dp MD3E segmented buttons).
                            let sec_style = TypeRole::TitleSmall.emphasized();
                            let (sr, _) = ui.allocate_exact_size(vec2(w, sec_style.line_height + 6.0), Sense::hover());
                            text::paint_line(ui, pos2(sr.left() + 4.0, sr.top()), kstr.scope_label, sec_style, s.primary, w - 8.0);
                            let (seg, _) = ui.allocate_exact_size(vec2(w, 50.0), Sense::hover());
                            let gap = 3.0;
                            let half = (seg.width() - gap) * 0.5;
                            for (i, label) in [kstr.scope_session, kstr.scope_single].into_iter().enumerate() {
                                let r = Rect::from_min_size(
                                    pos2(seg.left() + i as f32 * (half + gap), seg.top()),
                                    vec2(half, seg.height()),
                                );
                                let selected = (i == 0 && state.karaoke.scope == KaraokeScope::Session)
                                    || (i == 1 && state.karaoke.scope == KaraokeScope::SingleTrack);
                                let radii = if i == 0 {
                                    Radii([22.0, 6.0, 6.0, 22.0])
                                } else {
                                    Radii([6.0, 22.0, 22.0, 6.0])
                                };
                                let resp = ui.interact(r, sheet.with(("scope", i)), Sense::click());
                                let fill = if selected { s.primary } else { s.surface_container_high };
                                let ink = if selected { s.on_primary } else { s.on_surface_variant };
                                let bg = if resp.is_pointer_button_down_on() {
                                    fill.lerp_to_gamma(ink, 0.12)
                                } else {
                                    fill
                                };
                                paint::container(ui.painter(), r, radii, bg, Stroke::NONE);
                                let g = text::line(ui, label, TypeRole::LabelLarge.emphasized(), ink, r.width() - 16.0);
                                ui.painter().galley(
                                    pos2(r.center().x - g.size().x * 0.5, r.center().y - g.size().y * 0.5),
                                    g,
                                    ink,
                                );
                                if !suppress_clicks && resp.clicked() {
                                    out.push(Command::KaraokeSetScope(if i == 0 {
                                        KaraokeScope::Session
                                    } else {
                                        KaraokeScope::SingleTrack
                                    }));
                                }
                            }

                            ui.add_space(14.0);

                            // 3) Passive source & model card with leading icon and Ready badge.
                            let (src_icon, source_text) = match &state.karaoke.source {
                                Some(KaraokeSource::MeshPeer { name }) => (
                                    Icon::Computer,
                                    KaraokeStrings::from_peer_in(loc, name, state.karaoke.active_bytes),
                                ),
                                _ => (
                                    Icon::DownloadDone,
                                    KaraokeStrings::offline_cache_in(loc, state.karaoke.active_bytes),
                                ),
                            };
                            let model = match state.karaoke.phase {
                                KaraokePhase::Ready { model, .. } | KaraokePhase::Separating { model, .. } => {
                                    model_label(model, loc)
                                }
                                _ => kstr.model_auto,
                            };
                            surface_card(ui, w, s.surface_container_high, |ui| {
                                let inner_w = ui.available_width();
                                let (row_r, _) = ui.allocate_exact_size(vec2(inner_w, 42.0), Sense::hover());
                                let ic = Rect::from_min_size(pos2(row_r.left(), row_r.center().y - 18.0), vec2(36.0, 36.0));
                                paint::container(ui.painter(), ic, Radii::all(18.0), s.secondary_container, Stroke::NONE);
                                src_icon
                                    .widget(true, s.on_secondary_container, 20.0)
                                    .paint_at(ui, Rect::from_center_size(ic.center(), vec2(20.0, 20.0)));

                                let ready_g = text::line(
                                    ui,
                                    kstr.ready_short,
                                    TypeRole::LabelMedium.emphasized(),
                                    s.on_secondary_container,
                                    76.0,
                                );
                                let badge_w = ready_g.size().x + 18.0;
                                let badge_r = Rect::from_min_size(
                                    pos2(row_r.right() - badge_w, row_r.center().y - 12.0),
                                    vec2(badge_w, 24.0),
                                );
                                paint::container(ui.painter(), badge_r, Radii::all(12.0), s.secondary_container, Stroke::NONE);
                                ui.painter().galley(
                                    pos2(badge_r.center().x - ready_g.size().x * 0.5, badge_r.center().y - ready_g.size().y * 0.5),
                                    ready_g,
                                    s.on_secondary_container,
                                );

                                let text_x = ic.right() + 12.0;
                                let text_w = (badge_r.left() - text_x - 10.0).max(48.0);
                                let ms = TypeRole::BodyMedium.emphasized();
                                let ss = TypeRole::BodySmall.style();
                                text::paint_line(ui, pos2(text_x, row_r.top() + 2.0), model, ms, s.on_surface, text_w);
                                text::paint_line(
                                    ui,
                                    pos2(text_x, row_r.top() + ms.line_height + 4.0),
                                    source_text,
                                    ss,
                                    s.on_surface_variant,
                                    text_w,
                                );
                            });

                            ui.add_space(16.0);

                            // 4) Close Karaoke pill button.
                            let (btn_r, _) = ui.allocate_exact_size(vec2(w, 52.0), Sense::hover());
                            if action_button(
                                ui,
                                btn_r,
                                kstr.close_karaoke,
                                s.error_container,
                                s.on_error_container,
                                sheet.with("off"),
                                suppress_clicks,
                            ) {
                                out.push(Command::KaraokeOff);
                                close_now = true;
                            }
                        }

                        ui.add_space(20.0 + bottom_inset);
                    });

                let pin_watching = self.drag.is_some_and(|d| !d.active)
                    && nikgob_md3e::drag_axis(ui.ctx()) == nikgob_md3e::DragAxis::Undecided;
                if !pin_watching {
                    self.scroll_y = so.state.offset.y;
                }
                crate::parts::scroll_divider(ui, body, so.state.offset.y);
            });

        if close_now {
            self.close();
            self.reveal.go(0.0, spring, now);
        }
        action
    }
}

fn surface_card(ui: &mut Ui, width: f32, fill: Color32, add_contents: impl FnOnce(&mut Ui)) {
    egui::Frame::NONE
        .fill(fill)
        .corner_radius(egui::CornerRadius::same(20))
        .inner_margin(egui::Margin::same(16))
        .show(ui, |ui| {
            ui.set_width((width - 32.0).max(120.0));
            ui.spacing_mut().item_spacing.y = 0.0;
            add_contents(ui);
        });
}

fn wrapped_text(ui: &mut Ui, text_str: &str, style: nikgob_md3e::TypeStyle, color: Color32) {
    let mut rt = RichText::new(text_str).font(style.font_id()).color(color);
    if style.tracking != 0.0 {
        rt = rt.extra_letter_spacing(style.tracking);
    }
    ui.add(egui::Label::new(rt).wrap().selectable(false));
}

fn action_button(
    ui: &mut Ui,
    rect: Rect,
    label: &str,
    fill: Color32,
    ink: Color32,
    id: Id,
    suppress_clicks: bool,
) -> bool {
    let resp = ui.interact(rect, id, Sense::click());
    let bg = if resp.is_pointer_button_down_on() {
        fill.lerp_to_gamma(ink, 0.14)
    } else {
        fill
    };
    paint::container(ui.painter(), rect, Radii::all(rect.height() * 0.5), bg, Stroke::NONE);
    let g = text::line(ui, label, TypeRole::LabelLarge.emphasized(), ink, rect.width() - 24.0);
    ui.painter().galley(
        pos2(rect.center().x - g.size().x * 0.5, rect.center().y - g.size().y * 0.5),
        g,
        ink,
    );
    !suppress_clicks && resp.clicked()
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, PointerButton, RawInput};

    fn context() -> Context {
        let ctx = Context::default();
        let mut fonts = egui::FontDefinitions::default();
        nikgob_md3e::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        nikgob_md3e::icons::install(&ctx);
        Theme::default().install(&ctx);
        ctx
    }

    fn state(phase: KaraokePhase) -> ViewState {
        let mut state = ViewState::default();
        state.karaoke.active = true;
        state.karaoke.available = true;
        state.karaoke.phase = phase;
        state
    }

    fn frame(ctx: &Context, events: Vec<Event>, draw: impl FnMut(&mut Ui)) {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(392.0, 852.0));
        let time = ctx.input(|i| i.time + 0.016);
        let mut output = ctx.run_ui(
            RawInput { screen_rect: Some(screen), time: Some(time), events, ..Default::default() },
            draw,
        );
        output.textures_delta.clear();
    }

    fn click_at(ctx: &Context, pos: Pos2, mut draw: impl FnMut(&mut Ui)) {
        frame(ctx, Vec::new(), &mut draw);
        frame(
            ctx,
            vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: Modifiers::NONE,
                },
            ],
            &mut draw,
        );
        frame(
            ctx,
            vec![Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: false,
                modifiers: Modifiers::NONE,
            }],
            &mut draw,
        );
    }

    fn widget_center(ctx: &Context, id: Id) -> Pos2 {
        ctx.read_response(id)
            .unwrap_or_else(|| panic!("widget {id:?} was not laid out"))
            .rect
            .center()
    }

    #[test]
    fn renders_all_states_on_phone_canvas() {
        let phases = [
            KaraokePhase::Ready { model: StemModelUsed::RoFormer, fallback: None },
            KaraokePhase::Separating { progress: 0.46, model: StemModelUsed::RoFormer },
            KaraokePhase::NeedsPeer,
            KaraokePhase::Error("failed".to_owned()),
        ];
        for phase in phases {
            let ctx = context();
            let mut sheet = KaraokeSheet::default();
            sheet.open();
            sheet.reveal.hold(1.0, 1.0);
            let state = state(phase);
            frame(&ctx, Vec::new(), |ui| {
                let _ = sheet.show(ui.ctx(), &state, 0.0, &mut Vec::new());
            });
        }
    }

    #[test]
    fn active_sheet_off_button_emits_off_command() {
        let ctx = context();
        let mut sheet = KaraokeSheet::default();
        sheet.open();
        sheet.reveal.hold(1.0, 1.0);
        let state = state(KaraokePhase::Ready { model: StemModelUsed::RoFormer, fallback: None });
        let mut out = Vec::new();
        frame(&ctx, Vec::new(), |ui| {
            let _ = sheet.show(ui.ctx(), &state, 0.0, &mut out);
        });
        let pos = widget_center(&ctx, Id::new("phone-karaoke-sheet").with("off"));
        click_at(&ctx, pos, |ui| {
            let _ = sheet.show(ui.ctx(), &state, 0.0, &mut out);
        });
        assert!(out.contains(&Command::KaraokeOff), "expected KaraokeOff in {out:?}");
        assert!(!sheet.is_open());
    }

    #[test]
    fn active_sheet_save_and_solo_emit_real_commands() {
        let ctx = context();
        let mut sheet = KaraokeSheet::default();
        sheet.open();
        sheet.reveal.hold(1.0, 1.0);
        let state = state(KaraokePhase::Ready { model: StemModelUsed::RoFormer, fallback: None });
        let mut out = Vec::new();
        frame(&ctx, Vec::new(), |ui| {
            let _ = sheet.show(ui.ctx(), &state, 0.0, &mut out);
        });
        let save_pos = widget_center(&ctx, Id::new("phone-karaoke-sheet").with("header-save"));
        click_at(&ctx, save_pos, |ui| {
            let _ = sheet.show(ui.ctx(), &state, 0.0, &mut out);
        });
        let solo_pos = widget_center(&ctx, Id::new("phone-karaoke-sheet").with("solo"));
        click_at(&ctx, solo_pos, |ui| {
            let _ = sheet.show(ui.ctx(), &state, 0.0, &mut out);
        });
        assert!(out.contains(&Command::KaraokeSetSaved(true)), "expected KaraokeSetSaved(true) in {out:?}");
        assert!(out.contains(&Command::KaraokeSetSolo(true)), "expected KaraokeSetSolo(true) in {out:?}");
    }

    #[test]
    fn offline_sheet_open_mesh_action_is_reported() {
        let ctx = context();
        let mut sheet = KaraokeSheet::default();
        sheet.open();
        sheet.reveal.hold(1.0, 1.0);
        let state = state(KaraokePhase::NeedsPeer);
        let mut action = KaraokeSheetAction::None;
        frame(&ctx, Vec::new(), |ui| {
            action = sheet.show(ui.ctx(), &state, 0.0, &mut Vec::new());
        });
        let pos = widget_center(&ctx, Id::new("phone-karaoke-sheet").with("mesh"));
        click_at(&ctx, pos, |ui| {
            let a = sheet.show(ui.ctx(), &state, 0.0, &mut Vec::new());
            if a != KaraokeSheetAction::None {
                action = a;
            }
        });
        assert_eq!(action, KaraokeSheetAction::OpenMesh);
        assert!(!sheet.is_open());
    }

    #[test]
    fn lyrics_pill_more_button_opens_sheet_and_mic_toggles_vocals() {
        let ctx = context();
        let mut state = state(KaraokePhase::Ready { model: StemModelUsed::RoFormer, fallback: None });
        let rect = Rect::from_min_size(pos2(12.0, 44.0), vec2(368.0, 42.0));
        let mut out = Vec::new();
        let mut opened = false;
        let more_pos = pos2(rect.right() - 21.0, rect.center().y);
        click_at(&ctx, more_pos, |ui| {
            if show_lyrics_pill(ui, rect, &state, &mut out) {
                opened = true;
            }
        });
        assert!(opened, "tapping more icon on lyrics pill should open KaraokeSheet");

        out.clear();
        opened = false;
        state.karaoke.vocal_level = 0.2;
        let mic_pos = pos2(rect.left() + 21.0, rect.center().y);
        click_at(&ctx, mic_pos, |ui| {
            if show_lyrics_pill(ui, rect, &state, &mut out) {
                opened = true;
            }
        });
        assert!(!opened, "tapping mic on ready pill should toggle vocal mute, not open sheet");
        assert!(
            out.iter().any(|c| matches!(c, Command::KaraokeSetVocal(v) if *v <= 0.01 || *v >= 0.99)),
            "expected vocal mute/restore command in {out:?}"
        );
    }
}
