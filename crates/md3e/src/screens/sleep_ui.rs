//! «Таймер сна» in the player: the choices of the ⋮ submenu and, while a
//! timer runs, its chip (the moon and the time left), which opens the same
//! choices. T steps through the timers of minutes ([`nikgob_view::sleep_key_step`]).

use std::time::{Duration, Instant};

use egui::{Color32, Id, Rect, Sense, Ui, text::LayoutJob, vec2};
use nikgob_view::{Command, SLEEP_MINUTES, SleepChoice, SleepContext, ViewState};

use super::pages::widgets::{Row, SubId};
use crate::{
    Icon, Theme, TypeRole,
    components::{Button, FilterChip, IconButton, MenuItem, ModalWindow, Radii, Size, Slider, Style, Switch, anim, paint, tooltip::tooltip},
    tokens::shape,
};

/// The row of the player's ⋮ that opens the choices.
pub fn menu_label() -> &'static str {
    nikgob_core::i18n::screens().sleep_timer
}
/// The timer's key.
pub const KEY: &str = "T";

const CHIP_H: f32 = 32.0;
const ICON: f32 = 18.0;
const PAD: f32 = 12.0;
const GAP: f32 = 6.0;
const DIALOG_ID: &str = "md3e-sleep-dialog";
const MIN_MINUTES: u16 = 5;
const MAX_MINUTES: u16 = 120;
const STEP_MINUTES: u16 = 5;

fn fmt_minutes(loc: nikgob_core::i18n::Locale, s: &nikgob_core::i18n::ScreensStrings, m: u16) -> String {
    if m % 60 == 0 {
        let h = u64::from(m / 60);
        format!("{h} {}", nikgob_core::i18n::plural_forms(loc, h, &s.hours))
    } else if m > 60 && m % 30 == 0 {
        nikgob_core::i18n::screens::fmt_half_hour_in(loc, u64::from(m / 60))
    } else {
        format!("{m} {}", nikgob_core::i18n::plural_forms(loc, u64::from(m), &s.minutes))
    }
}

/// What a choice is called in the menu.
pub fn choice_label(choice: SleepChoice, context: SleepContext) -> String {
    let loc = nikgob_core::i18n::locale();
    let s = nikgob_core::i18n::screens_in(loc);
    match choice {
        SleepChoice::Minutes(m) => fmt_minutes(loc, s, m),
        SleepChoice::RampMinutes(m) => format!("{} · {}", s.sleep_ramp_label, fmt_minutes(loc, s, m)),
        SleepChoice::TrackEnd => s.sleep_track_end.to_owned(),
        SleepChoice::ContextEnd => match context {
            SleepContext::Album => s.sleep_album_end.to_owned(),
            SleepContext::Playlist => s.sleep_playlist_end.to_owned(),
            SleepContext::Queue => s.sleep_queue_end.to_owned(),
        },
        SleepChoice::Off => s.sleep_off.to_owned(),
    }
}

/// The choices as menu rows (`wrap` makes each the menu's action): the
/// running one selected; the ends of a track and of the album while
/// something plays; «Выключить таймер» while a timer runs.
pub fn rows<A>(state: &ViewState, wrap: impl Fn(SleepChoice) -> A) -> Vec<Row<A>> {
    let p = &state.player;
    let running = p.sleep.as_ref().map(|s| s.choice);
    let context = SleepContext::of(p);
    let item = |c: SleepChoice| Row::Item(wrap(c), MenuItem::new(choice_label(c, context)).selected(running == Some(c)));
    let mut rows: Vec<Row<A>> = SLEEP_MINUTES.iter().map(|m| item(SleepChoice::Minutes(*m))).collect();
    if p.current.is_some() {
        rows.push(Row::Divider);
        rows.push(item(SleepChoice::TrackEnd));
        rows.push(item(SleepChoice::ContextEnd));
    }
    if running.is_some() {
        rows.push(Row::Divider);
        rows.push(Row::Item(wrap(SleepChoice::Off), MenuItem::new(choice_label(SleepChoice::Off, context)).icon(Icon::Close)));
    }
    rows
}

/// The ⋮ row that opens the choices, with an entry for the custom slider /
/// Sleep Ramp dialog at the top.
pub fn submenu_with_custom<A>(state: &ViewState, wrap: impl Fn(SleepChoice) -> A, custom: A) -> Row<A> {
    let item = MenuItem::new(menu_label()).icon(Icon::Bedtime).selected(state.player.sleep.is_some());
    let mut list = vec![
        Row::Item(
            custom,
            MenuItem::new(nikgob_core::i18n::screens().sleep_configure)
                .icon(Icon::Tune)
                .selected(state.player.sleep.as_ref().is_some_and(|s| s.choice.is_ramp())),
        ),
        Row::Divider,
    ];
    list.extend(rows(state, wrap));
    Row::Sub(SubId::Sleep, item, list)
}

#[derive(Clone)]
struct DialogState {
    open: bool,
    minutes: u16,
    ramp: bool,
}

impl Default for DialogState {
    fn default() -> Self {
        Self { open: false, minutes: 30, ramp: false }
    }
}

/// Opens the sleep timer modal with the duration slider and Sleep Ramp toggle.
pub fn open_dialog(ctx: &egui::Context, state: &ViewState) {
    let id = Id::new(DIALOG_ID);
    let mut st = ctx.data(|d| d.get_temp::<DialogState>(id)).unwrap_or_default();
    if let Some(active) = &state.player.sleep {
        if let Some(m) = active.choice.minutes() {
            st.minutes = m.clamp(MIN_MINUTES, MAX_MINUTES);
        }
        st.ramp = active.choice.is_ramp();
    }
    if !st.open {
        ModalWindow::rewind(ctx, id);
    }
    st.open = true;
    ctx.data_mut(|d| d.insert_temp(id, st));
}

/// Draws the sleep timer modal while open or animating out.
pub fn dialog(ctx: &egui::Context, state: &ViewState, out: &mut Vec<Command>) {
    let id = Id::new(DIALOG_ID);
    let mut st = ctx.data(|d| d.get_temp::<DialogState>(id)).unwrap_or_default();
    let was_open = st.open;
    let loc = nikgob_core::i18n::locale();
    let scr = nikgob_core::i18n::screens_in(loc);
    let common = nikgob_core::i18n::common_in(loc);
    let running = state.player.sleep.as_ref();
    let context = SleepContext::of(&state.player);
    let has_track = state.player.current.is_some();

    let height = if has_track { 496.0 } else { 436.0 };
    let mut close = false;
    let mut picked: Option<SleepChoice> = None;

    let dismissed = ModalWindow::new(id, vec2(440.0, height)).height(height).show(ctx, st.open, |ui, _inner| {
        let theme = Theme::get(ui.ctx());
        let s = theme.scheme;

        // Header: moon icon + title + active countdown pill + close button.
        ui.horizontal(|ui| {
            let ic = if running.is_some() { s.primary } else { s.on_surface };
            ui.add(Icon::Bedtime.widget(running.is_some(), ic, 24.0));
            ui.add_space(6.0);
            ui.label(TypeRole::HeadlineSmall.style().rich(scr.sleep_timer, s.on_surface));
            if let Some(left) = left_label(state).filter(|l| !l.is_empty()) {
                ui.add_space(6.0);
                let (pill_bg, pill_fg, pill_stroke) = if crate::glass::on(ui.ctx()) {
                    crate::glass::surface::chip(&theme, true, true, true)
                        .map_or((s.primary_container, s.on_primary_container, egui::Stroke::NONE), |c| (c.fill, c.fg, c.stroke))
                } else {
                    (s.primary_container, s.on_primary_container, egui::Stroke::NONE)
                };
                let g = ui.painter().layout_job(TypeRole::LabelMedium.emphasized().job(left, pill_fg));
                let pw = g.size().x + 16.0;
                let ph = 24.0;
                let (pill, _) = ui.allocate_exact_size(vec2(pw, ph), Sense::hover());
                paint::container(ui.painter(), pill, Radii::all(ph * 0.5), pill_bg, pill_stroke);
                ui.painter().galley(
                    egui::pos2(pill.center().x - g.size().x * 0.5, pill.center().y - g.size().y * 0.5),
                    g,
                    pill_fg,
                );
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add(IconButton::new(Icon::Close).size(Size::Xs).id_salt("sleep-dlg-close")).clicked() {
                    close = true;
                }
            });
        });

        ui.add_space(12.0);

        let footer_reserve = Size::S.height() + 12.0;
        let body_max_h = (ui.available_height() - footer_reserve).max(120.0);
        egui::ScrollArea::vertical()
            .id_salt("sleep-dlg-body")
            .max_height(body_max_h)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                // Current duration readout + slider (5..=120 min, 5-min steps).
                let span = f32::from(MAX_MINUTES - MIN_MINUTES);
                let frac = (f32::from(st.minutes.saturating_sub(MIN_MINUTES)) / span).clamp(0.0, 1.0);
                let snap = move |f: f32| -> u16 {
                    let raw = f32::from(MIN_MINUTES) + f.clamp(0.0, 1.0) * span;
                    let stepped = (raw / f32::from(STEP_MINUTES)).round() as u16 * STEP_MINUTES;
                    stepped.clamp(MIN_MINUTES, MAX_MINUTES)
                };
                let duration_label = fmt_minutes(loc, scr, st.minutes);
                ui.horizontal(|ui| {
                    ui.label(TypeRole::TitleLarge.emphasized().rich(duration_label, s.primary));
                });
                let slider_out = Slider::new("sleep-dlg-slider", frac)
                    .smooth(true)
                    .value_label(move |f| {
                        let m = snap(f);
                        fmt_minutes(loc, nikgob_core::i18n::screens_in(loc), m)
                    })
                    .show(ui);
                if let Some(f) = slider_out.dragging.or(slider_out.committed) {
                    st.minutes = snap(f);
                }

                // Quick preset chips.
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
                    for m in SLEEP_MINUTES {
                        let label = fmt_minutes(loc, scr, m);
                        if ui
                            .add(FilterChip::new(label, st.minutes == m).one_of().id_salt(("sleep-preset", m)))
                            .clicked()
                        {
                            st.minutes = m;
                        }
                    }
                });

                ui.add_space(12.0);

                // Sleep Ramp («Плавно ко сну») toggle card (dynamically sized so wrapped hint never clips).
                let card_fill = if crate::glass::on(ui.ctx()) {
                    crate::glass::inner_fill(&Theme::get(ui.ctx()), 0.8)
                } else {
                    s.surface_container
                };
                egui::Frame::new()
                    .fill(card_fill)
                    .corner_radius(egui::CornerRadius::same(shape::LARGE as u8))
                    .inner_margin(egui::Margin::symmetric(16, 12))
                    .show(ui, |ui| {
                        let inner_w = ui.available_width();
                        ui.set_width(inner_w);
                        ui.horizontal(|ui| {
                            let text_w = (inner_w - 68.0).max(80.0);
                            ui.allocate_ui_with_layout(
                                vec2(text_w, 0.0),
                                egui::Layout::top_down(egui::Align::Min),
                                |ui| {
                                    ui.set_max_width(text_w);
                                    ui.label(TypeRole::TitleSmall.emphasized().rich(scr.sleep_ramp_label, s.on_surface));
                                    ui.add_space(2.0);
                                    ui.add(
                                        egui::Label::new(
                                            TypeRole::BodySmall.style().rich_para(scr.sleep_ramp_hint, s.on_surface_variant),
                                        )
                                        .wrap(),
                                    );
                                },
                            );
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.add(Switch::new(&mut st.ramp).with_icon(true).id_salt("sleep-ramp-switch"));
                            });
                        });
                    });

                // Quick end-of-track / end-of-context buttons when playing.
                if has_track {
                    ui.add_space(12.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
                        let active_choice = running.map(|r| r.choice);
                        if ui
                            .add(
                                FilterChip::new(
                                    choice_label(SleepChoice::TrackEnd, context),
                                    active_choice == Some(SleepChoice::TrackEnd),
                                )
                                .id_salt("sleep-track-end"),
                            )
                            .clicked()
                        {
                            picked = Some(SleepChoice::TrackEnd);
                        }
                        if ui
                            .add(
                                FilterChip::new(
                                    choice_label(SleepChoice::ContextEnd, context),
                                    active_choice == Some(SleepChoice::ContextEnd),
                                )
                                .id_salt("sleep-ctx-end"),
                            )
                            .clicked()
                        {
                            picked = Some(SleepChoice::ContextEnd);
                        }
                    });
                }
                ui.add_space(4.0);
            });

        // Footer buttons pinned at bottom.
        ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
            ui.horizontal(|ui| {
                if running.is_some()
                    && ui
                        .add(
                            Button::new(scr.sleep_off)
                                .style(Style::Outlined)
                                .size(Size::S)
                                .icon(Icon::Close)
                                .id_salt("sleep-dlg-off"),
                        )
                        .clicked()
                {
                    picked = Some(SleepChoice::Off);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add(
                            Button::new(scr.sleep_start)
                                .style(Style::Filled)
                                .size(Size::S)
                                .icon(Icon::Bedtime)
                                .id_salt("sleep-dlg-start"),
                        )
                        .clicked()
                    {
                        picked = Some(if st.ramp {
                            SleepChoice::RampMinutes(st.minutes)
                        } else {
                            SleepChoice::Minutes(st.minutes)
                        });
                    }
                    if ui
                        .add(Button::new(common.cancel).style(Style::Text).size(Size::S).id_salt("sleep-dlg-cancel"))
                        .clicked()
                    {
                        close = true;
                    }
                });
            });
        });
    });

    if let Some(choice) = picked {
        out.push(Command::SleepTimer(choice));
        st.open = false;
    } else if close || dismissed {
        st.open = false;
    }
    if st.open && running.is_some() {
        ctx.request_repaint_after(Duration::from_secs(1));
    }
    if st.open || was_open {
        ctx.data_mut(|d| d.insert_temp(id, st));
    }
}

/// What the chip says now, while a timer runs (empty: not known how far
/// its end is; the moon alone then).
fn left_label(state: &ViewState) -> Option<String> {
    let s = state.player.sleep.as_ref()?;
    Some(s.left(&state.player, Instant::now()).map(|d| nikgob_core::i18n::screens::fmt_sleep_left(d.as_secs())).unwrap_or_default())
}

/// The chip's room in the row now (it grows in on a spring when a timer
/// starts and shrinks away when it ends): what a row lays out around it.
/// `collapsed`: the moon alone (the time in its tooltip), for a row short
/// of room.
pub fn chip_width(ui: &Ui, state: &ViewState, salt: &str, collapsed: bool) -> f32 {
    let (k, label) = presence(ui, state, salt);
    if k <= 0.0 { 0.0 } else { full_width(ui, &label, collapsed) * k + GAP * k.min(1.0) }
}

/// How far in the chip is (0 gone, 1 in, a little over on the spring) and
/// what it says (the last words while it leaves).
fn presence(ui: &Ui, state: &ViewState, salt: &str) -> (f32, String) {
    let id = Id::new(("md3e-sleep-chip", salt));
    let ctx = ui.ctx();
    let label = left_label(state);
    let last = ctx.data_mut(|d| {
        let last = d.get_temp_mut_or_insert_with(id.with("label"), String::new);
        if let Some(l) = &label {
            l.clone_into(last);
        }
        last.clone()
    });
    let motion = Theme::get(ctx).motion;
    let k = anim::f32(ctx, id.with("k"), if label.is_some() { 1.0 } else { 0.0 }, motion.fast_spatial);
    (k.max(0.0), last)
}

fn galley(ui: &Ui, text: &str, color: Color32) -> std::sync::Arc<egui::Galley> {
    let job = LayoutJob::single_section(text.to_owned(), TypeRole::LabelLarge.style().text_format(color));
    ui.painter().layout_job(job)
}

fn full_width(ui: &Ui, label: &str, collapsed: bool) -> f32 {
    if collapsed || label.is_empty() {
        CHIP_H
    } else {
        PAD + ICON + GAP + galley(ui, label, Color32::WHITE).size().x + PAD
    }
}

/// The chip of a running timer in `container` / `content` colours (the
/// player's own); a click opens the choices. Nothing while no timer runs
/// (once it has shrunk away). `collapsed`: the moon alone, the time left in
/// its tooltip ([`chip_width`]).
#[allow(clippy::too_many_arguments)]
pub fn chip(
    ui: &mut Ui,
    state: &ViewState,
    salt: &str,
    container: Color32,
    content: Color32,
    collapsed: bool,
    out: &mut Vec<Command>,
) {
    let (k, label) = presence(ui, state, salt);
    if k <= 0.001 && state.player.sleep.is_none() {
        return;
    }
    let ctx = ui.ctx().clone();
    // The time left changes by itself, paused or not.
    ctx.request_repaint_after(Duration::from_secs(1));
    let full = full_width(ui, &label, collapsed);
    let (slot, resp) = ui.allocate_exact_size(vec2(full * k + GAP * k.min(1.0), CHIP_H), Sense::click());
    let alpha = anim::fraction(&ctx, Id::new(("md3e-sleep-chip", salt, "a")), if state.player.sleep.is_some() { 1.0 } else { 0.0 }, Theme::get(&ctx).motion.fast_effects);
    // Grows from its centre; the room it takes follows the same spring.
    let scale = k.clamp(0.0, 1.2);
    let rect = Rect::from_center_size(slot.center(), vec2(full * scale, CHIP_H * scale.min(1.0)));
    let painter = ui.painter_at(slot.expand(4.0));
    let radii = Radii::all(CHIP_H / 2.0);
    paint::container(&painter, rect, radii, container.gamma_multiply(alpha), egui::Stroke::NONE);
    if !crate::suppress_hover(&ctx) && resp.hovered() {
        paint::state_layer(&painter, rect, radii, content, 0.08 * alpha);
    }
    let fg = content.gamma_multiply(alpha);
    if scale > 0.5 && (collapsed || label.is_empty()) {
        let icon = Rect::from_center_size(rect.center(), vec2(ICON, ICON));
        Icon::Bedtime.widget(true, fg, ICON).paint_at(ui, icon);
    } else if scale > 0.5 {
        let text = galley(ui, &label, fg);
        let left = rect.center().x - (ICON + GAP + text.size().x) / 2.0;
        let icon = Rect::from_min_size(egui::pos2(left, rect.center().y - ICON / 2.0), vec2(ICON, ICON));
        Icon::Bedtime.widget(true, fg, ICON).paint_at(ui, icon);
        painter.galley(egui::pos2(icon.right() + GAP, rect.center().y - text.size().y / 2.0), text, fg);
    }
    if state.player.sleep.is_none() {
        return;
    }
    let is_ramp = state.player.sleep.as_ref().is_some_and(|s| s.choice.is_ramp());
    let tip = if is_ramp && !label.is_empty() {
        format!("{}: {label}", nikgob_core::i18n::screens().sleep_ramp_label)
    } else if collapsed && !label.is_empty() {
        nikgob_core::i18n::screens::fmt_sleep_tip(&label)
    } else {
        menu_label().to_owned()
    };
    let resp = tooltip(resp, &tip, Some(KEY));
    if resp.clicked() {
        open_dialog(&ctx, state);
    }
    let _ = out;
}

#[cfg(test)]
mod tests {
    use super::*;
    use nikgob_view::SleepView;

    fn labels(rows: &[Row<SleepChoice>]) -> Vec<String> {
        rows.iter()
            .filter_map(|r| match r {
                Row::Item(_, item) => Some(item.label.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_choices_read_in_russian() {
        let album = SleepContext::Album;
        assert_eq!(choice_label(SleepChoice::Minutes(15), album), "15 минут");
        assert_eq!(choice_label(SleepChoice::Minutes(30), album), "30 минут");
        assert_eq!(choice_label(SleepChoice::Minutes(60), album), "1 час");
        assert_eq!(choice_label(SleepChoice::Minutes(90), album), "1,5 часа");
        assert_eq!(choice_label(SleepChoice::ContextEnd, album), "До конца альбома");
        assert_eq!(choice_label(SleepChoice::ContextEnd, SleepContext::Playlist), "До конца плейлиста");
    }

    #[test]
    fn off_only_while_a_timer_runs_and_the_ends_only_while_playing() {
        let mut state = ViewState::default();
        assert_eq!(labels(&rows(&state, |c| c)), ["15 минут", "30 минут", "45 минут", "1 час", "1,5 часа"]);
        state.player.current = Some(nikgob_view::TrackRow {
            id: nikgob_view::TrackId::new(),
            title: "Песня".into(),
            artist: "Кино".into(),
            album: None,
            release_id: None,
            artists: Default::default(),
            disc_no: 1,
            track_no: 1,
            duration: None,
            quality: None,
            source: None,
            has_local: true, recording_local: false,
            liked: false,
            cover: None,
            clip: false,
            in_library: true,
            temporary: false,
        });
        state.player.sleep = Some(SleepView { choice: SleepChoice::TrackEnd, deadline: None, after_current: Some(Duration::ZERO) });
        let rows = rows(&state, |c| c);
        let names = labels(&rows);
        assert_eq!(names[5..], ["До конца трека", "До конца очереди", "Выключить таймер"]);
        let picked = rows.iter().find_map(|r| match r {
            Row::Item(c, item) if item.selected => Some(*c),
            _ => None,
        });
        assert_eq!(picked, Some(SleepChoice::TrackEnd));
    }
}
