//! Unified Add Device & Quick Connect TV pairing bottom sheet for Mobile
//! (Android & phone preview).
//!
//! Opens from «+ Добавить устройство» in Settings → Устройства и Mesh-сеть or
//! Network Map, featuring a top segmented toggle between:
//! - «ПК / телефон» (Mesh pairing code / invitation join)
//! - «Телевизор» (3+3 tactile digit-tile TV Quick Connect)
//!
//! When scanning a TV's QR code (`nikgob://tv-pair?code=...`), auto-opens
//! directly on the pre-filled «Телевизор» tab for 1-tap approval.

use egui::{Context, Id, Rect, Sense, Stroke, Ui, pos2, vec2};
use nikgob_core::i18n::{Locale, common_in, mesh_in, mobile_in};
use nikgob_md3e::components::paint::{self, Radii};
use nikgob_md3e::components::{BottomSheet, Button, LoadingIndicator, Size, Style, TextField, anim};
use nikgob_md3e::screens::tv_pair_dialog::{
    format_six_digits, pair_entry, pair_feedback, pair_header, take_open_add_device_request, take_open_request,
};
use nikgob_md3e::{Icon, Theme, TypeRole};
use nikgob_view::{Command, MeshPairing, MeshScope, TvPairStatus, ViewState};

use crate::{settings, text};

// BottomSheet supplies a 28 dp handle strip and an 8 dp gap above the body.
// It adds the Android gesture inset separately and caps the sheet above the IME.
const BOTTOM_PAD: f32 = 16.0;
const SHEET_CHROME: f32 = 28.0 + 8.0 + BOTTOM_PAD;

/// Active mode inside the unified Mobile Add Device sheet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AddDeviceTab {
    #[default]
    Device,
    Tv,
}

fn server_badge(ui: &mut Ui, phone: &str, name: &str) {
    let name = name.trim();
    let label = if name.is_empty() { phone.to_owned() } else { format!("{phone} · {name}") };
    let s = Theme::get(ui.ctx()).scheme;
    let width = ui.available_width();
    let g = text::line(ui, label, TypeRole::LabelMedium.emphasized(), s.on_surface, width - 48.0);
    let (row, _) = ui.allocate_exact_size(vec2(width, 34.0), Sense::hover());
    let pill = Rect::from_center_size(row.center(), vec2(g.size().x + 48.0, row.height()));
    paint::container(ui.painter(), pill, Radii::all(17.0), s.surface_container_high, Stroke::NONE);
    let center = pos2(pill.left() + 21.0, pill.center().y);
    Icon::Smartphone.widget(false, s.primary, 18.0).paint_at(ui, Rect::from_center_size(center, vec2(18.0, 18.0)));
    ui.painter().galley(pos2(pill.left() + 36.0, center.y - g.size().y * 0.5), g, s.on_surface);
}

fn info_banner(ui: &mut Ui, fill: egui::Color32, ink: egui::Color32, icon: Icon, body: &str) {
    egui::Frame::NONE.fill(fill).corner_radius(16).inner_margin(egui::Margin::symmetric(14, 10)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.x = 10.0;
        ui.horizontal(|ui| {
            ui.add(icon.widget(true, ink, 22.0));
            ui.label(TypeRole::BodyMedium.style().rich_para(body, ink));
        });
    });
}

fn invite_ticket(ui: &mut Ui, ticket: &str) {
    let s = Theme::get(ui.ctx()).scheme;
    let (pill, _) = ui.allocate_exact_size(vec2(ui.available_width(), 48.0), Sense::hover());
    paint::container(ui.painter(), pill, Radii::all(16.0), s.surface_container_high, Stroke::NONE);
    let inner = pill.shrink2(vec2(16.0, 0.0));
    let icon = Rect::from_center_size(pos2(inner.left() + 11.0, inner.center().y), vec2(22.0, 22.0));
    Icon::Link.widget(true, s.on_surface_variant, 22.0).paint_at(ui, icon);
    let x = icon.right() + 10.0;
    let line = text::line(ui, ticket, TypeRole::BodyMedium.style(), s.on_surface, inner.right() - x);
    ui.painter().galley(pos2(x, inner.center().y - line.size().y * 0.5), line, s.on_surface);
}

/// MD3 Expressive unified Add Device bottom sheet on phones (Device Mesh & TV Quick Connect).
#[derive(Default)]
pub struct TvPairSheet {
    open: bool,
    tab: AddDeviceTab,
    ticket: String,
    join_sent: bool,
    code: String,
    remote: bool,
    focus: bool,
    seen_pending_seq: u64,
    copied_at: Option<f64>,
    body_h: f32,
}

impl TvPairSheet {
    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn close(&mut self, out: &mut Vec<Command>) {
        if self.open {
            self.open = false;
            self.join_sent = false;
            self.copied_at = None;
            out.push(Command::ClearTvPair);
        }
    }

    /// Renders the sheet and returns text to copy to the OS clipboard when the
    /// user taps Copy on a mesh invite ticket (plumbed through
    /// `FrameOut::copy_text` so Android copies via `NativeBridge`).
    pub fn show(&mut self, ctx: &Context, state: &ViewState, out: &mut Vec<Command>) -> Option<String> {
        if take_open_add_device_request(ctx) {
            self.open = true;
            self.tab = AddDeviceTab::Device;
            self.join_sent = false;
            self.code.clear();
            self.remote = false;
            self.focus = false;
            self.copied_at = None;
            self.body_h = 0.0;
            out.push(Command::ClearTvPair);
        }
        if take_open_request(ctx) {
            self.open = true;
            self.tab = AddDeviceTab::Tv;
            self.join_sent = false;
            self.code.clear();
            self.remote = false;
            self.focus = true;
            self.copied_at = None;
            self.body_h = 0.0;
            out.push(Command::ClearTvPair);
        }
        if let Some(code) = state.pending_tv_pair_code.as_deref()
            && state.tv_pair.pending_seq != self.seen_pending_seq
        {
            self.seen_pending_seq = state.tv_pair.pending_seq;
            let (_, display) = format_six_digits(code);
            self.code = display;
            self.tab = AddDeviceTab::Tv;
            self.open = true;
            self.focus = false;
            self.copied_at = None;
            self.body_h = 0.0;
        }
        if self.open && self.tab == AddDeviceTab::Device && self.join_sent && matches!(state.mesh.pairing, MeshPairing::Done { .. }) {
            self.open = false;
            self.join_sent = false;
            self.copied_at = None;
            out.push(Command::MeshClearPairing);
            return None;
        }

        let id = Id::new("phone-tv-pair-sheet");
        let now = anim::now(ctx);
        let loc = state.prefs.resolved_locale();
        let m = mesh_in(loc);
        let c = common_in(loc);
        let mob = mobile_in(loc);
        let status = &state.tv_pair.status;
        let working = matches!(status, TvPairStatus::Working);
        let mesh_working = state.mesh.pairing == MeshPairing::Working;
        let done = matches!(status, TvPairStatus::Done { .. });
        let mut open = self.open;
        let mut submit = false;
        let mut close_now = false;
        let mut reset_other = false;
        let mut copy_text: Option<String> = None;

        // Measure the actual wrapped content on the first (hidden) spring frame.
        // On changes of tab, status, or width, relayout before presenting the new height.
        let sheet_h = if self.body_h > 0.0 { self.body_h + SHEET_CHROME } else { ctx.content_rect().height() };
        BottomSheet::with_id(id).height(sheet_h).max_width(520.0).header_height(92.0).padding(20.0, BOTTOM_PAD).show(
            ctx,
            &mut open,
            |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                let width = ui.available_width();
                let (tabs_rect, _) = ui.allocate_exact_size(vec2(width, 44.0), Sense::hover());
                let tabs = [m.add_tab_device, m.kind_tv];
                let selected_tab = usize::from(self.tab == AddDeviceTab::Tv);
                if let Some(picked) = settings::segmented_bar(ui, "phone-add-device-tab", tabs_rect, &tabs, selected_tab)
                    && !working
                    && !mesh_working
                {
                    self.tab = if picked == 0 { AddDeviceTab::Device } else { AddDeviceTab::Tv };
                    if self.tab == AddDeviceTab::Tv {
                        self.focus = self.code.is_empty();
                    }
                }
                ui.add_space(12.0);

                match self.tab {
                    AddDeviceTab::Device => {
                        let s = Theme::get(ui.ctx()).scheme;
                        let mesh = &state.mesh;
                        ui.vertical_centered(|ui| {
                            let (badge, _) = ui.allocate_exact_size(vec2(52.0, 52.0), Sense::hover());
                            paint::container(ui.painter(), badge, Radii([18.0, 18.0, 10.0, 18.0]), s.primary_container, Stroke::NONE);
                            Icon::Sync
                                .widget(false, s.on_primary_container, 28.0)
                                .paint_at(ui, Rect::from_center_size(badge.center(), vec2(28.0, 28.0)));
                            ui.add_space(8.0);
                            ui.label(TypeRole::HeadlineSmall.emphasized().rich_para(m.add_device, s.on_surface));
                        });
                        ui.add_space(16.0);

                        if !mesh.enabled {
                            info_banner(ui, s.surface_container_high, s.on_surface_variant, Icon::Sync, m.mesh_off);
                            ui.add_space(16.0);
                            if ui
                                .add(
                                    Button::new(m.turn_on)
                                        .size(Size::M)
                                        .min_width(width)
                                        .emphasized(true)
                                        .id_salt("phone-add-mesh-enable"),
                                )
                                .clicked()
                            {
                                out.push(Command::MeshSetEnabled(true));
                            }
                            ui.add_space(8.0);
                            close_now = ui
                                .add(Button::new(c.cancel).style(Style::Text).min_width(width).id_salt("phone-add-cancel"))
                                .clicked();
                        } else if !mesh.paired {
                            if let Some(code) = &mesh.code {
                                let (_, spaced) = format_six_digits(code);
                                let g = text::centred(ui, spaced, TypeRole::DisplaySmall.style(), s.primary, width - 24.0, 1);
                                let (r, _) = ui.allocate_exact_size(vec2(width, g.size().y + 24.0), Sense::hover());
                                paint::container(ui.painter(), r, Radii::all(20.0), s.surface_container_high, Stroke::NONE);
                                ui.painter().galley(pos2(r.center().x, r.top() + 12.0), g, s.primary);
                                ui.add_space(12.0);
                            }
                            match &mesh.pairing {
                                MeshPairing::Working => {
                                    let (r, _) = ui.allocate_exact_size(vec2(width, 56.0), Sense::hover());
                                    crate::parts::put(ui, Rect::from_center_size(r.center(), vec2(32.0, 32.0)), LoadingIndicator::new().size(32.0));
                                }
                                MeshPairing::Failed(why) => {
                                    info_banner(ui, s.error_container, s.on_error_container, Icon::Error, &why.text_in(loc));
                                    ui.add_space(12.0);
                                }
                                _ => {}
                            }
                            if !mesh_working {
                                TextField::new(&mut self.ticket, mob.invitation)
                                    .filled()
                                    .leading_icon(Icon::Link)
                                    .width(width)
                                    .id_salt("phone-add-ticket")
                                    .show(ui);
                                let ticket = settings::ticket_of(&self.ticket);
                                ui.add_space(16.0);
                                if ui
                                    .add(
                                        Button::new(mob.connect)
                                            .icon(Icon::Link)
                                            .size(Size::M)
                                            .min_width(width)
                                            .emphasized(true)
                                            .enabled(ticket.is_some())
                                            .id_salt("phone-add-join"),
                                    )
                                    .clicked()
                                    && let Some(t) = ticket
                                {
                                    out.push(Command::MeshJoin { ticket: t });
                                    self.ticket.clear();
                                    self.join_sent = true;
                                }
                            }
                            ui.add_space(8.0);
                            close_now = ui
                                .add(Button::new(c.cancel).style(Style::Text).min_width(width).id_salt("phone-add-cancel"))
                                .clicked();
                        } else if !mesh.ring_holder {
                            info_banner(ui, s.surface_container_high, s.on_surface_variant, Icon::Info, m.only_holder_adds);
                            ui.add_space(16.0);
                            close_now = ui
                                .add(Button::new(m.tv_pair_done).style(Style::Text).min_width(width).id_salt("phone-add-done"))
                                .clicked();
                        } else {
                            if let Some(inv) = &mesh.invite {
                                invite_ticket(ui, &inv.ticket);
                                ui.add_space(16.0);
                                let copied = self.copied_at.is_some_and(|at| now - at < 2.5);
                                if copied {
                                    ctx.request_repaint_after(std::time::Duration::from_millis(250));
                                }
                                let copy_label = if copied {
                                    match loc {
                                        Locale::Ru => "Скопировано",
                                        Locale::En => "Copied",
                                    }
                                } else {
                                    c.copy
                                };
                                let copy_icon = if copied { Icon::Check } else { Icon::ContentCopy };
                                if ui
                                    .add(
                                        Button::new(copy_label)
                                            .icon(copy_icon)
                                            .size(Size::M)
                                            .min_width(width)
                                            .emphasized(true)
                                            .id_salt("phone-add-copy-invite"),
                                    )
                                    .clicked()
                                {
                                    copy_text = Some(inv.ticket.clone());
                                    self.copied_at = Some(now);
                                }
                            } else {
                                self.copied_at = None;
                                if ui
                                    .add(
                                        Button::new(mob.invitation)
                                            .icon(Icon::Add)
                                            .size(Size::M)
                                            .min_width(width)
                                            .emphasized(true)
                                            .enabled(mesh.can_pair())
                                            .id_salt("phone-add-create-invite"),
                                    )
                                    .clicked()
                                {
                                    out.push(Command::MeshCreateInvite { scope: MeshScope::Owner });
                                }
                            }
                            ui.add_space(8.0);
                            close_now = ui
                                .add(Button::new(m.tv_pair_done).style(Style::Text).min_width(width).id_salt("phone-add-done"))
                                .clicked();
                        }
                    }
                    AddDeviceTab::Tv => {
                        pair_header(ui, m, done);
                        let mut ready = false;
                        if !done {
                            let focus = if ui.is_enabled() { std::mem::take(&mut self.focus) } else { false };
                            (ready, submit) = pair_entry(ui, &mut self.code, m.tv_pair_code_label, focus, working);
                            self.remote = false;
                            ui.add_space(12.0);
                            server_badge(ui, mob.this_phone, &state.mesh.this.name);
                        }
                        pair_feedback(ui, m, status);
                        // While pairing, the same-size progress pill occupies the CTA slot.
                        let primary = if done { m.tv_pair_done } else { m.connect_tv };
                        let secondary = if done { m.tv_pair_other_code } else { c.cancel };
                        let primary_clicked = if working {
                            false
                        } else {
                            ui.add_space(16.0);
                            ui.add(
                                Button::new(primary)
                                    .size(Size::M)
                                    .min_width(width)
                                    .emphasized(true)
                                    .enabled(done || ready)
                                    .id_salt(if done { "phone-tv-done" } else { "phone-tv-submit" }),
                            )
                            .clicked()
                        };
                        ui.add_space(8.0);
                        let secondary_clicked = ui
                            .add(Button::new(secondary).style(Style::Text).min_width(width).id_salt(if done {
                                "phone-tv-other"
                            } else {
                                "phone-tv-cancel"
                            }))
                            .clicked();
                        if done {
                            close_now = primary_clicked;
                            reset_other = secondary_clicked;
                        } else {
                            submit |= ready && primary_clicked;
                            close_now = secondary_clicked;
                        }
                    }
                }
                // Size::S paints 40 dp but its hit target extends 4 dp below it.
                let measured = (ui.min_rect().height() + 4.0).ceil();
                if self.open && (self.body_h - measured).abs() >= 1.0 {
                    self.body_h = measured;
                    ctx.request_discard("Fit add-device sheet to its content");
                }
            },
        );

        if submit {
            let (digits, _) = format_six_digits(&self.code);
            if digits.len() == 6 {
                out.push(Command::ApproveTvPair {
                    code: digits,
                    remote: self.remote,
                    target_host: None,
                });
            }
        } else if reset_other {
            self.code.clear();
            self.focus = true;
            out.push(Command::ClearTvPair);
        } else if close_now || (self.open && !open) {
            self.open = false;
            self.join_sent = false;
            self.copied_at = None;
            out.push(Command::ClearTvPair);
        }
        copy_text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phone_sheet_fits_all_pairing_states_with_a_gesture_inset() {
        use nikgob_core::i18n::LangPref;

        for language in [LangPref::Ru, LangPref::En] {
            let ctx = Context::default();
            let mut fonts = egui::FontDefinitions::default();
            nikgob_md3e::typography::install_fonts(&mut fonts);
            ctx.set_fonts(fonts);
            nikgob_md3e::icons::install(&ctx);
            Theme::default().install(&ctx);
            nikgob_md3e::components::sheet::set_bottom_inset(&ctx, 32.0);
            let mut sheet = TvPairSheet { open: true, tab: AddDeviceTab::Tv, ..Default::default() };
            let mut state = ViewState::default();
            state.prefs.language = language;
            state.mesh.this.name = "Pixel".into();
            let loc = state.prefs.resolved_locale();
            let m = mesh_in(loc);
            let mut time = 0.0;
            let mut out = Vec::new();
            let mut frame = |sheet: &mut TvPairSheet, state: &ViewState| {
                time += 1.0;
                let input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(390.0, 844.0))),
                    time: Some(time),
                    ..Default::default()
                };
                let mut rendered = ctx.run_ui(input, |ui| {
                    let _ = sheet.show(ui.ctx(), state, &mut out);
                });
                rendered.textures_delta.clear();
                rendered
            };
            frame(&mut sheet, &state);
            for (i, status) in [
                TvPairStatus::Idle,
                TvPairStatus::Idle,
                TvPairStatus::Working,
                TvPairStatus::Error(m.tv_pair_err_guest_only.into()),
                TvPairStatus::Done { device: "LG OLED".into() },
            ]
            .into_iter()
            .enumerate()
            {
                if i == 1 {
                    state.tv_pair.pending_seq = 1;
                    state.pending_tv_pair_code = Some("482917".into());
                }
                state.tv_pair.status = status;
                let rendered = frame(&mut sheet, &state);
                assert!(sheet.body_h > 0.0 && sheet.body_h + SHEET_CHROME + 32.0 <= 844.0 - 24.0);
                let texts: Vec<_> = rendered
                    .shapes
                    .iter()
                    .filter_map(|s| {
                        let egui::Shape::Text(t) = &s.shape else { return None };
                        let bounds = t.galley.rect.translate(t.pos.to_vec2());
                        assert!(
                            s.clip_rect.expand(1.0).contains_rect(bounds),
                            "{}: {bounds:?} outside {:?}",
                            t.galley.text(),
                            s.clip_rect
                        );
                        Some(t.galley.text())
                    })
                    .collect();
                if let TvPairStatus::Done { device } = &state.tv_pair.status {
                    assert!(texts.contains(&m.add_tab_device) && texts.contains(&m.kind_tv));
                    assert!(texts.contains(&device.as_str()) && texts.contains(&m.tv_pair_other_code));
                    assert!(texts.contains(&m.tv_pair_done));
                } else {
                    assert!(texts.contains(&m.add_tab_device) && texts.contains(&m.kind_tv));
                    assert!(texts.contains(&common_in(loc).cancel));
                    assert!(!texts.contains(&m.tv_pair_mode_remote_phone));
                    assert!(texts.contains(&m.tv_pair_guest_note));
                    assert!(texts.contains(&format!("{} · Pixel", mobile_in(loc).this_phone).as_str()));
                    if i != 0 {
                        let tiles: String = texts.iter().copied().filter(|t| t.len() == 1).collect();
                        assert_eq!(tiles, "482917");
                    }
                    match &state.tv_pair.status {
                        TvPairStatus::Working => assert!(texts.contains(&m.tv_pair_connecting)),
                        TvPairStatus::Error(err) => assert!(texts.contains(&err.as_str())),
                        _ => assert_eq!(texts.iter().filter(|&&t| t == m.connect_tv).count(), 2),
                    }
                }
            }
            assert!(out.is_empty());
        }
    }

    #[test]
    fn pending_deep_link_code_opens_mobile_tv_pair_sheet() {
        let ctx = Context::default();
        let mut fonts = egui::FontDefinitions::default();
        nikgob_md3e::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        nikgob_md3e::icons::install(&ctx);
        Theme::default().install(&ctx);

        let mut sheet = TvPairSheet::default();
        let mut state = ViewState::default();
        state.tv_pair.pending_seq = 1;
        state.pending_tv_pair_code = Some("482917".into());
        let mut out = Vec::new();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(390.0, 844.0))),
            time: Some(0.1),
            ..Default::default()
        };
        let mut done = ctx.run_ui(input, |ui| {
            let _ = sheet.show(ui.ctx(), &state, &mut out);
        });
        done.textures_delta.clear();
        assert!(sheet.is_open());
        assert_eq!(sheet.tab, AddDeviceTab::Tv);
        assert_eq!(sheet.code, "482 917");
        assert!(out.is_empty());
    }

    #[test]
    fn add_device_request_opens_device_tab_and_switches_to_tv_pairing() {
        let ctx = Context::default();
        let mut fonts = egui::FontDefinitions::default();
        nikgob_md3e::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        nikgob_md3e::icons::install(&ctx);
        Theme::default().install(&ctx);

        let mut sheet = TvPairSheet::default();
        let mut state = ViewState::default();
        state.mesh.enabled = true;
        state.mesh.paired = false;
        state.mesh.code = Some("042917".into());
        let loc = state.prefs.resolved_locale();
        let m = mesh_in(loc);
        let mut time = 0.0;
        let mut out = Vec::new();
        let mut step = |events: Vec<egui::Event>, sheet: &mut TvPairSheet, out: &mut Vec<Command>| {
            time += 0.25;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(390.0, 844.0))),
                time: Some(time),
                events,
                ..Default::default()
            };
            let mut done = ctx.run_ui(input, |ui| {
                let _ = sheet.show(ui.ctx(), &state, out);
            });
            done.textures_delta.clear();
            done.shapes
        };

        nikgob_md3e::screens::tv_pair_dialog::request_open_add_device(&ctx);
        step(vec![], &mut sheet, &mut out);
        assert!(sheet.is_open());
        assert_eq!(sheet.tab, AddDeviceTab::Device);

        // Settle sheet open and locate the «Телевизор» segment in the top bar.
        let mut tv_pos = None;
        let mut saw_code = false;
        for _ in 0..8 {
            let shapes = step(vec![], &mut sheet, &mut out);
            for s in &shapes {
                if let egui::Shape::Text(txt) = &s.shape {
                    if txt.galley.text() == "042 917" {
                        saw_code = true;
                    }
                    if txt.galley.text() == m.kind_tv {
                        tv_pos = Some(txt.galley.rect.translate(txt.pos.to_vec2()).center());
                    }
                }
            }
        }
        assert!(saw_code, "Device tab should display this phone's pairing code");
        let pos = tv_pos.expect("TV segment button in mobile Add Device sheet");
        let click = |p: egui::Pos2, pressed: bool| egui::Event::PointerButton {
            pos: p,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        step(vec![egui::Event::PointerMoved(pos)], &mut sheet, &mut out);
        step(vec![click(pos, true)], &mut sheet, &mut out);
        step(vec![click(pos, false)], &mut sheet, &mut out);
        let shapes = step(vec![], &mut sheet, &mut out);
        assert_eq!(sheet.tab, AddDeviceTab::Tv);
        assert!(
            shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(txt) if txt.galley.text() == m.connect_tv)),
            "switching to TV tab renders TV Quick Connect UI"
        );

        out.clear();
        sheet.close(&mut out);
        assert!(!sheet.is_open());
        assert_eq!(out, vec![Command::ClearTvPair]);
    }

    #[test]
    fn copy_invite_returns_ticket_for_platform_clipboard_instead_of_egui_noop() {
        let ctx = Context::default();
        let mut fonts = egui::FontDefinitions::default();
        nikgob_md3e::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        nikgob_md3e::icons::install(&ctx);
        Theme::default().install(&ctx);

        let mut sheet = TvPairSheet { open: true, tab: AddDeviceTab::Device, ..Default::default() };
        let mut state = ViewState::default();
        state.prefs.language = nikgob_view::LangPref::En;
        state.mesh.enabled = true;
        state.mesh.paired = true;
        state.mesh.ring_holder = true;
        let ticket = "nkm1ybndrfg8ejkmcpqxot1uwisza345h769ybnd";
        state.mesh.invite = Some(nikgob_view::MeshInvite {
            ticket: ticket.into(),
            expires_ms: 300_000,
            scope: MeshScope::Owner,
        });

        let mut time = 0.0;
        let mut out = Vec::new();
        let mut step = |events: Vec<egui::Event>, sheet: &mut TvPairSheet| {
            time += 0.25;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(360.0, 844.0))),
                time: Some(time),
                events,
                ..Default::default()
            };
            let mut copied = None;
            let mut done = ctx.run_ui(input, |ui| {
                copied = sheet.show(ui.ctx(), &state, &mut out);
            });
            done.textures_delta.clear();
            (copied, done.shapes, done.platform_output.commands)
        };

        let mut copy_pos = None;
        let mut ticket_rect = None;
        for _ in 0..8 {
            let (_, shapes, _) = step(vec![], &mut sheet);
            for s in &shapes {
                if let egui::Shape::Text(txt) = &s.shape {
                    let rect = txt.galley.rect.translate(txt.pos.to_vec2());
                    if txt.galley.text() == "Copy" {
                        copy_pos = Some(rect.center());
                    } else if txt.galley.text() == ticket {
                        assert!(txt.galley.elided);
                        assert_eq!(txt.galley.rows.len(), 1);
                        assert!(txt.galley.rows[0].row.text().ends_with('…'));
                        ticket_rect = Some(rect);
                    }
                }
            }
        }
        let rect = ticket_rect.expect("invite preview");
        assert!(rect.left() >= 20.0 + 16.0 + 22.0 + 10.0 - 1.0);
        assert!(rect.right() <= 360.0 - 20.0 - 16.0 + 1.0);
        let pos = copy_pos.expect("Copy button in Add Device invite view");
        assert!(pos.y > rect.bottom() + 16.0);
        let click = |p: egui::Pos2, pressed: bool| egui::Event::PointerButton {
            pos: p,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        step(vec![egui::Event::PointerMoved(pos)], &mut sheet);
        step(vec![click(pos, true)], &mut sheet);
        let (copied, _, cmds) = step(vec![click(pos, false)], &mut sheet);
        assert_eq!(copied.as_deref(), Some(ticket));
        assert!(
            !cmds.iter().any(|c| matches!(c, egui::OutputCommand::CopyText(_))),
            "copying must route via FrameOut::copy_text rather than egui::Context::copy_text"
        );
    }
}
