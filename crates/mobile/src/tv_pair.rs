//! Quick Connect TV pairing bottom sheet for Mobile (Android & phone preview).
//!
//! Opens from Settings → Устройства и Mesh-сеть, from Network Map, or
//! automatically when scanning the TV's QR code (`nikgob://tv-pair?code=...`).

use egui::{Context, Id, Rect, Sense, Stroke, Ui, pos2, vec2};
use nikgob_core::i18n::{common_in, mesh_in, mobile_in};
use nikgob_md3e::components::paint::{self, Radii};
use nikgob_md3e::components::{BottomSheet, Button, Size, Style};
use nikgob_md3e::screens::tv_pair_dialog::{
    format_six_digits, pair_entry, pair_feedback, pair_header, take_open_request,
};
use nikgob_md3e::{Icon, Theme, TypeRole};
use nikgob_view::{Command, TvPairStatus, ViewState};

use crate::{settings, text};

// BottomSheet supplies a 28 dp handle strip and an 8 dp gap above the body.
// It adds the Android gesture inset separately and caps the sheet above the IME.
const BOTTOM_PAD: f32 = 16.0;
const SHEET_CHROME: f32 = 28.0 + 8.0 + BOTTOM_PAD;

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

/// MD3 Expressive bottom sheet for Quick Connect TV pairing on phones.
#[derive(Default)]
pub struct TvPairSheet {
    open: bool,
    code: String,
    remote: bool,
    focus: bool,
    seen_pending_seq: u64,
    body_h: f32,
}

impl TvPairSheet {
    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn close(&mut self, out: &mut Vec<Command>) {
        if self.open {
            self.open = false;
            out.push(Command::ClearTvPair);
        }
    }

    pub fn show(&mut self, ctx: &Context, state: &ViewState, out: &mut Vec<Command>) {
        if take_open_request(ctx) {
            self.open = true;
            self.code.clear();
            self.remote = false;
            self.focus = true;
            out.push(Command::ClearTvPair);
        }
        if let Some(code) = state.pending_tv_pair_code.as_deref()
            && state.tv_pair.pending_seq != self.seen_pending_seq
        {
            self.seen_pending_seq = state.tv_pair.pending_seq;
            let (_, display) = format_six_digits(code);
            self.code = display;
            self.open = true;
            self.focus = false;
        }

        let id = Id::new("phone-tv-pair-sheet");
        let loc = state.prefs.resolved_locale();
        let m = mesh_in(loc);
        let status = &state.tv_pair.status;
        let working = matches!(status, TvPairStatus::Working);
        let done = matches!(status, TvPairStatus::Done { .. });
        let mut open = self.open;
        let mut submit = false;
        let mut close_now = false;
        let mut reset_other = false;

        // Measure the actual wrapped content on the first (hidden) spring frame.
        // On changes of status or width, relayout before presenting the new height.
        let sheet_h = if self.body_h > 0.0 { self.body_h + SHEET_CHROME } else { ctx.content_rect().height() };
        BottomSheet::with_id(id).height(sheet_h).max_width(520.0).header_height(92.0).padding(20.0, BOTTOM_PAD).show(
            ctx,
            &mut open,
            |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                let width = ui.available_width();
                pair_header(ui, m, done);
                let mut ready = false;
                if !done {
                    (ready, submit) =
                        pair_entry(ui, &mut self.code, m.tv_pair_code_label, std::mem::take(&mut self.focus), working);
                    ui.add_space(12.0);
                    server_badge(ui, mobile_in(loc).this_phone, &state.mesh.this.name);
                    ui.add_space(12.0);
                    let (rect, _) = ui.allocate_exact_size(vec2(width, 48.0), Sense::hover());
                    let modes = [m.tv_pair_mode_tv, m.tv_pair_mode_remote_phone];
                    if let Some(picked) =
                        settings::segmented_bar(ui, "phone-tv-mode", rect, &modes, usize::from(self.remote))
                        && !working
                    {
                        self.remote = picked == 1;
                    }
                }
                pair_feedback(ui, m, status);
                // While pairing, the same-size progress pill occupies the CTA slot.
                let primary = if done { m.tv_pair_done } else { m.connect_tv };
                let secondary = if done { m.tv_pair_other_code } else { common_in(loc).cancel };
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
                // Size::S paints 40 dp but its hit target extends 4 dp below it.
                let measured = (ui.min_rect().height() + 4.0).ceil();
                if self.open && (self.body_h - measured).abs() >= 1.0 {
                    self.body_h = measured;
                    ctx.request_discard("Fit TV pairing sheet to its content");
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
            out.push(Command::ClearTvPair);
        }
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
            let mut sheet = TvPairSheet { open: true, ..Default::default() };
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
                let mut rendered = ctx.run_ui(input, |ui| sheet.show(ui.ctx(), state, &mut out));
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
                    assert!(texts.contains(&device.as_str()) && texts.contains(&m.tv_pair_other_code));
                    assert!(texts.contains(&m.tv_pair_done));
                } else {
                    assert!(texts.contains(&common_in(loc).cancel));
                    assert!(texts.contains(&m.tv_pair_mode_remote_phone));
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
        let mut done = ctx.run_ui(input, |ui| sheet.show(ui.ctx(), &state, &mut out));
        done.textures_delta.clear();
        assert!(sheet.is_open());
        assert_eq!(sheet.code, "482 917");
        assert!(out.is_empty());
    }
}
