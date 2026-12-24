//! Quick Connect TV pairing UI for Desktop MD3E (embedded inside the unified
//! «Добавить устройство» modal and shared with the Mobile bottom sheet).
//!
//! Opened from the TV link in «Добавить устройство», or
//! automatically when a `nikgob://tv-pair?code=...` / `https://music.nikgob.com/tv?code=...`
//! deep link arrives.

use egui::{
    Align, Color32, Context, Id, Key, Layout, Rect, Sense, Stroke, Ui, UiBuilder, pos2, vec2,
};
use nikgob_core::i18n::{MeshStrings, common_in, mesh_in};
use nikgob_view::{Command, TvPairStatus, ViewState};

use crate::{
    Icon, Theme, TypeRole,
    components::{
        Button, Dialog, IconButton, LoadingIndicator, Size, Style, anim, paint, paint::Radii,
        text_plain,
    },
};

fn open_request_key() -> Id {
    Id::new("md3e-tv-pair-open-request")
}

fn add_device_request_key() -> Id {
    Id::new("md3e-add-device-open-request")
}

/// Requests the Quick Connect TV pairing UI to open directly in the TV view.
pub fn request_open(ctx: &Context) {
    ctx.data_mut(|d| d.insert_temp(open_request_key(), true));
}

/// Consumes a pending open request from [`request_open`].
pub fn take_open_request(ctx: &Context) -> bool {
    ctx.data_mut(|d| d.remove_temp::<bool>(open_request_key())).unwrap_or(false)
}

/// Requests the unified Mobile Add Device sheet to open in its main view.
pub fn request_open_add_device(ctx: &Context) {
    ctx.data_mut(|d| d.insert_temp(add_device_request_key(), true));
}

/// Consumes a pending open request from [`request_open_add_device`].
pub fn take_open_add_device_request(ctx: &Context) -> bool {
    ctx.data_mut(|d| d.remove_temp::<bool>(add_device_request_key())).unwrap_or(false)
}

/// Formats up to 6 ASCII digits from `raw` as `"123 456"` for crisp display.
pub fn format_six_digits(raw: &str) -> (String, String) {
    let digits: String = raw.chars().filter(char::is_ascii_digit).take(6).collect();
    let display = if digits.len() > 3 {
        format!("{} {}", &digits[..3], &digits[3..])
    } else {
        digits.clone()
    };
    (digits, display)
}

/// The same header is used above both the desktop form and the phone sheet.
pub fn pair_header(ui: &mut Ui, m: &MeshStrings, done: bool) {
    let s = Theme::get(ui.ctx()).scheme;
    ui.vertical_centered(|ui| {
        let (badge, _) = ui.allocate_exact_size(vec2(52.0, 52.0), Sense::hover());
        paint::container(ui.painter(), badge, Radii([18.0, 18.0, 10.0, 18.0]), s.primary_container, Stroke::NONE);
        Icon::Tv
            .widget(false, s.on_primary_container, 28.0)
            .paint_at(ui, Rect::from_center_size(badge.center(), vec2(28.0, 28.0)));
        ui.add_space(8.0);
        ui.label(TypeRole::HeadlineSmall.emphasized().rich_para(m.connect_tv, s.on_surface));
        if !done {
            ui.add_space(4.0);
            ui.label(TypeRole::BodyMedium.style().rich_para(m.tv_pair_subtitle, s.on_surface_variant));
        }
    });
    ui.add_space(16.0);
}

// The visible caret always follows the last tile. Keep a real selection
// for select-all and paste, but never leave a hidden insertion point mid-code.
fn format_edit(ctx: &Context, id: Id, code: &mut String) -> String {
    let (digits, formatted) = format_six_digits(code);
    if let Some(mut state) = egui::TextEdit::load_state(ctx, id)
        && let Some(mut range) = state.cursor.char_range()
    {
        if range.is_empty() && range.primary.index.0 != formatted.len() {
            state.cursor.set_char_range(None);
            state.store(ctx, id);
        } else if formatted != *code {
            for cursor in [&mut range.primary, &mut range.secondary] {
                let n = code.chars().take(cursor.index.0).filter(char::is_ascii_digit).count().min(6);
                *cursor = egui::text::CCursor::new(n + usize::from(n > 3));
            }
            state.cursor.set_char_range(Some(range));
            state.store(ctx, id);
        }
    }
    if formatted != *code {
        *code = formatted;
        ctx.request_repaint();
    }
    digits
}

const SHAKE_S: f64 = 0.42;

fn shake_offset(elapsed: f64) -> f32 {
    if !(0.0..SHAKE_S).contains(&elapsed) {
        return 0.0;
    }
    let k = (elapsed / SHAKE_S) as f32;
    8.0 * (-3.2 * k).exp() * (k * 3.5 * std::f32::consts::TAU).sin()
}

// A failed status can persist while the user corrects the code. Only a
// fresh failure should restore the error outline and start a new shake.
fn pair_error(ctx: &Context, id: Id, now: f64, error: bool, edited: bool) -> (bool, Option<f64>) {
    ctx.data_mut(|d| {
        let (was_error, shake_at, cleared_on_edit) =
            d.get_temp_mut_or_default::<(bool, Option<f64>, bool)>(id.with("pair-err-anim"));
        if error && !*was_error {
            *shake_at = Some(now);
            *cleared_on_edit = false;
        }
        *was_error = error;
        if edited {
            *cleared_on_edit = true;
        }
        let show_error = error && !*cleared_on_edit;
        if !show_error || shake_at.is_some_and(|at| now - at >= SHAKE_S) {
            *shake_at = None;
        }
        (show_error, *shake_at)
    })
}

fn caret_visible(ctx: &Context, id: Id, now: f64, reset: bool) -> bool {
    let start = ctx.data_mut(|d| {
        let start = d.get_temp_mut_or_insert_with(id.with("pair-caret"), || now);
        if reset {
            *start = now;
        }
        *start
    });
    let phase = (now - start).rem_euclid(1.0);
    let visible = phase < 0.5;
    let next = if visible { 0.5 } else { 1.0 };
    ctx.request_repaint_after_secs((next - phase) as f32);
    visible
}

/// A single six-digit editor. Returns (ready, submitted).
pub fn pair_entry(
    ui: &mut Ui,
    code: &mut String,
    label: &str,
    focus: bool,
    working: bool,
    error: bool,
) -> (bool, bool) {
    let id = ui.make_persistent_id("tv-pair-code-input");
    pair_entry_with_id(ui, id, code, label, focus, working, error)
}

/// Use a distinct id for each code entry sharing the same UI.
pub fn pair_entry_with_id(
    ui: &mut Ui,
    id: Id,
    code: &mut String,
    label: &str,
    focus: bool,
    working: bool,
    error: bool,
) -> (bool, bool) {
    const GAP: f32 = 6.0;
    const CLEAR: f32 = Size::Xs.height();
    // Reserve both sides even when empty. The button's 48 dp hit target
    // extends 8 dp beyond its 32 dp circle, right up to the last tile.
    const SIDE: f32 = CLEAR + 8.0;

    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let (max_w, height, group_extra) = if crate::is_phone(ui.ctx()) {
        (42.0, 52.0, 10.0)
    } else {
        (48.0, 58.0, 14.0)
    };
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    let gaps = 5.0 * GAP + group_extra;
    let tile_w = ((row.width() - 2.0 * SIDE - gaps) / 6.0).clamp(1.0, max_w);
    let strip = Rect::from_center_size(row.center(), vec2(6.0 * tile_w + gaps, height));

    // Justify the native editor over the full height of every tile, including
    // the gaps. It owns keyboard focus, selection, clipboard and mobile IME.
    let edit_id = id.with("edit");
    let mut child = ui.new_child(
        UiBuilder::new()
            .max_rect(strip)
            .layout(Layout::left_to_right(Align::Center).with_cross_justify(true)),
    );
    child.shrink_clip_rect(strip);
    child.set_opacity(0.0);
    child.visuals_mut().text_cursor.stroke = Stroke::NONE;
    child.visuals_mut().text_cursor.blink = false;
    child.visuals_mut().selection.bg_fill = Color32::TRANSPARENT;
    child.visuals_mut().selection.stroke = Stroke::NONE;
    let mut edit = egui::TextEdit::singleline(code)
        .id(edit_id)
        .frame(egui::Frame::NONE)
        .margin(egui::Margin::ZERO)
        .text_color(Color32::TRANSPARENT)
        .interactive(!working)
        .desired_width(strip.width())
        .vertical_align(Align::Center)
        .show(&mut child);
    let response = edit.response.response;
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::WidgetType::TextEdit,
            response.enabled() && !working,
            label,
        )
    });
    let mut digits = format_edit(ui.ctx(), edit_id, code);
    let mut cleared = false;
    if !digits.is_empty() && !working {
        let center = strip.right_center() + vec2(SIDE - CLEAR * 0.5, 0.0);
        let circle = Radii::all(CLEAR * 0.5);
        let clear = IconButton::new(Icon::Close)
            .size(Size::Xs)
            .style(Style::Standard)
            .radii(circle, circle)
            .id_salt(id.with("clear"));
        cleared = ui
            .place(Rect::from_center_size(center, vec2(CLEAR, CLEAR)), clear)
            .clicked();
        if cleared {
            code.clear();
            digits.clear();
        }
    }
    if working && response.has_focus() {
        response.surrender_focus();
    } else if !working && response.enabled() && (focus || response.clicked() || cleared) {
        // A tap anywhere resumes at the next tile, even over the first
        // character of the transparent text.
        edit.state.cursor.set_char_range(None);
        edit.state.store(ui.ctx(), edit_id);
        response.request_focus();
    }

    let edited = response.changed() || cleared;
    let now = anim::now(ui.ctx());
    let (show_error, shake_at) = pair_error(ui.ctx(), id, now, error, edited);
    // Keep the tap targets stationary during the brief shake.
    let shake_x = if !theme.reduced_motion
        && let Some(at) = shake_at
    {
        ui.ctx().request_repaint();
        shake_offset(now - at)
    } else {
        0.0
    };
    let has_focus = response.has_focus();
    for i in 0..6 {
        let x = strip.left()
            + shake_x
            + i as f32 * (tile_w + GAP)
            + if i >= 3 { group_extra } else { 0.0 };
        let tile = Rect::from_min_size(pos2(x, strip.top()), vec2(tile_w, height));
        let digit = digits.as_bytes().get(i);
        let active = !working && has_focus && i == digits.len();
        let fill = if digit.is_some() {
            s.primary_container
        } else {
            s.surface_container
        };
        let fill = anim::color(ui.ctx(), id.with(i), fill, theme.motion.fast_effects);
        let border = if show_error {
            Stroke::new(2.0, s.error)
        } else if active {
            Stroke::new(2.0, s.primary)
        } else if digit.is_none() {
            Stroke::new(1.0, s.outline_variant)
        } else {
            Stroke::NONE
        };
        paint::container(ui.painter(), tile, Radii::all(15.0), fill, border);
        if let Some(&digit) = digit {
            // Centre each figure independently to keep a fixed advance even with fallback fonts.
            let g = text_plain(
                ui.painter(),
                &char::from(digit).to_string(),
                TypeRole::HeadlineMedium.emphasized(),
                s.on_primary_container,
            );
            ui.painter()
                .galley(tile.center() - g.size() * 0.5, g, s.on_primary_container);
        } else if active {
            let reset = edited || response.gained_focus() || response.clicked();
            if theme.reduced_motion || caret_visible(ui.ctx(), id, now, reset) {
                ui.painter().rect_filled(
                    Rect::from_center_size(tile.center(), vec2(2.0, 24.0)),
                    1.0,
                    s.primary,
                );
            }
        } else {
            ui.painter().rect_filled(
                Rect::from_center_size(tile.center(), vec2(10.0, 2.0)),
                1.0,
                s.outline,
            );
        }
    }
    let ready = digits.len() == 6 && !working;
    let submitted = ready && response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
    (ready, submitted)
}

fn privacy_shield(ui: &mut Ui) {
    let s = Theme::get(ui.ctx()).scheme;
    let (r, _) = ui.allocate_exact_size(vec2(24.0, 24.0), Sense::hover());
    let p = |x, y| r.min + vec2(x, y);
    let shield = vec![
        p(12.0, 1.0),
        p(21.0, 4.5),
        p(21.0, 10.0),
        p(20.0, 15.0),
        p(17.0, 20.0),
        p(12.0, 23.0),
        p(7.0, 20.0),
        p(4.0, 15.0),
        p(3.0, 10.0),
        p(3.0, 4.5),
    ];
    ui.painter().add(egui::Shape::convex_polygon(shield, s.secondary, Stroke::NONE));
    Icon::Check.widget(true, s.on_secondary, 16.0).paint_at(ui, r.shrink(4.0));
}

/// Wrap text beside a fixed emblem, allowing errors and device names to grow.
fn banner(ui: &mut Ui, fill: egui::Color32, emblem: impl FnOnce(&mut Ui), body: impl FnOnce(&mut Ui)) {
    egui::Frame::NONE.fill(fill).corner_radius(16).inner_margin(egui::Margin::symmetric(14, 10)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.x = 10.0;
        ui.horizontal(|ui| {
            emblem(ui);
            ui.vertical(body);
        });
    });
}

/// Shared feedback for the guest grant, the live request and its result.
pub fn pair_feedback(ui: &mut Ui, m: &MeshStrings, status: &TvPairStatus) {
    let s = Theme::get(ui.ctx()).scheme;
    if let TvPairStatus::Done { device } = status {
        banner(
            ui,
            s.primary_container,
            |ui| {
                let (r, _) = ui.allocate_exact_size(vec2(40.0, 40.0), Sense::hover());
                ui.painter().circle_filled(r.center(), 20.0, s.primary);
                Icon::Check.widget(true, s.on_primary, 24.0).paint_at(ui, r.shrink(8.0));
            },
            |ui| {
                ui.label(TypeRole::TitleMedium.emphasized().rich_para(m.tv_pair_connected, s.on_primary_container));
                ui.add_space(2.0);
                ui.label(TypeRole::BodyMedium.style().rich_para(device, s.on_primary_container));
            },
        );
        return;
    }
    ui.add_space(12.0);
    let wash = crate::color::lerp_color(s.surface_container_high, s.secondary_container, 0.32);
    banner(ui, wash, privacy_shield, |ui| {
        ui.label(TypeRole::BodySmall.style().rich_para(m.tv_pair_guest_note, s.on_surface_variant));
    });
    match status {
        TvPairStatus::Working => {
            ui.add_space(16.0);
            let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), Size::M.height()), Sense::hover());
            paint::container(ui.painter(), r, Radii::all(r.height() * 0.5), s.secondary_container, Stroke::NONE);
            let ink = s.on_secondary_container;
            let g = text_plain(ui.painter(), m.tv_pair_connecting, TypeRole::TitleMedium.emphasized(), ink);
            let center = r.center() - vec2(g.size().x * 0.5 + 4.0, 0.0);
            ui.place(Rect::from_center_size(center, vec2(24.0, 24.0)), LoadingIndicator::new().size(24.0).color(ink));
            ui.painter().galley(center + vec2(20.0, -g.size().y * 0.5), g, ink);
        }
        TvPairStatus::Error(err) => {
            ui.add_space(8.0);
            banner(
                ui,
                s.error_container,
                |ui| {
                    ui.add(Icon::Error.widget(true, s.on_error_container, 24.0));
                },
                |ui| {
                    ui.label(TypeRole::BodyMedium.style().rich_para(err, s.on_error_container));
                },
            );
        }
        _ => {}
    }
}

/// Reusable Desktop TV Quick Connect form state embedded inside the unified
/// «Добавить устройство» window (and [`TvPairDialog`]).
#[derive(Default)]
pub struct TvPairForm {
    pub code: String,
    pub remote: bool,
    pub focus: bool,
    seen_pending_seq: u64,
}

impl TvPairForm {
    /// Clears entered code and mode, optionally focusing the code field once active.
    pub fn reset(&mut self, focus: bool) {
        self.code.clear();
        self.remote = false;
        self.focus = focus;
    }

    /// Consumes a newly arrived `state.pending_tv_pair_code` deep link,
    /// pre-filling the 3+3 code and returning `true` so the host opens directly
    /// in the TV view.
    pub fn take_pending(&mut self, state: &ViewState) -> bool {
        if let Some(code) = state.pending_tv_pair_code.as_deref()
            && state.tv_pair.pending_seq != self.seen_pending_seq
        {
            self.seen_pending_seq = state.tv_pair.pending_seq;
            let (_, display) = format_six_digits(code);
            self.code = display;
            self.focus = false;
            true
        } else {
            false
        }
    }

    /// Renders the Desktop TV Quick Connect body (header, 3+3 tactile digit
    /// tiles, privacy and status feedback, and action row).
    /// Returns `true` when the user clicked Cancel or Done to close the host modal.
    pub fn show_body(&mut self, ui: &mut Ui, state: &ViewState, out: &mut Vec<Command>) -> bool {
        let loc = state.prefs.resolved_locale();
        let m = mesh_in(loc);
        let c = common_in(loc);
        let status = &state.tv_pair.status;
        let working = matches!(status, TvPairStatus::Working);
        let done = matches!(status, TvPairStatus::Done { .. });
        let mut submit = false;
        let mut close_now = false;
        let mut reset_other = false;

        pair_header(ui, m, done);
        let mut ready = false;
        if !done {
            // Only consume pending focus once the enclosing modal is interactive.
            let focus = if ui.is_enabled() { std::mem::take(&mut self.focus) } else { false };
            (ready, submit) = pair_entry(
                ui,
                &mut self.code,
                m.tv_pair_code_label,
                focus,
                working,
                matches!(status, TvPairStatus::Error(_)),
            );
            self.remote = false;
        }
        pair_feedback(ui, m, status);
        ui.add_space(20.0);
        let row = vec2(ui.available_width(), Size::S.height());
        ui.allocate_ui_with_layout(row, Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if done {
                close_now = ui.add(Button::new(m.tv_pair_done).id_salt("tv-pair-done")).clicked();
                reset_other =
                    ui.add(Button::new(m.tv_pair_other_code).style(Style::Text).id_salt("tv-pair-other")).clicked();
            } else {
                let connect = Button::new(m.connect).enabled(ready).emphasized(true).id_salt("tv-pair-submit");
                submit |= ui.add(connect).clicked() && ready;
                close_now = ui.add(Button::new(c.cancel).style(Style::Text).id_salt("tv-pair-cancel")).clicked();
            }
        });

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
        }
        close_now
    }
}

/// Presentation state for the standalone Desktop Quick Connect TV pairing dialog.
#[derive(Default)]
pub struct TvPairDialog {
    open: bool,
    form: TvPairForm,
}

impl TvPairDialog {
    pub fn show(&mut self, ctx: &Context, state: &ViewState, out: &mut Vec<Command>) {
        if take_open_request(ctx) {
            self.open = true;
            self.form.reset(true);
            out.push(Command::ClearTvPair);
        }
        if self.form.take_pending(state) {
            self.open = true;
        }
        if !self.open {
            return;
        }

        let mut open = self.open;
        let mut close_now = false;

        let res = Dialog::new("md3e-tv-pair-dialog", "").max_width(440.0).show_with(ctx, &mut open, |ui| {
            // Reuse the shell's empty headline row for the custom emblem header.
            ui.add_space(-ui.min_rect().height());
            close_now = self.form.show_body(ui, state, out);
        });

        if close_now || res.dismissed || !open {
            self.open = false;
            out.push(Command::ClearTvPair);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_context() -> Context {
        let ctx = Context::default();
        let mut fonts = egui::FontDefinitions::default();
        crate::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        crate::icons::install(&ctx);
        Theme::default().install(&ctx);
        ctx
    }

    #[test]
    fn format_six_digits_strips_non_digits_and_inserts_space() {
        assert_eq!(format_six_digits(""), ("".into(), "".into()));
        assert_eq!(format_six_digits("482"), ("482".into(), "482".into()));
        assert_eq!(format_six_digits("4829"), ("4829".into(), "482 9".into()));
        assert_eq!(format_six_digits("482-917"), ("482917".into(), "482 917".into()));
        assert_eq!(format_six_digits("48a291799"), ("482917".into(), "482 917".into()));
    }

    #[test]
    fn typing_across_the_separator_backspace_paste_and_enter() {
        let ctx = test_context();
        let mut dlg = TvPairDialog::default();
        let state = ViewState::default();
        let mut time = 0.0;
        let mut step = |events: Vec<egui::Event>| {
            time += 0.25;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1000.0, 700.0))),
                time: Some(time),
                events,
                ..Default::default()
            };
            let mut out = Vec::new();
            let mut rendered = ctx.run_ui(input, |ui| dlg.show(ui.ctx(), &state, &mut out));
            rendered.textures_delta.clear();
            (dlg.form.code.clone(), out)
        };
        let key = |key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        request_open(&ctx);
        assert_eq!(step(vec![]).1, [Command::ClearTvPair]);
        step(vec![]);
        step(vec![]);
        assert!(ctx.egui_wants_keyboard_input());
        for (digit, expected) in "48291".chars().zip(["4", "48", "482", "482 9", "482 91"]) {
            assert_eq!(step(vec![egui::Event::Text(digit.to_string())]).0, expected);
        }
        step(vec![key(Key::ArrowLeft)]);
        assert_eq!(step(vec![key(Key::Backspace)]).0, "482 9");
        assert_eq!(step(vec![key(Key::Backspace)]).0, "482");
        let (code, out) = step(vec![egui::Event::Paste("-9 17x8".into())]);
        assert_eq!(code, "482 917");
        assert!(out.is_empty());
        assert!(ctx.egui_wants_keyboard_input());
        assert_eq!(
            step(vec![key(Key::Enter)]).1,
            [Command::ApproveTvPair {
                code: "482917".into(),
                remote: false,
                target_host: None
            }]
        );
    }

    #[test]
    fn only_the_six_tiles_show_the_code_in_one_row() {
        let ctx = test_context();
        let label = "TV pairing code";
        for (phone, width, height, extra) in [(false, 48.0, 58.0, 14.0), (true, 42.0, 52.0, 10.0)] {
            crate::set_phone(&ctx, phone);
            let id = Id::new(("pair-row", phone));
            let mut code = "042 917".to_owned();
            let output = ctx.run_ui(egui::RawInput::default(), |ui| {
                ui.set_width(480.0);
                let top = ui.next_widget_position().y;
                let result = pair_entry_with_id(ui, id, &mut code, label, false, false, false);
                assert_eq!(result, (true, false));
                assert_eq!(ui.min_rect().bottom() - top, height);
            });
            let strip = ctx.read_response(id.with("edit")).unwrap().rect;
            assert_eq!(strip.size(), vec2(6.0 * width + 30.0 + extra, height));
            let mut digits = String::new();
            for shape in &output.shapes {
                if let egui::Shape::Text(t) = &shape.shape {
                    let text = t.galley.text();
                    assert_ne!(text, label);
                    assert_ne!(text, "042 917");
                    if text.len() == 1 && text.as_bytes()[0].is_ascii_digit() {
                        assert!(strip.contains(t.pos + t.galley.size() * 0.5));
                        digits.push_str(text);
                    }
                }
            }
            assert_eq!(digits, "042917");
        }
    }

    #[test]
    fn tapping_the_tile_edge_and_clearing_keep_the_editor_focused() {
        let ctx = test_context();
        let id = Id::new("tap-pair");
        let mut code = String::new();
        let mut step = |events| {
            let input = egui::RawInput {
                events,
                ..Default::default()
            };
            let _ = ctx.run_ui(input, |ui| {
                ui.set_width(320.0);
                pair_entry_with_id(ui, id, &mut code, "Code", false, false, false);
            });
            code.clone()
        };
        let click = |pos| {
            let button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            vec![egui::Event::PointerMoved(pos), button(true), button(false)]
        };
        step(vec![]);
        let edit_id = id.with("edit");
        let strip = ctx.read_response(edit_id).unwrap().rect;
        step(click(strip.right_top() + vec2(-16.0, 3.0)));
        assert!(ctx.memory(|m| m.has_focus(edit_id)));
        assert_eq!(step(vec![egui::Event::Text("042".into())]), "042");
        assert_eq!(step(click(strip.right_center() + vec2(24.0, 0.0))), "");
        assert!(ctx.memory(|m| m.has_focus(edit_id)));
        assert_eq!(step(vec![egui::Event::Text("9".into())]), "9");
    }

    #[test]
    fn error_outlines_clear_on_edit_until_the_next_failure() {
        let ctx = test_context();
        let theme = Theme::default().with_reduced_motion(true);
        let border = Stroke::new(2.0, theme.scheme.error);
        theme.install(&ctx);
        let mut code = String::new();
        let mut step = |error, events| {
            let input = egui::RawInput {
                events,
                ..Default::default()
            };
            let output = ctx.run_ui(input, |ui| {
                ui.set_width(480.0);
                pair_entry(ui, &mut code, "Code", true, false, error);
            });
            output
                .shapes
                .iter()
                .filter(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.stroke == border))
                .count()
        };
        assert_eq!(step(true, vec![]), 6);
        assert_eq!(step(true, vec![egui::Event::Text("0".into())]), 0);
        assert_eq!(step(true, vec![]), 0);
        assert_eq!(step(false, vec![]), 0);
        assert_eq!(step(true, vec![]), 6);
    }

    #[test]
    fn shake_is_bounded_and_settles_at_420_ms() {
        let peak = (0..420)
            .map(|ms| shake_offset(f64::from(ms) / 1000.0).abs())
            .fold(0.0, f32::max);
        assert!((6.0..=8.0).contains(&peak));
        assert!(shake_offset(0.09) < 0.0);
        assert_eq!(shake_offset(0.42), 0.0);
        assert_eq!(shake_offset(0.50), 0.0);
    }

    #[test]
    fn pending_code_auto_opens_dialog_and_formats_code() {
        let ctx = test_context();
        let mut dlg = TvPairDialog::default();
        let mut state = ViewState::default();
        state.tv_pair.pending_seq = 1;
        state.pending_tv_pair_code = Some("482917".into());
        let mut out = Vec::new();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(1000.0, 700.0))),
            time: Some(0.1),
            ..Default::default()
        };
        let mut done = ctx.run_ui(input, |ui| dlg.show(ui.ctx(), &state, &mut out));
        done.textures_delta.clear();
        assert!(dlg.open);
        assert_eq!(dlg.form.code, "482 917");
        assert!(out.is_empty());
    }
}
