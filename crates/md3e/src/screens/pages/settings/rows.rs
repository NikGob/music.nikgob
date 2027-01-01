//! What every settings tab is built from: groups that show only with a
//! row in them, the row's grid (name · control · value), the levels a row
//! shows at, and the small controls the tabs share.
//!
//! A row draws only at its [`Level`]: «Просто» draws `Simple`, «Подробно»
//! adds `Deep`, and the owner's own builds `Dev` in «Подробно». A group's
//! title (and a subtitle inside it) waits until its first row that shows,
//! so a group or a part of it with nothing to show has no title either.
//!
//! The grid: the name (40 % of the row, 180–320, with its ⓘ) · the control,
//! its left edge on one line in every row · for a slider the exact value
//! beside its track. Dependent rows stand 16 further in, faded while what they tune
//! is off (they still work). Text beside a control is only an error, a
//! blocker or a value (a path, an account): no explanations, which live in
//! the ⓘ cards.

use egui::{Sense, Stroke, Ui, vec2};
use nikgob_core::i18n::{self, PluralForms};
use nikgob_view::{PrefPatch, Prefs};

use super::super::settings_help::{self, Level, SettingId as Id};
use super::super::{brand, connected_shown};
use crate::{
    Icon, Theme, TypeRole,
    components::{Button, FilterChip, Menu, MenuItem, Slider, Style, Switch},
};

/// What the page shows this pass: «Подробно», the developer rows, and the
/// page's own opacity (a header drawn from inside a faded row keeps it).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Mode {
    pub deep: bool,
    pub dev: bool,
    pub opacity: f32,
    /// The live stage stands beside the rows (it shows what is under the
    /// pointer, so the rows' own samples stay still).
    pub stage: bool,
}

impl Default for Mode {
    /// Outside the page (a test drawing one block): everything there is.
    fn default() -> Self {
        Self { deep: true, dev: brand::own_build(), opacity: 1.0, stage: false }
    }
}

fn mode_key() -> egui::Id {
    egui::Id::new("settings-mode")
}

fn group_count_key() -> egui::Id {
    egui::Id::new("settings-group-count")
}

pub(super) fn set_mode(ctx: &egui::Context, mode: Mode) {
    ctx.data_mut(|d| {
        d.insert_temp(mode_key(), mode);
        d.insert_temp(group_count_key(), 0usize);
        d.remove::<bool>(expanded_key());
        // A title no row came for does not wait for another tab's row.
        d.remove::<Pending>(pending_key());
    });
}

fn locale_key() -> egui::Id {
    egui::Id::new("settings-locale")
}

pub(super) fn set_locale(ctx: &egui::Context, loc: nikgob_view::Locale) {
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| d.insert_temp(locale_key(), (pass, loc)));
}

pub(crate) fn current_locale(ctx: &egui::Context) -> nikgob_view::Locale {
    let pass = ctx.cumulative_pass_nr();
    ctx.data(|d| d.get_temp::<(u64, nikgob_view::Locale)>(locale_key()))
        .filter(|(p, _)| *p == pass)
        .map_or_else(nikgob_core::i18n::locale, |(_, loc)| loc)
}

fn expanded_key() -> egui::Id {
    egui::Id::new("settings-group-expanded")
}

/// The rest of this group shows as in «Подробно» (its preset's chevron is
/// open), until the next group.
pub(crate) fn expand(ctx: &egui::Context) {
    ctx.data_mut(|d| d.insert_temp(expanded_key(), true));
}

fn sent_key() -> egui::Id {
    egui::Id::new("settings-sent-patches")
}

/// A change sent as its own patch after the page's whole prefs (a preset:
/// «Свои» keeps what the runtime has, not the page's copy).
pub(crate) fn send(ctx: &egui::Context, patch: PrefPatch) {
    ctx.data_mut(|d| d.get_temp_mut_or_default::<Vec<PrefPatch>>(sent_key()).push(patch));
}

pub(super) fn take_sent(ctx: &egui::Context) -> Vec<PrefPatch> {
    ctx.data_mut(|d| d.remove_temp::<Vec<PrefPatch>>(sent_key())).unwrap_or_default()
}

pub(crate) fn mode(ctx: &egui::Context) -> Mode {
    ctx.data(|d| d.get_temp::<Mode>(mode_key())).unwrap_or_default()
}

/// Whether `level` shows under `mode`.
pub(crate) fn level_shown(mode: Mode, level: Level) -> bool {
    match level {
        Level::Simple => true,
        Level::Deep => mode.deep,
        Level::Dev => mode.deep && mode.dev,
    }
}

/// Whether the row of `id` shows this pass (a group whose preset's chevron
/// is open shows its «Подробно» rows in «Просто» too).
pub(crate) fn shown(ctx: &egui::Context, id: Id) -> bool {
    let expanded = ctx.data(|d| d.get_temp::<bool>(expanded_key())).unwrap_or(false);
    level_shown(mode(ctx), id.level()) || (expanded && id.level() == Level::Deep)
}

/// A group's title and a subtitle, waiting for the first row that shows.
#[derive(Clone, Debug, Default)]
struct Pending {
    group: Option<String>,
    sub: Option<String>,
}

fn pending_key() -> egui::Id {
    egui::Id::new("settings-pending-title")
}

/// Starts a group titled `title` (a preset's preview and chevron end with
/// the group before).
pub(crate) fn group(ui: &mut Ui, title: &str) {
    ui.ctx().data_mut(|d| {
        d.insert_temp(pending_key(), Pending { group: Some(title.to_owned()), sub: None });
        d.remove::<bool>(expanded_key());
    });
}

/// A subtitle inside a big group («Обложка», «Кольцо»): it says what the
/// rows under it are about («Вращение» of what), in «Просто» too, and
/// shows only with a row under it.
pub(crate) fn sub(ui: &mut Ui, title: &str) {
    ui.ctx().data_mut(|d| d.get_temp_mut_or_default::<Pending>(pending_key()).sub = Some(title.to_owned()));
}

/// Draws the titles waiting for this row; a group titled `same` (a list
/// that draws its own title) is only started.
fn flush(ui: &mut Ui, same: Option<&str>) {
    let ctx = ui.ctx().clone();
    let p = ctx.data_mut(|d| d.remove_temp::<Pending>(pending_key())).unwrap_or_default();
    if p.group.is_none() && p.sub.is_none() {
        return;
    }
    let m = mode(&ctx);
    let s = Theme::get(&ctx).scheme;
    ui.scope(|ui| {
        // Not faded with a dependent row, not moved in with it.
        ui.set_opacity(m.opacity);
        if let Some(title) = &p.group {
            let idx = ctx.data(|d| d.get_temp::<usize>(group_count_key())).unwrap_or(0);
            ctx.data_mut(|d| d.insert_temp(group_count_key(), idx + 1));
            settings_help::group_start(ui);
            settings_help::note_group(&ctx, title);
            if same != Some(title.as_str()) {
                if idx > 0 {
                    ui.add_space(16.0);
                    let w = column_room(ui);
                    let (line, _) = ui.allocate_exact_size(vec2(w, 1.0), Sense::hover());
                    let theme = Theme::get(&ctx);
                    let stroke = crate::glass::surface::divider(&theme, false)
                        .unwrap_or_else(|| Stroke::new(1.0, s.outline_variant.gamma_multiply(0.55)));
                    ui.painter().hline(line.x_range(), line.center().y, stroke);
                    ui.add_space(14.0);
                } else {
                    ui.add_space(16.0);
                }
                ui.label(TypeRole::TitleSmall.emphasized().rich(title, s.primary));
                ui.add_space(6.0);
            }
        }
        if let Some(title) = &p.sub {
            ui.add_space(12.0);
            ui.label(TypeRole::LabelLarge.style().rich(title, s.on_surface_variant));
            ui.add_space(2.0);
        }
    });
}

/// Draws the titles waiting now, for rows that are drawn moved or lifted
/// (the titles must not move with them). Call only when a row will show.
pub(crate) fn titles(ui: &mut Ui) {
    flush(ui, None);
}

fn indent_key() -> egui::Id {
    egui::Id::new("settings-indent")
}

fn indent(ctx: &egui::Context) -> f32 {
    ctx.data(|d| d.get_temp::<f32>(indent_key())).unwrap_or(0.0)
}

/// Rows that depend on the row above: 16 further in, faded while `dim`.
pub(crate) fn child(ui: &mut Ui, dim: bool, add: impl FnOnce(&mut Ui)) {
    let ctx = ui.ctx().clone();
    let was = indent(&ctx);
    ctx.data_mut(|d| d.insert_temp(indent_key(), was + 16.0));
    dimmed(ui, dim, add);
    ctx.data_mut(|d| d.insert_temp(indent_key(), was));
}

/// Rows drawn faded while what they tune is off (they still work).
pub(crate) fn dimmed(ui: &mut Ui, dim: bool, add: impl FnOnce(&mut Ui)) {
    ui.scope(|ui| {
        if dim {
            ui.multiply_opacity(0.72);
        }
        add(ui);
    });
}

/// One settings item (a row, or a block of fields): drawn only at its
/// level, after the titles waiting for it, with its glow and ⓘ.
pub(crate) fn item<R>(ui: &mut Ui, id: Id, add: impl FnOnce(&mut Ui) -> R) -> Option<R> {
    if !shown(ui.ctx(), id) {
        return None;
    }
    flush(ui, None);
    let label = id.label_in(current_locale(ui.ctx()));
    Some(settings_help::item(ui, id, label, add))
}

/// A block of fields (text fields with their buttons) as one item: the
/// same room above every block, after the titles waiting for it and not
/// before them, and its ⓘ beside the first field (the block starts with
/// the field, so the ⓘ lands on its centre line).
pub(crate) fn block<R>(ui: &mut Ui, id: Id, add: impl FnOnce(&mut Ui) -> R) -> Option<R> {
    if !shown(ui.ctx(), id) {
        return None;
    }
    flush(ui, None);
    ui.add_space(4.0);
    let label = id.label_in(current_locale(ui.ctx()));
    Some(settings_help::item(ui, id, label, add))
}

/// A list (or a block) under its own title, which carries its ⓘ; a group
/// of the same name is not titled twice.
pub(crate) fn titled<R>(ui: &mut Ui, id: Id, add: impl FnOnce(&mut Ui) -> R) -> Option<R> {
    if !shown(ui.ctx(), id) {
        return None;
    }
    let label = id.label_in(current_locale(ui.ctx()));
    flush(ui, Some(label));
    Some(settings_help::item(ui, id, label, |ui| {
        list_title(ui, id);
        add(ui)
    }))
}

/// Text beside a row's name: only what is wrong, what blocks it, or a
/// value that is not a number (a path, an account).
#[derive(Clone, Copy, Debug)]
pub(crate) enum Note<'a> {
    Error(&'a str),
    Blocker(&'a str),
    Value(&'a str),
}

/// A 56 row: its name with its ⓘ, the control.
pub(crate) fn row(ui: &mut Ui, id: Id, control: impl FnOnce(&mut Ui)) {
    row_full(ui, id, None, control, None);
}

/// A row with a [`Note`] under its name (72 high).
pub(crate) fn row_note(ui: &mut Ui, id: Id, note: Option<Note<'_>>, control: impl FnOnce(&mut Ui)) {
    row_full(ui, id, note, control, None);
}

fn row_full(
    ui: &mut Ui,
    id: Id,
    note: Option<Note<'_>>,
    control: impl FnOnce(&mut Ui),
    min_control_w: Option<f32>,
) {
    let _ = item(ui, id, |ui| row_body(ui, id, note, control, min_control_w));
}

/// The row's name with its ⓘ right after the last word.
fn row_label(ui: &mut Ui, id: Id) {
    let s = Theme::get(ui.ctx()).scheme;
    let label = id.label_in(current_locale(ui.ctx()));
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        ui.label(TypeRole::BodyLarge.style().rich(label, s.on_surface));
        if id.beta() {
            beta_mark(ui);
        }
        settings_help::help_button(ui, id);
    });
}

fn note_label(ui: &mut Ui, note: Note<'_>) {
    let s = Theme::get(ui.ctx()).scheme;
    let (text, color) = match note {
        Note::Error(t) => (t, s.error),
        Note::Blocker(t) | Note::Value(t) => (t, s.on_surface_variant),
    };
    ui.add(egui::Label::new(TypeRole::BodyMedium.style().rich(text, color)).truncate());
}

/// «Бета» after a row's label: a 16 dp outlined label-small mark centred
/// inside the 24 dp `BodyLarge` line box so it aligns optically inside
/// `horizontal_wrapped` rows.
fn beta_mark(ui: &mut Ui) {
    let s = Theme::get(ui.ctx()).scheme;
    let beta = i18n::settings_tabs_in(current_locale(ui.ctx())).beta;
    let galley = ui.painter().layout_no_wrap(beta.to_owned(), TypeRole::LabelSmall.font_id(), s.tertiary);
    let slot = vec2(galley.size().x + 12.0, TypeRole::BodyLarge.style().line_height);
    let (slot_rect, _) = ui.allocate_exact_size(slot, Sense::hover());
    let pill = egui::Rect::from_center_size(slot_rect.center(), vec2(slot.x, 16.0));
    let p = ui.painter();
    p.rect_stroke(pill, pill.height() * 0.5, Stroke::new(1.0, s.tertiary), egui::StrokeKind::Inside);
    p.galley(pill.center() - galley.size() * 0.5, galley, s.tertiary);
}

/// The control, reported so the sweep can check it stays on the page and
/// clear of the ⓘ. Beside the text its width is kept for the next frame's
/// layout (under the text a control may stretch, which says nothing about
/// the room it needs).
fn row_control(ui: &mut Ui, id: Id, beside: bool, control: impl FnOnce(&mut Ui)) {
    let r = ui.scope(control).response.rect;
    settings_help::report_control(ui.ctx(), r);
    if beside {
        ui.ctx().data_mut(|d| d.insert_temp(control_width_key(id), r.width()));
    }
}

fn control_width_key(id: Id) -> egui::Id {
    egui::Id::new(("settings-control-w", id))
}

/// The width of the name's column of a row `width` wide (its ⓘ included).
pub(crate) fn label_column(width: f32) -> f32 {
    (width * 0.4).clamp(180.0, 320.0) + settings_help::BTN + 4.0
}

/// Minimum width of a slider readout.
pub(crate) const VALUE_W: f32 = 60.0;
const SLIDER_GAP: f32 = 8.0;
const SLIDER_MIN: f32 = 160.0;

/// The rows' column ends at `right` this frame (beside the stage: where the
/// stage begins, less its gap). A row lays itself out within it even when
/// something wider before it has stretched the column's ui: a slider then
/// reached under the stage.
pub(crate) fn set_column_right(ctx: &egui::Context, right: f32) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::new("settings-column-right"), right));
}

pub(crate) fn column_room(ui: &Ui) -> f32 {
    let right = ui.ctx().data(|d| d.get_temp::<f32>(egui::Id::new("settings-column-right"))).unwrap_or(f32::INFINITY);
    ui.available_width().min(right - ui.cursor().left()).max(0.0)
}

fn row_body(ui: &mut Ui, id: Id, note: Option<Note<'_>>, control: impl FnOnce(&mut Ui), min_control_w: Option<f32>) {
    let indent = indent(ui.ctx());
    let full = column_room(ui);
    let label_w = label_column(full);
    // A control wider than the room beside the name goes under it, as in a
    // narrow page (three segments do not fit beside the name at 480 px).
    // Sliders can shrink on resize. Use their minimum even on the first frame.
    let control_w = min_control_w.unwrap_or_else(|| ui.ctx().data(|d| d.get_temp(control_width_key(id))).unwrap_or(0.0));
    let needed = label_w + 16.0 + control_w;
    if crate::is_phone(ui.ctx()) || full < 420.0 || needed > full + 1.0 {
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.add_space(indent);
            ui.vertical(|ui| {
                ui.set_max_width((full - indent).max(120.0));
                row_label(ui, id);
                if let Some(n) = note {
                    note_label(ui, n);
                }
            });
        });
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.add_space(indent);
            row_control(ui, id, false, control);
        });
        ui.add_space(6.0);
        return;
    }
    let h: f32 = if note.is_some() { 72.0 } else { 56.0 };
    let label_h_key = egui::Id::new(("settings-label-h", id));
    let default_block: f32 = if note.is_some() { 44.0 } else { 24.0 };
    let measured_block: f32 = ui.ctx().data(|d| d.get_temp(label_h_key)).unwrap_or(default_block);
    let row_h = h.max(measured_block + 12.0);
    ui.allocate_ui_with_layout(vec2(full, row_h), egui::Layout::left_to_right(egui::Align::Center), |ui| {
        ui.add_space(indent);
        let col_w = (label_w - indent).max(80.0);
        let col_rect = egui::Rect::from_min_size(egui::pos2(ui.cursor().left(), ui.max_rect().top()), vec2(col_w, row_h));
        let pad_top = ((row_h - measured_block) * 0.5).max(0.0);
        let mut lcol = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(egui::Rect::from_min_max(col_rect.min + vec2(0.0, pad_top), col_rect.max))
                .layout(egui::Layout::top_down(egui::Align::Min)),
        );
        lcol.set_width(col_w);
        lcol.spacing_mut().item_spacing.y = 2.0;
        row_label(&mut lcol, id);
        if let Some(n) = note {
            note_label(&mut lcol, n);
        }
        let actual_h = lcol.min_rect().height().max(20.0);
        if (actual_h - measured_block).abs() > 0.5 {
            ui.ctx().data_mut(|d| d.insert_temp(label_h_key, actual_h));
        }
        ui.allocate_exact_size(vec2(col_w, row_h), Sense::hover());
        ui.add_space(16.0);
        row_control(ui, id, true, control);
    });
}

/// A switch row. On phone, renders as a single native-feeling row with the
/// label on the left and the toggle right-aligned on the same line.
pub(crate) fn switch(ui: &mut Ui, id: Id, on: &mut bool) {
    switch_enabled(ui, id, on, true);
}

/// A switch row that may be off for now (it keeps its value).
pub(crate) fn switch_enabled(ui: &mut Ui, id: Id, on: &mut bool, enabled: bool) {
    if crate::is_phone(ui.ctx()) {
        let _ = item(ui, id, |ui| {
            let indent = indent(ui.ctx());
            let full = column_room(ui);
            let sw_w = 56.0;
            let text_w = (full - indent - sw_w - 12.0).max(100.0);
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.add_space(indent);
                ui.vertical(|ui| {
                    ui.set_width(text_w);
                    row_label(ui, id);
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    row_control(ui, id, false, |ui| {
                        ui.add(Switch::new(on).enabled(enabled).id_salt(("set-switch", id)));
                    });
                });
            });
            ui.add_space(6.0);
        });
        return;
    }
    row(ui, id, |ui| {
        ui.add(Switch::new(on).enabled(enabled).id_salt(("set-switch", id)));
    });
}

/// A row of segmented buttons ([`Id::choices`]).
pub(crate) fn segments(ui: &mut Ui, id: Id, p: &mut Prefs) {
    row(ui, id, |ui| choice(ui, id, p));
}

/// A row with a menu chip ([`Id::choices`], long labels).
pub(crate) fn menu(ui: &mut Ui, id: Id, p: &mut Prefs) {
    row(ui, id, |ui| choice_menu(ui, id, p));
}

/// Segmented buttons for a choice row ([`Id::choices`]); their rects go to
/// the ⓘ card and the stage. The option under the pointer is painted
/// selected the same frame it is entered, and restored the frame it is left.
pub(crate) fn choice(ui: &mut Ui, id: Id, p: &mut Prefs) {
    let labels: Vec<&str> = id.choices_in(current_locale(ui.ctx())).iter().map(|c| c.label).collect();
    let saved = id.chosen(p);
    let shown = hovered_choice(ui, id).filter(|i| *i < labels.len()).unwrap_or(saved);
    let (pick, rects) = connected_shown(ui, egui::Id::new(("set-choice", id)), &labels, saved, &[], shown);
    settings_help::report_choices(ui.ctx(), rects.clone());
    ui.ctx().data_mut(|d| d.insert_temp(choice_rects_key(id), rects));
    if let Some(n) = pick {
        id.choose(p, n);
    }
}

/// A menu chip for a choice row with long labels. An open menu paints the
/// item under the pointer as the current one.
pub(crate) fn choice_menu(ui: &mut Ui, id: Id, p: &mut Prefs) {
    let choices = id.choices_in(current_locale(ui.ctx()));
    let cur = id.chosen(p);
    // The rects are last frame's: a row whose options changed since keeps
    // its saved one rather than reading past them.
    let shown = hovered_choice(ui, id).filter(|i| *i < choices.len()).unwrap_or(cur);
    let options: Vec<(String, bool)> = choices.iter().enumerate().map(|(i, c)| (c.label.to_owned(), i == shown)).collect();
    let salt = format!("set-menu-{id:?}");
    let pick = dropdown(ui, &salt, choices[shown].label, &options);
    if let Some(rects) = Menu::item_rects(ui.ctx(), (salt.as_str(), "menu")) {
        settings_help::report_menu(ui.ctx(), rects.clone());
        ui.ctx().data_mut(|d| d.insert_temp(choice_rects_key(id), rects));
    } else {
        ui.ctx().data_mut(|d| d.remove::<Vec<egui::Rect>>(choice_rects_key(id)));
    }
    if let Some(n) = pick {
        id.choose(p, n);
    }
}

fn choice_rects_key(id: Id) -> egui::Id {
    egui::Id::new(("settings-choice-rects", id))
}

fn choice_held_key(id: Id) -> egui::Id {
    egui::Id::new(("settings-choice-held", id))
}

/// The option under the pointer, from the rects laid out last frame (this
/// frame's are not known yet). A gap between neighbours keeps the last one.
fn hovered_choice(ui: &Ui, id: Id) -> Option<usize> {
    if crate::is_phone(ui.ctx()) {
        return None;
    }
    let rects: Vec<egui::Rect> = ui.ctx().data(|d| d.get_temp(choice_rects_key(id))).unwrap_or_default();
    let pointer = ui.input(|i| i.pointer.hover_pos())?;
    if let Some(i) = rects.iter().position(|r| r.contains(pointer)) {
        ui.ctx().data_mut(|d| d.insert_temp(choice_held_key(id), i));
        return Some(i);
    }
    let line = rects.into_iter().reduce(|a, b| a.union(b))?;
    if line.expand2(vec2(4.0, 6.0)).contains(pointer) {
        return ui.ctx().data(|d| d.get_temp(choice_held_key(id)));
    }
    ui.ctx().data_mut(|d| d.remove::<usize>(choice_held_key(id)));
    None
}

/// A chip that opens a menu of `options` (label, selected). Returns the pick.
pub(crate) fn dropdown(ui: &mut Ui, id: &str, current: &str, options: &[(String, bool)]) -> Option<usize> {
    let resp = ui.add(FilterChip::new(ellipsize(current, 30), false).trailing_icon(Icon::ExpandMore).id_salt(id));
    let mut menu = Menu::new((id, "menu"));
    for (label, selected) in options {
        menu = menu.item(MenuItem::new(label.as_str()).selected(*selected));
    }
    menu.attach(&resp)
}

fn ellipsize(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_owned()
    } else {
        let cut: String = text.chars().take(max - 1).collect();
        format!("{cut}…")
    }
}

/// A number a slider sets: its range and step, and how its value reads in
/// the field («48 с», «65 %», «+0,20 с», «∞»).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Num {
    pub lo: f32,
    pub hi: f32,
    pub step: f32,
    /// The shown number is the value times this (a share as percent).
    mul: f32,
    dec: usize,
    suffix: &'static str,
    /// A plus sign before positive numbers.
    plus: bool,
    /// What zero reads as, when it means «none» (no limit).
    zero: Option<&'static str>,
    /// What `hi` reads as, when the top end means «unlimited».
    max_label: Option<&'static str>,
    /// A share shown in percent (the suffix comes from the locale's table).
    pct: bool,
    /// A countable unit, pluralized by the locale's rule (days).
    unit: Option<PluralForms>,
    /// A MiB value that switches to GiB at 1024 MiB.
    auto_gb: bool,
}

impl Num {
    /// `lo..=hi` in steps of `step`, shown with `dec` decimals and `suffix`.
    pub(crate) const fn new(lo: f32, hi: f32, step: f32, dec: usize, suffix: &'static str) -> Self {
        Self {
            lo,
            hi,
            step,
            mul: 1.0,
            dec,
            suffix,
            plus: false,
            zero: None,
            max_label: None,
            pct: false,
            unit: None,
            auto_gb: false,
        }
    }

    /// A share `lo..=hi` (1 = 100 %), in percent.
    pub(crate) const fn pct(lo: f32, hi: f32, step: f32) -> Self {
        Self {
            lo,
            hi,
            step,
            mul: 100.0,
            dec: 0,
            suffix: "",
            plus: false,
            zero: None,
            max_label: None,
            pct: true,
            unit: None,
            auto_gb: false,
        }
    }

    pub(crate) const fn signed(mut self) -> Self {
        self.plus = true;
        self
    }

    /// Shown as the value times `mul` (seconds as milliseconds).
    pub(crate) const fn times(mut self, mul: f32) -> Self {
        self.mul = mul;
        self
    }

    /// Zero means «none» and reads as `label`.
    pub(crate) const fn zero(mut self, label: &'static str) -> Self {
        self.zero = Some(label);
        self
    }

    /// Top end (`hi`) means «unlimited» and reads as `label`.
    pub(crate) const fn max_label(mut self, label: &'static str) -> Self {
        self.max_label = Some(label);
        self
    }

    /// The value reads as a count of `unit` («5 дн.» / «5 days»).
    pub(crate) const fn unit(mut self, unit: PluralForms) -> Self {
        self.unit = Some(unit);
        self
    }

    /// Shows a MiB value as MB below 1 GiB and GB at or above 1 GiB.
    pub(crate) const fn mb_auto_gb(mut self) -> Self {
        self.auto_gb = true;
        self
    }

    /// On a step, inside the range.
    pub(crate) fn snap(&self, v: f32) -> f32 {
        ((v / self.step).round() * self.step).clamp(self.lo, self.hi)
    }

    /// The value at `frac` of the track.
    fn at(&self, frac: f32) -> f32 {
        self.snap(self.lo + frac * (self.hi - self.lo))
    }

    fn frac(&self, v: f32) -> f32 {
        ((v - self.lo) / (self.hi - self.lo)).clamp(0.0, 1.0)
    }

    /// The value in `loc`: the decimal separator, the percent suffix and the
    /// plural unit all come from the locale's table.
    pub(crate) fn fmt_in(&self, loc: i18n::Locale, v: f32) -> String {
        let v = self.snap(v);
        if let Some(z) = self.zero
            && v.abs() < self.step * 0.5
        {
            return z.to_owned();
        }
        if let Some(m) = self.max_label
            && (v - self.hi).abs() < self.step * 0.5
        {
            return m.to_owned();
        }
        if self.auto_gb {
            return mb_auto_gb_in(loc, (v * self.mul).round().max(0.0) as u32);
        }
        let mut t = format!("{:.*}", self.dec, v * self.mul);
        // No «-0».
        if t.starts_with('-') && t.chars().all(|c| matches!(c, '-' | '0' | '.')) {
            t.remove(0);
        }
        if self.plus && !t.starts_with('-') {
            t.insert(0, '+');
        }
        let t = t.replace('.', i18n::settings_tabs::decimal_point_in(loc).to_string().as_str());
        if let Some(u) = self.unit {
            let n = (v * self.mul).round().max(0.0) as u64;
            return format!("{} {}", t, i18n::plural_forms(loc, n, &u));
        }
        let suffix = if self.pct { i18n::settings_tabs_in(loc).suffix_pct } else { self.suffix };
        format!("{t}{suffix}")
    }

    /// Keep the track still when the readout changes to a special endpoint label.
    fn readout_width(self, ui: &Ui, loc: i18n::Locale) -> f32 {
        let numeric = Self { zero: None, max_label: None, ..self };
        let lo = numeric.fmt_in(loc, self.lo);
        let hi = numeric.fmt_in(loc, self.hi);
        let style = TypeRole::BodyMedium.style();
        [self.zero, self.max_label, Some(lo.as_str()), Some(hi.as_str())]
            .into_iter()
            .flatten()
            .map(|text| {
                let g = crate::typography::layout_one_line(ui.painter(), text, style, egui::Color32::PLACEHOLDER, None);
                g.size().x.ceil() + 4.0
            })
            .fold(VALUE_W, f32::max)
    }
}

/// A slider row: a long slider on the controls' line, its value shown in
/// its handle's label while dragged. Returns a new value.
pub(crate) fn slider(ui: &mut Ui, id: Id, value: f32, num: Num) -> Option<f32> {
    slider_with(ui, id, value, num, 0.0, |_| {})
}

/// [`slider`] with more controls after it, `extra_w` wide («Очистить»).
pub(crate) fn slider_with(ui: &mut Ui, id: Id, value: f32, num: Num, extra_w: f32, extra: impl FnOnce(&mut Ui)) -> Option<f32> {
    slider_row(ui, id, None, value, num, extra_w, extra, true)
}

/// [`slider_with`] with a [`Note`] under the row's label (e.g. current cache usage).
pub(crate) fn slider_note_with(
    ui: &mut Ui,
    id: Id,
    note: Option<Note<'_>>,
    value: f32,
    num: Num,
    extra_w: f32,
    extra: impl FnOnce(&mut Ui),
) -> Option<f32> {
    slider_row(ui, id, note, value, num, extra_w, extra, true)
}

/// [`slider`] that gives its value only when let go (or clicked): for a
/// value that moves the slider itself while it is dragged (the interface's
/// scale).
pub(crate) fn slider_on_release(ui: &mut Ui, id: Id, value: f32, num: Num) -> Option<f32> {
    slider_row(ui, id, None, value, num, 0.0, |_| {}, false)
}

/// A slider row; `live`: its value while dragged too, else only once let go.
fn slider_row(ui: &mut Ui, id: Id, note: Option<Note<'_>>, value: f32, num: Num, extra_w: f32, extra: impl FnOnce(&mut Ui), live: bool) -> Option<f32> {
    let loc = current_locale(ui.ctx());
    let value_w = num.readout_width(ui, loc);
    let reserved = extra_w + value_w + SLIDER_GAP;
    let mut dragged = None;
    row_full(
        ui,
        id,
        note,
        |ui| {
            let s = Theme::get(ui.ctx()).scheme;
            ui.spacing_mut().item_spacing.x = SLIDER_GAP;
            let w = slider_width(ui, reserved);
            let o = Slider::new(("set-slider", id), num.frac(value))
                .width(w)
                .track(8.0)
                .smooth(true)
                .value_label(move |v| num.fmt_in(loc, num.at(v)))
                .show(ui);
            dragged = o.committed.or(o.dragging.filter(|_| live)).map(|v| num.at(v));
            let shown = num.fmt_in(loc, dragged.unwrap_or(value));
            ui.add_sized(
                vec2(value_w, 20.0),
                egui::Label::new(TypeRole::BodyMedium.style().rich(shown, s.on_surface_variant))
                    .wrap_mode(egui::TextWrapMode::Extend)
                    .selectable(false),
            );
            extra(ui);
        },
        Some(ui.spacing().item_spacing.x + SLIDER_MIN + reserved),
    );
    dragged
}

/// Every slider 320 wide (long enough to set a value exactly), narrower
/// only where the row has no room (all the sliders of a column alike).
fn slider_width(ui: &Ui, extra_w: f32) -> f32 {
    (ui.available_width() - extra_w).clamp(SLIDER_MIN, SLIDER_W)
}

const SLIDER_W: f32 = 320.0;

/// KiB/s slider mapping: quadratic, so the low end is fine-grained; the
/// far right end is no limit (the most there is).
const SPEED_MAX: f32 = 50_000.0;
/// The part of the track for limits; the rest, at the right, is no limit.
const SPEED_SPAN: f32 = 0.95;
/// The lowest limit: the left end is a limit too, never «no limit».
pub(super) const SPEED_MIN: u32 = 50;

/// Where `kbps` sits on the slider (0 = no limit: the right end).
pub(super) fn speed_frac(kbps: u32) -> f32 {
    if kbps == 0 { 1.0 } else { (kbps as f32 / SPEED_MAX).sqrt().clamp(0.0, 1.0) * SPEED_SPAN }
}

/// The limit at `v` on the slider (0 = no limit).
pub(super) fn speed_at(v: f32) -> u32 {
    if v >= (1.0 + SPEED_SPAN) / 2.0 {
        return 0;
    }
    let f = (v / SPEED_SPAN).clamp(0.0, 1.0);
    let raw = f * f * SPEED_MAX;
    (((raw / speed_step(raw)).round() * speed_step(raw)) as u32).max(SPEED_MIN)
}

fn speed_step(raw: f32) -> f32 {
    if raw < 1_000.0 {
        50.0
    } else if raw < 10_000.0 {
        250.0
    } else {
        1_000.0
    }
}

/// «без лимита», «500 КиБ/с», «1,5 МиБ/с».
pub(crate) fn fmt_speed(kbps: u32) -> String {
    i18n::settings_tabs::fmt_speed(kbps)
}

/// Formats a MiB count as a locale-aware MB/GB value in `loc`.
pub(crate) fn mb_auto_gb_in(loc: i18n::Locale, mb: u32) -> String {
    i18n::settings_tabs::fmt_size_in(loc, u64::from(mb) * 1_048_576)
}

/// A speed-limit row: the value under the pointer while dragging, and the
/// one let go of (or typed).
pub(crate) fn speed(ui: &mut Ui, id: Id, kbps: u32, enabled: bool) -> (Option<u32>, Option<u32>) {
    const SPEED_LABEL_W: f32 = 88.0;
    let loc = current_locale(ui.ctx());
    let reserved = SPEED_LABEL_W + SLIDER_GAP;
    let mut moved = (None, None);
    row_full(
        ui,
        id,
        None,
        |ui| {
            let s = Theme::get(ui.ctx()).scheme;
            ui.spacing_mut().item_spacing.x = SLIDER_GAP;
            ui.add_enabled_ui(enabled, |ui| {
                let w = slider_width(ui, reserved);
                let o = Slider::new(("set-slider", id), speed_frac(kbps))
                    .width(w)
                    .track(8.0)
                    .smooth(true)
                    .value_label(move |v| i18n::settings_tabs::fmt_speed_in(loc, speed_at(v)))
                    .show(ui);
                moved = (o.dragging.map(speed_at), o.committed.map(speed_at));
                let shown = i18n::settings_tabs::fmt_speed_in(loc, moved.0.or(moved.1).unwrap_or(kbps));
                ui.add_sized(
                    vec2(SPEED_LABEL_W, 20.0),
                    egui::Label::new(TypeRole::BodyMedium.style().rich(shown, s.on_surface_variant))
                        .wrap_mode(egui::TextWrapMode::Extend)
                        .selectable(false),
                );
            });
        },
        Some(ui.spacing().item_spacing.x + SLIDER_MIN + reserved),
    );
    moved
}

/// A list's title as a group's, with its ⓘ.
pub(crate) fn list_title(ui: &mut Ui, id: Id) {
    let s = Theme::get(ui.ctx()).scheme;
    let label = id.label_in(current_locale(ui.ctx()));
    ui.add_space(24.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        ui.label(TypeRole::TitleSmall.style().rich(label, s.primary));
        settings_help::help_button(ui, id);
    });
    ui.add_space(4.0);
}

/// One mark of a list: its name and what takes it back («Снять»,
/// «Вернуть»).
pub(crate) fn mark_row(ui: &mut Ui, salt: egui::Id, title: &str, sub: Option<&str>, label: &str, mut take_back: impl FnMut()) {
    let mut item = crate::components::ListItem::new(title).id_salt(salt);
    if let Some(sub) = sub {
        item = item.supporting(sub);
    }
    let mut clicked = false;
    item.trailing(|ui| {
        clicked = ui.add(Button::new(label).style(Style::Text).id_salt(salt.with("take-back"))).clicked();
    })
    .show(ui);
    if clicked {
        take_back();
    }
}

/// A progress bar under a switch while background work goes on (no words).
pub(crate) fn switch_with_progress(ui: &mut Ui, id: Id, on: &mut bool, progress: Option<f32>, note: Option<Note<'_>>) {
    row_note(ui, id, note, |ui| {
        if let Some(f) = progress {
            let (rect, _) = ui.allocate_exact_size(vec2(96.0, 48.0), Sense::hover());
            let mut col = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(egui::Layout::top_down(egui::Align::Min)));
            col.spacing_mut().item_spacing.y = 6.0;
            col.add(Switch::new(on).id_salt(("set-switch", id)));
            crate::components::wavy_progress(&mut col, ("set-progress", id), f, 96.0);
        } else {
            ui.add(Switch::new(on).id_salt(("set-switch", id)));
        }
    });
}

pub(crate) fn open_folder(path: &std::path::Path) -> std::io::Result<()> {
    // A test must never launch a program on the user's desktop.
    if cfg!(test) {
        panic!("a test tried to launch an external program");
    }
    let _ = std::fs::create_dir_all(path);
    let opener = if cfg!(windows) { "explorer" } else { "xdg-open" };
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut child = std::process::Command::new(opener).arg(path).spawn()?;
    // Reaped in the background, or the finished opener stays a zombie.
    #[cfg(unix)]
    let _ = std::thread::Builder::new().name("opener".into()).spawn(move || {
        let _ = child.wait();
    });
    #[cfg(not(unix))]
    drop(child);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// «Без лимита» is the far right end, the most there is; the left end
    /// is the lowest limit, and a limit stays where it was set.
    #[test]
    fn no_limit_is_the_right_end_of_a_speed_slider() {
        assert_eq!(speed_frac(0), 1.0);
        assert_eq!(speed_at(1.0), 0);
        assert_eq!(fmt_speed(speed_at(1.0)), "без лимита");
        assert_eq!(speed_at(0.0), SPEED_MIN, "the left end is a limit");
        let mut last = 0;
        for i in 0..=90 {
            let v = speed_at(i as f32 / 100.0);
            assert!(v > 0 && v >= last, "rising to the right: {v} after {last}");
            last = v;
        }
        for kbps in [50, 500, 2_000, 10_000, 50_000] {
            assert_eq!(speed_at(speed_frac(kbps)), kbps, "{kbps} stays");
            assert!(speed_frac(kbps) < speed_frac(0));
        }
    }

    #[test]
    fn levels_show_by_mode() {
        let simple = Mode { deep: false, dev: true, opacity: 1.0, stage: false };
        let deep = Mode { deep: true, dev: false, opacity: 1.0, stage: false };
        let own = Mode { deep: true, dev: true, opacity: 1.0, stage: false };
        assert!(level_shown(simple, Level::Simple) && !level_shown(simple, Level::Deep) && !level_shown(simple, Level::Dev));
        assert!(level_shown(deep, Level::Deep) && !level_shown(deep, Level::Dev));
        assert!(level_shown(own, Level::Dev));
        assert!(label_column(480.0) < 480.0 - 160.0 - VALUE_W, "a slider and its value fit beside the name at 480");
    }
}
