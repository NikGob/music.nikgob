use egui::{
    Color32, Context, Id, Key, LayerId, Modifiers, Order, Pos2, Rect, Sense, Stroke, Ui,
    UiBuilder, pos2, vec2,
};
use nikgob_core::i18n::{KaraokeStrings, Locale, common_in, karaoke_in};
use nikgob_md3e::components::paint::{self, Radii};
use nikgob_md3e::components::{Switch, anim, wavy_progress, wavy_progress_indeterminate};
use nikgob_md3e::screens::karaoke_ui;
use nikgob_md3e::tokens::Elevation;
use nikgob_md3e::{Icon, Theme, TypeRole};
use nikgob_view::{
    Command, KaraokeNext, KaraokePhase, KaraokeScope, KaraokeSource, StemModelUsed, ViewState,
};

use crate::gesture::{self, Sprung};
use crate::text;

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
    interactive: bool,
    out: &mut Vec<Command>,
) -> bool {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let hit = Rect::from_center_size(rect.center(), vec2(48.0, 48.0));
    let resp = if interactive {
        ui.interact(hit, id, Sense::click())
    } else {
        ui.interact(hit, id, Sense::hover())
    };
    if interactive && resp.is_pointer_button_down_on() {
        paint::container(
            ui.painter(),
            rect,
            Radii::all(rect.width() * 0.5),
            s.on_secondary_container.gamma_multiply(0.16),
            Stroke::NONE,
        );
    }
    let ink = s.on_secondary_container;
    let glyph = rect.shrink(7.0);
    let ready = state.karaoke.active
        && matches!(state.karaoke.phase, KaraokePhase::Ready { .. } | KaraokePhase::Idle);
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
        rect.width() * 0.5 + 0.5,
        &state.karaoke.phase,
        state.karaoke.streaming_progress,
        (s.primary, s.outline_variant.gamma_multiply(0.42)),
    );
    if !interactive || suppress_clicks || !resp.clicked() {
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

/// Short passive label shown in the mini-player subtitle when karaoke is active.
pub fn mini_badge_text(state: &ViewState) -> String {
    let loc = state.prefs.resolved_locale();
    let k = karaoke_in(loc);
    match &state.karaoke.phase {
        KaraokePhase::Separating { progress, .. } | KaraokePhase::DownloadingModel { progress } => {
            if *progress > 0.005 {
                format!("{}%", (progress.clamp(0.0, 1.0) * 100.0).round() as u8)
            } else {
                "…".to_owned()
            }
        }
        KaraokePhase::WaitingBuffer => "…".to_owned(),
        KaraokePhase::NeedsPeer => k.peer_disconnected.to_owned(),
        KaraokePhase::Error(_) | KaraokePhase::Unavailable => "!".to_owned(),
        KaraokePhase::Ready { .. } | KaraokePhase::Idle => {
            if state.karaoke.solo_vocal {
                match loc {
                    Locale::Ru => "Соло".to_owned(),
                    Locale::En => "Solo".to_owned(),
                }
            } else {
                format!("{}%", (state.karaoke.vocal_level.clamp(0.0, 1.0) * 100.0).round() as u8)
            }
        }
    }
}

/// Compact 40 dp circular MD3E button placed in the mobile Now Playing bottom
/// action row while karaoke is active (between the 5-button group and `⋮`),
/// keeping the cover and lyrics canvas completely unobstructed. Tapping opens
/// [`KaraokeSheet`] with the full vocal slider and settings.
pub fn show_bottom_button(
    ui: &mut Ui,
    rect: Rect,
    id: Id,
    state: &ViewState,
    allow_clicks: bool,
) -> bool {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let hit = Rect::from_center_size(rect.center(), vec2(48.0, 48.0));
    let resp = ui.interact(hit, id, Sense::click());
    let radii = Radii::all(rect.width() * 0.5);

    let ready = matches!(state.karaoke.phase, KaraokePhase::Ready { .. } | KaraokePhase::Idle);
    let is_preparing = matches!(
        state.karaoke.phase,
        KaraokePhase::Separating { .. }
            | KaraokePhase::DownloadingModel { .. }
            | KaraokePhase::WaitingBuffer
    );
    let is_offline = matches!(state.karaoke.phase, KaraokePhase::NeedsPeer);
    let is_error = matches!(
        state.karaoke.phase,
        KaraokePhase::Error(_) | KaraokePhase::Unavailable
    );

    let (fill, ink, stroke) = if is_error {
        (s.error_container, s.on_error_container, Stroke::NONE)
    } else if is_offline {
        (
            s.surface_container_high,
            s.on_surface_variant,
            Stroke::new(1.0, s.outline_variant.gamma_multiply(0.75)),
        )
    } else if is_preparing {
        (s.secondary_container, s.on_secondary_container, Stroke::NONE)
    } else {
        (s.primary, s.on_primary, Stroke::NONE)
    };

    paint::container(ui.painter(), rect, radii, fill, stroke);
    let layer = anim::fraction(
        ui.ctx(),
        id.with("l"),
        if resp.is_pointer_button_down_on() { 0.12 } else { 0.0 },
        theme.motion.fast_effects,
    );
    paint::state_layer(ui.painter(), rect, radii, ink, layer);

    let icon_rect = Rect::from_center_size(rect.center(), vec2(21.0, 21.0));
    if is_error {
        Icon::Error.widget(true, ink, 21.0).paint_at(ui, icon_rect);
    } else if ready && state.karaoke.solo_vocal {
        karaoke_ui::paint_solo_vocal_glyph(ui.painter(), icon_rect, ink, true);
    } else if ready && state.karaoke.vocal_level < 0.02 {
        karaoke_ui::paint_mic_off_glyph(ui.painter(), icon_rect, ink, fill);
    } else {
        karaoke_ui::paint_mic_glyph(ui.painter(), icon_rect, ink, ready);
    }

    if is_preparing || (ready && state.karaoke.streaming_progress.is_some()) {
        let ring_fg = if is_preparing { s.primary } else { s.on_primary };
        let ring_bg = ring_fg.gamma_multiply(0.24);
        karaoke_ui::paint_phase_ring(
            ui.ctx(),
            ui.painter(),
            id.with("ring"),
            rect.center(),
            rect.width() * 0.5 - 1.5,
            &state.karaoke.phase,
            state.karaoke.streaming_progress,
            (ring_fg, ring_bg),
        );
    } else if is_offline {
        // Subtle status dot so offline/retry state stands out at a glance.
        let dot = pos2(rect.right() - 5.0, rect.top() + 5.0);
        ui.painter().circle_filled(dot, 4.5, s.surface);
        ui.painter().circle_filled(dot, 3.0, s.tertiary);
    }

    allow_clicks && resp.clicked()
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
    /// Brief grace deadline after `open_karaoke` dispatches `Command::KaraokeToggle`
    /// so the sheet shows a preparing indicator instead of flashing the offline
    /// card for 1–2 frames while the runtime processes activation.
    activating_until: Option<f64>,
}

impl Default for KaraokeSheet {
    fn default() -> Self {
        Self {
            open: false,
            reveal: Sprung::at(0.0),
            drag: None,
            scroll_y: 0.0,
            slider_rect: None,
            activating_until: None,
        }
    }
}

impl KaraokeSheet {
    #[cfg(test)]
    pub fn open(&mut self) {
        self.open_activating(false);
    }

    pub fn open_activating(&mut self, activating: bool) {
        self.open = true;
        self.drag = None;
        self.scroll_y = 0.0;
        self.activating_until = activating.then_some(f64::NAN);
    }

    pub fn close(&mut self) {
        self.open = false;
        self.drag = None;
        self.activating_until = None;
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
        let pending_activation =
            if active || !matches!(state.karaoke.phase, KaraokePhase::Idle) {
                self.activating_until = None;
                false
            } else if let Some(until) = self.activating_until {
                let deadline = if until.is_nan() {
                    let d = now + 0.4;
                    self.activating_until = Some(d);
                    d
                } else {
                    until
                };
                if now < deadline {
                    ctx.request_repaint_after(std::time::Duration::from_millis(50));
                    true
                } else {
                    self.activating_until = None;
                    false
                }
            } else {
                false
            };
        let is_offline = !pending_activation
            && (matches!(state.karaoke.phase, KaraokePhase::NeedsPeer)
                || (!active && state.karaoke.cache_entries == 0 && state.karaoke.peer_name.is_none()));
        let is_preparing = !is_offline
            && (pending_activation
                || matches!(
                    state.karaoke.phase,
                    KaraokePhase::Separating { .. }
                        | KaraokePhase::DownloadingModel { .. }
                        | KaraokePhase::WaitingBuffer
                ));
        let is_error = !is_offline && matches!(
            state.karaoke.phase,
            KaraokePhase::Error(_) | KaraokePhase::Unavailable
        );

        let screen = ctx.content_rect();
        let bottom_inset = nikgob_md3e::components::sheet::bottom_inset(ctx);
        let ready = !is_offline && !is_preparing && !is_error;
        let next = match state.karaoke.next {
            KaraokeNext::Preparing => Some(kstr.status_next_preparing),
            KaraokeNext::Ready => Some(kstr.status_next_ready),
            KaraokeNext::None => None,
        }.filter(|_| ready && state.karaoke.scope == KaraokeScope::Session);
        let error_galleys = is_error.then(|| {
            let card_w = (screen.width() - 32.0).max(200.0);
            let text_w = ((card_w - 28.0).max(120.0) - 36.0 - 12.0).max(80.0);
            let title_g = wrap_galley(ctx, status_text(state), TypeRole::BodyLarge.emphasized(), s.on_surface, text_w);
            let sub_g = wrap_galley(
                ctx,
                kstr.plays_with_vocals.to_owned(),
                TypeRole::BodySmall.style(),
                s.on_surface_variant,
                text_w,
            );
            (title_g, sub_g)
        });
        let content_h = if is_offline {
            if active { 402.0 } else { 356.0 }
        } else if is_preparing {
            320.0
        } else if let Some((ref title_g, ref sub_g)) = error_galleys {
            let row_h = (title_g.size().y + 4.0 + sub_g.size().y).max(40.0);
            (176.0 + row_h).ceil()
        } else {
            400.0
        };
        let want_h = content_h + bottom_inset;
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

                let handle_h = 20.0;
                let header = Rect::from_min_max(
                    pos2(rect.left() + 16.0, rect.top() + handle_h),
                    pos2(rect.right() - 16.0, rect.top() + handle_h + 48.0),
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

                let handle = Rect::from_center_size(pos2(rect.center().x, rect.top() + handle_h * 0.5), vec2(36.0, 4.0));
                paint::container(
                    ui.painter(),
                    handle,
                    Radii::all(2.0),
                    s.on_surface_variant.gamma_multiply(if dragging_sheet { 0.85 } else { 0.4 }),
                    Stroke::NONE,
                );

                let slider_id = sheet.with("slider");
                let mic = Rect::from_center_size(pos2(header.left() + 20.0, header.center().y), vec2(36.0, 36.0));
                paint::container(ui.painter(), mic, Radii::all(18.0), s.secondary_container, Stroke::NONE);
                let mic_interactive = active && matches!(state.karaoke.phase, KaraokePhase::Ready { .. });
                mic_button(ui, mic, state, sheet.with("header-mic"), slider_id, suppress_clicks, mic_interactive, out);

                let close = Rect::from_min_size(pos2(header.right() - 40.0, header.center().y - 20.0), vec2(40.0, 40.0));
                let close_resp = ui.interact(close.expand(4.0), sheet.with("close"), Sense::click());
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

                let title_style = TypeRole::TitleLarge.emphasized();
                let title_x = mic.right() + 12.0;
                let title_w = close.left() - 8.0 - title_x;
                let subtitle = TypeRole::BodySmall.style();
                let title_y = header.center().y - (title_style.line_height
                    + if next.is_some() { subtitle.line_height } else { 0.0 }) * 0.5;
                text::paint_line(ui, pos2(title_x, title_y), kstr.title, title_style, s.on_surface, title_w);
                if let Some(next) = next {
                    text::paint_line(
                        ui, pos2(title_x, title_y + title_style.line_height),
                        next, subtitle, s.on_surface_variant, title_w,
                    );
                }

                self.slider_rect = None;
                let body = Rect::from_min_max(
                    pos2(rect.left() + 16.0, header.bottom() + 8.0),
                    pos2(rect.right() - 16.0, screen.bottom()),
                );
                let mut bui = ui.new_child(UiBuilder::new().max_rect(body).id_salt("phone-karaoke-sheet-body"));
                bui.set_clip_rect(body.intersect(screen));

                let so = crate::scroll_drag(&bui, "phone-karaoke-sheet-scroll", false, !dragging_sheet)
                    .show(&mut bui, |ui| {
                        let w = ui.available_width().max(200.0);
                        ui.spacing_mut().item_spacing.y = 0.0;

                        if is_offline {
                            surface_card(ui, w, s.surface_container, |ui| {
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
                                ui.add_space(12.0);
                                wrapped_text(ui, kstr.peer_offline_body, TypeRole::BodyLarge.style(), s.on_surface_variant);
                                ui.add_space(12.0);
                                let (line, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
                                ui.painter().rect_filled(line, 0.0, s.outline_variant.gamma_multiply(0.6));
                                ui.add_space(12.0);
                                let summary = KaraokeStrings::saved_offline_summary_in(
                                    loc, state.karaoke.cache_entries, state.karaoke.cache_bytes,
                                );
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 8.0;
                                    let (ic, _) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::hover());
                                    Icon::DownloadDone.widget(true, s.primary, 20.0).paint_at(ui, ic);
                                    wrapped_text(ui, &summary, TypeRole::LabelLarge.emphasized(), s.on_surface);
                                });
                            });
                        } else if is_preparing {
                            surface_card(ui, w, s.surface_container, |ui| {
                                ui.add_space(6.0);
                                let status = if pending_activation {
                                    kstr.status_waiting_buffer.to_owned()
                                } else {
                                    status_text(state)
                                };
                                wrapped_text(ui, &status, TypeRole::BodyLarge.emphasized(), s.on_surface);
                                ui.add_space(14.0);
                                let bar_w = ui.available_width();
                                match state.karaoke.phase {
                                    KaraokePhase::WaitingBuffer | KaraokePhase::Idle => {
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
                                ui.add_space(12.0);
                                wrapped_text(ui, kstr.keeps_playing_title, TypeRole::BodyMedium.style(), s.on_surface_variant);
                                ui.add_space(6.0);
                            });
                        } else if let Some((title_g, sub_g)) = error_galleys {
                            surface_card(ui, w, s.surface_container, |ui| {
                                let inner_w = ui.available_width();
                                let title_h = title_g.size().y;
                                let text_h = title_h + 4.0 + sub_g.size().y;
                                let row_h = text_h.max(40.0);
                                let (row, _) = ui.allocate_exact_size(vec2(inner_w, row_h), Sense::hover());
                                let ic = Rect::from_center_size(pos2(row.left() + 18.0, row.center().y), vec2(36.0, 36.0));
                                paint::container(ui.painter(), ic, Radii::all(18.0), s.error_container, Stroke::NONE);
                                Icon::Error
                                    .widget(true, s.on_error_container, 20.0)
                                    .paint_at(ui, Rect::from_center_size(ic.center(), vec2(20.0, 20.0)));
                                let tx = ic.right() + 12.0;
                                let ty = row.center().y - text_h * 0.5;
                                ui.painter().galley(pos2(tx, ty), title_g, s.on_surface);
                                ui.painter().galley(pos2(tx, ty + title_h + 4.0), sub_g, s.on_surface_variant);
                            });
                        } else {
                            surface_card(ui, w, s.surface_container, |ui| {
                                let inner_w = ui.available_width();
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
                                ui.add_space(4.0);
                                let (slider_r, _) = ui.allocate_exact_size(vec2(inner_w, 48.0), Sense::hover());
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

                                let readout = if state.karaoke.solo_vocal {
                                    mini_badge_text(state)
                                } else {
                                    format!("{}%", (val.clamp(0.0, 1.0) * 100.0).round() as u8)
                                };
                                let pg = text::line(ui, readout, head_style, s.primary, 52.0);
                                ui.painter().galley(
                                    pos2(hr.right() - pg.size().x, hr.center().y - pg.size().y * 0.5),
                                    pg,
                                    s.primary,
                                );

                                let tick_style = TypeRole::LabelSmall.style();
                                let (tr, _) = ui.allocate_exact_size(vec2(inner_w, tick_style.line_height), Sense::hover());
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

                                ui.add_space(8.0);
                                let (div, _) = ui.allocate_exact_size(vec2(inner_w, 1.0), Sense::hover());
                                ui.painter().rect_filled(div, 0.0, s.outline_variant.gamma_multiply(0.45));
                                ui.add_space(6.0);

                                let (solo_row, _) = ui.allocate_exact_size(vec2(inner_w, 40.0), Sense::hover());
                                let solo_hit = solo_row.expand2(vec2(0.0, 4.0));
                                let solo_resp = ui.interact(solo_hit, sheet.with("solo"), Sense::click());
                                if solo_resp.is_pointer_button_down_on() {
                                    paint::container(
                                        ui.painter(),
                                        solo_hit.expand2(vec2(6.0, 0.0)),
                                        Radii::all(12.0),
                                        s.on_surface.gamma_multiply(0.08),
                                        Stroke::NONE,
                                    );
                                }
                                let solo = state.karaoke.solo_vocal;
                                let icon_col = if solo { s.primary } else { s.on_surface_variant };
                                let icon_r = Rect::from_center_size(
                                    pos2(solo_row.left() + 10.0, solo_row.center().y),
                                    vec2(20.0, 20.0),
                                );
                                karaoke_ui::paint_solo_vocal_glyph(ui.painter(), icon_r, icon_col, solo);
                                let label_x = icon_r.right() + 10.0;
                                let label_w = (solo_row.right() - 62.0 - label_x).max(40.0);
                                let solo_style = TypeRole::BodyLarge.emphasized();
                                text::paint_line(
                                    ui,
                                    pos2(label_x, solo_row.center().y - solo_style.line_height * 0.5),
                                    kstr.solo_vocal,
                                    solo_style,
                                    s.on_surface,
                                    label_w,
                                );
                                let mut next_solo = solo;
                                let sw = Rect::from_min_size(
                                    pos2(solo_row.right() - 52.0, solo_row.center().y - 16.0),
                                    vec2(52.0, 32.0),
                                );
                                crate::parts::put(
                                    ui,
                                    sw,
                                    Switch::new(&mut next_solo).id_salt(sheet.with("solo-sw")),
                                );
                                if !suppress_clicks && (next_solo != solo || solo_resp.clicked()) {
                                    out.push(Command::KaraokeSetSolo(!solo));
                                }
                            });

                            ui.add_space(10.0);

                            let (seg, _) = ui.allocate_exact_size(vec2(w, 48.0), Sense::hover());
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
                                paint::container(ui.painter(), r.shrink2(vec2(0.0, 2.0)), radii, bg, Stroke::NONE);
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

                            ui.add_space(8.0);
                            let source = match &state.karaoke.source {
                                Some(KaraokeSource::MeshPeer { name }) => {
                                    KaraokeStrings::from_peer_in(loc, name, state.karaoke.active_bytes)
                                }
                                _ => KaraokeStrings::offline_cache_in(loc, state.karaoke.active_bytes),
                            };
                            let model = match state.karaoke.phase {
                                KaraokePhase::Ready { model, .. } => model_label(model, loc),
                                _ => kstr.model_auto,
                            };
                            let caption = text::centred(
                                ui, format!("{model} · {source}"), TypeRole::BodySmall.style(),
                                s.on_surface_variant, w, usize::MAX,
                            );
                            let (row, _) = ui.allocate_exact_size(vec2(w, caption.size().y), Sense::hover());
                            ui.painter().galley(row.center_top(), caption, s.on_surface_variant);
                        }

                        if is_offline || is_error {
                            ui.add_space(16.0);
                            let (row, _) = ui.allocate_exact_size(vec2(w, 48.0), Sense::hover());
                            let split = (w - 8.0) * if is_offline { 0.43 } else { 0.38 };
                            let retry = Rect::from_min_size(row.min, vec2(split, row.height()));
                            let other = Rect::from_min_max(pos2(retry.right() + 8.0, row.top()), row.max);
                            if action_button(ui, retry, kstr.retry, s.primary, s.on_primary, sheet.with("retry"), suppress_clicks) {
                                out.push(Command::KaraokeRetryCurrent);
                            }
                            if is_offline {
                                if action_button(
                                    ui, other, kstr.open_mesh, s.secondary_container, s.on_secondary_container,
                                    sheet.with("mesh"), suppress_clicks,
                                ) {
                                    action = KaraokeSheetAction::OpenMesh;
                                    close_now = true;
                                }
                            } else if action_button(
                                ui, other, kstr.turn_off, s.surface_container_high, s.on_surface, sheet.with("off"), suppress_clicks,
                            ) {
                                out.push(Command::KaraokeOff);
                                close_now = true;
                            }
                        }

                        if ready || (is_offline && active) || is_preparing {
                            ui.add_space(if is_preparing { 16.0 } else { 10.0 });
                            let (label, id) = if is_preparing {
                                (common_in(loc).cancel, "cancel")
                            } else {
                                (kstr.turn_off, "off")
                            };
                            let (btn, _) = ui.allocate_exact_size(vec2(w, 48.0), Sense::hover());
                            if action_button(
                                ui, btn, label, s.surface_container_high, s.on_surface, sheet.with(id), suppress_clicks,
                            ) {
                                out.push(Command::KaraokeOff);
                                close_now = true;
                            }
                        }

                        ui.add_space(8.0 + bottom_inset);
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
        .inner_margin(egui::Margin::same(14))
        .show(ui, |ui| {
            ui.set_width((width - 28.0).max(120.0));
            ui.spacing_mut().item_spacing.y = 0.0;
            add_contents(ui);
        });
}

fn wrap_galley(
    ctx: &Context,
    text: String,
    style: nikgob_md3e::TypeStyle,
    color: Color32,
    max_width: f32,
) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::single_section(text, style.text_format(color));
    job.wrap = egui::text::TextWrapping { max_width: max_width.max(1.0), ..Default::default() };
    ctx.fonts_mut(|f| f.layout_job(job))
}

fn wrapped_text(ui: &mut Ui, text_str: &str, style: nikgob_md3e::TypeStyle, color: Color32) {
    ui.add(egui::Label::new(style.rich_para(text_str, color)).wrap().selectable(false));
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
    fn compact_sheet_fits_both_phone_sizes_without_elision() {
        use nikgob_view::LangPref;
        let id = Id::new("phone-karaoke-sheet");
        let inset = 24.0;
        for size in [vec2(360.0, 800.0), vec2(392.0, 852.0)] {
            let screen = Rect::from_min_size(Pos2::ZERO, size);
            for lang in [LangPref::Ru, LangPref::En] {
                let ctx = context();
                nikgob_md3e::components::sheet::set_bottom_inset(&ctx, inset);
                for (phase, height, last) in [
                    (KaraokePhase::Ready { model: StemModelUsed::KimVocal2, fallback: None }, 400.0, "off"),
                    (KaraokePhase::Ready { model: StemModelUsed::RoFormer, fallback: None }, 400.0, "off"),
                    (KaraokePhase::Separating { progress: 0.46, model: StemModelUsed::RoFormer }, 320.0, "cancel"),
                    (KaraokePhase::DownloadingModel { progress: 0.5 }, 320.0, "cancel"),
                    (KaraokePhase::WaitingBuffer, 320.0, "cancel"),
                    (KaraokePhase::NeedsPeer, 402.0, "off"),
                    (KaraokePhase::NeedsPeer, 356.0, "mesh"),
                    (KaraokePhase::Error(karaoke_in(lang.resolve_system()).err_offline_models.into()), 284.0, "off"),
                    (KaraokePhase::Unavailable, 284.0, "off"),
                ] {
                    let mut sheet = KaraokeSheet::default();
                    sheet.open();
                    sheet.reveal.hold(1.0, 1.0);
                    let mut st = state(phase);
                    st.prefs.language = lang;
                    st.karaoke.active = last != "mesh";
                    st.karaoke.scope = KaraokeScope::Session;
                    st.karaoke.active_bytes = 9 << 20;
                    st.karaoke.cache_entries = 4;
                    st.karaoke.cache_bytes = 36 << 20;
                    st.karaoke.peer_name = Some("Desktop".into());
                    if matches!(st.karaoke.phase, KaraokePhase::Ready { model: StemModelUsed::KimVocal2, .. }) {
                        st.karaoke.next = KaraokeNext::Ready;
                        st.karaoke.source = Some(KaraokeSource::MeshPeer { name: "Desktop".into() });
                    } else {
                        st.karaoke.next = KaraokeNext::Preparing;
                        st.karaoke.saved = true;
                        st.karaoke.solo_vocal = true;
                    }
                    let mut render = || ctx.run_ui(RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                        sheet.show(ui.ctx(), &st, 0.0, &mut Vec::new());
                    });
                    let _ = render();
                    let output = render();
                    let top = ctx.read_response(id.with("bg")).unwrap().rect.top();
                    let actual = screen.bottom() - top - inset;
                    if matches!(st.karaoke.phase, KaraokePhase::Error(_) | KaraokePhase::Unavailable) {
                        assert!((216.0..=height).contains(&actual), "{:?}: {actual}", st.karaoke.phase);
                    } else {
                        assert_eq!(actual, height);
                    }
                    let hit = |key| {
                        let r = ctx.read_response(id.with(key)).unwrap().rect;
                        assert!(r.width() >= 48.0 && r.height() >= 48.0, "{key} {r:?}");
                        r
                    };
                    hit("header-mic");
                    hit("close");
                    let bottom = hit(last).bottom();
                    assert!(bottom + 8.0 <= screen.bottom() - inset, "{:?} {size:?} {lang:?}", st.karaoke.phase);
                    if matches!(st.karaoke.phase, KaraokePhase::NeedsPeer) {
                        assert_eq!(hit("mesh").left() - hit("retry").right(), 8.0);
                    }
                    if matches!(st.karaoke.phase, KaraokePhase::Ready { .. }) {
                        assert!(actual <= 410.0);
                        assert_eq!(sheet.slider_rect, Some(hit("slider")));
                        hit("solo");
                        assert!(ctx.read_response(id.with("save")).is_none(), "save button should be absent");
                        for i in 0..2usize {
                            assert!(ctx.read_response(id.with(("scope", i))).unwrap().rect.height() >= 48.0);
                        }
                    }
                    for shape in &output.shapes {
                        if let egui::Shape::Text(t) = &shape.shape {
                            assert!(!t.galley.elided, "truncated {:?} at {size:?}", t.galley.text());
                            assert!(
                                shape.clip_rect.contains_rect(t.visual_bounding_rect()),
                                "clipped {:?} at {size:?}", t.galley.text(),
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn active_sheet_off_button_emits_off_command() {
        for (phase, id) in [
            (KaraokePhase::Ready { model: StemModelUsed::RoFormer, fallback: None }, "off"),
            (KaraokePhase::WaitingBuffer, "cancel"),
            (KaraokePhase::NeedsPeer, "off"),
            (KaraokePhase::Error("failed".into()), "off"),
            (KaraokePhase::Unavailable, "off"),
        ] {
            let ctx = context();
            let mut sheet = KaraokeSheet::default();
            sheet.open();
            sheet.reveal.hold(1.0, 1.0);
            let state = state(phase);
            let mut out = Vec::new();
            frame(&ctx, Vec::new(), |ui| {
                let _ = sheet.show(ui.ctx(), &state, 0.0, &mut out);
            });
            let pos = widget_center(&ctx, Id::new("phone-karaoke-sheet").with(id));
            click_at(&ctx, pos, |ui| {
                let _ = sheet.show(ui.ctx(), &state, 0.0, &mut out);
            });
            assert_eq!(out, [Command::KaraokeOff]);
            assert!(!sheet.is_open());
        }
    }

    #[test]
    fn active_sheet_solo_and_scope_emit_real_commands() {
        let ctx = context();
        let mut sheet = KaraokeSheet::default();
        sheet.open();
        sheet.reveal.hold(1.0, 1.0);
        let state = state(KaraokePhase::Ready { model: StemModelUsed::RoFormer, fallback: None });
        let mut out = Vec::new();
        frame(&ctx, Vec::new(), |ui| {
            let _ = sheet.show(ui.ctx(), &state, 0.0, &mut out);
        });
        let solo_pos = widget_center(&ctx, Id::new("phone-karaoke-sheet").with("solo"));
        click_at(&ctx, solo_pos, |ui| {
            let _ = sheet.show(ui.ctx(), &state, 0.0, &mut out);
        });
        for (i, scope) in [KaraokeScope::Session, KaraokeScope::SingleTrack].into_iter().enumerate() {
            let pos = widget_center(&ctx, Id::new("phone-karaoke-sheet").with(("scope", i)));
            click_at(&ctx, pos, |ui| {
                let _ = sheet.show(ui.ctx(), &state, 0.0, &mut out);
            });
            assert_eq!(out.last(), Some(&Command::KaraokeSetScope(scope)));
        }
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
    fn bottom_button_renders_all_phases_with_48dp_hitbox_and_opens_sheet() {
        let phases = [
            KaraokePhase::Ready { model: StemModelUsed::KimVocal2, fallback: None },
            KaraokePhase::Separating { progress: 0.64, model: StemModelUsed::RoFormer },
            KaraokePhase::NeedsPeer,
            KaraokePhase::Error("failed".into()),
        ];
        let rect = Rect::from_min_size(pos2(276.0, 770.0), vec2(40.0, 40.0));
        for phase in phases {
            let ctx = context();
            let st = state(phase);
            let id = Id::new("test-karaoke-bottom-btn");
            let mut opened = false;
            click_at(&ctx, rect.center(), |ui| {
                if show_bottom_button(ui, rect, id, &st, true) {
                    opened = true;
                }
            });
            assert!(opened, "tapping bottom karaoke button must open KaraokeSheet");
            let hit = ctx.read_response(id).expect("button response").rect;
            assert!(hit.width() >= 48.0 && hit.height() >= 48.0, "expected >=48dp hitbox, got {hit:?}");
        }
    }

    #[test]
    fn offline_and_error_sheets_emit_retry_command() {
        for phase in [KaraokePhase::NeedsPeer, KaraokePhase::Error("failed".into()), KaraokePhase::Unavailable] {
            let ctx = context();
            let mut sheet = KaraokeSheet::default();
            sheet.open();
            sheet.reveal.hold(1.0, 1.0);
            let st = state(phase);
            let mut out = Vec::new();
            frame(&ctx, Vec::new(), |ui| {
                let _ = sheet.show(ui.ctx(), &st, 0.0, &mut out);
            });
            let pos = widget_center(&ctx, Id::new("phone-karaoke-sheet").with("retry"));
            click_at(&ctx, pos, |ui| {
                let _ = sheet.show(ui.ctx(), &st, 0.0, &mut out);
            });
            assert!(out.contains(&Command::KaraokeRetryCurrent), "expected retry in {out:?} for {:?} at {pos:?}", st.karaoke.phase);
        }
    }

    #[test]
    fn cold_open_activating_shows_preparing_instead_of_flashing_offline() {
        let ctx = context();
        let mut sheet = KaraokeSheet::default();
        sheet.open_activating(true);
        sheet.reveal.hold(1.0, 1.0);
        let mut st = state(KaraokePhase::Idle);
        st.karaoke.active = false;
        st.karaoke.cache_entries = 0;
        st.karaoke.peer_name = None;

        // First frame right after open_karaoke() dispatched KaraokeToggle:
        // must show preparing ("cancel" button), NOT the offline card ("mesh" / "retry").
        frame(&ctx, Vec::new(), |ui| {
            let _ = sheet.show(ui.ctx(), &st, 0.0, &mut Vec::new());
        });
        let id = Id::new("phone-karaoke-sheet");
        assert!(ctx.read_response(id.with("cancel")).is_some(), "expected preparing state during cold-open grace");
        assert!(ctx.read_response(id.with("mesh")).is_none(), "offline card must not flash during cold-open grace");

        // Once the runtime reports NeedsPeer, grace clears immediately and shows offline card.
        st.karaoke.phase = KaraokePhase::NeedsPeer;
        frame(&ctx, Vec::new(), |ui| {
            let _ = sheet.show(ui.ctx(), &st, 0.0, &mut Vec::new());
        });
        assert!(ctx.read_response(id.with("mesh")).is_some(), "expected offline card once runtime reports NeedsPeer");
    }
}
