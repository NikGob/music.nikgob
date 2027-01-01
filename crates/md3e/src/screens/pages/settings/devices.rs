//! Mesh controls in Settings. Device management lives on the Mesh page.

use egui::{Align, Layout, Rect, Sense, Stroke, Ui, UiBuilder, pos2, vec2};
use nikgob_core::i18n;
use nikgob_view::{Command, KeepMasters, MeshView, Route, ViewState};

use super::super::PageState;
use super::super::mesh_ui;
use super::super::settings_help::{self, SettingId as Id};
use super::rows::{self, Note, group, row, row_note};
use crate::{
    Icon, Theme, TypeRole,
    components::{Button, Size, Style, Switch, anim, paint, paint::Radii},
};

/// Keep recent choices visible until the runtime publishes them.
#[derive(Default)]
pub(crate) struct DevicesState {
    enabled_sent: Option<(bool, f64)>,
    keep_sent: Option<(KeepMasters, f64)>,
}

const SENT_S: f64 = 3.0;

impl mesh_ui::MeshUi {
    /// A code as it is read out: «042 917».
    pub(crate) fn spaced_code(code: &str) -> String {
        if code.len() == 6 && code.is_ascii() { format!("{} {}", &code[..3], &code[3..]) } else { code.to_owned() }
    }
}

pub(super) fn show(ui: &mut Ui, state: &ViewState, pages: &mut PageState, out: &mut Vec<Command>) {
    let loc = rows::current_locale(ui.ctx());
    let m = &state.mesh;
    let now = anim::now(ui.ctx());
    let mem = &mut pages.net.devices;
    group(ui, i18n::settings_tabs_in(loc).g_devices);
    let on = enabled_shown(mem, m, now);
    enabled_row(ui, m, on, mem, now, out);
    if rows::item(ui, Id::MeshDevices, |ui| summary_card(ui, m, on)) == Some(true) {
        pages.pending_nav = Some(Route::Devices);
    }
    keep_masters_row(ui, m, mem, now, out);
    mesh_ui::overlays(ui, state, &mut pages.mesh, out);
}

fn summary(m: &MeshView, on: bool, loc: i18n::Locale) -> String {
    let t = i18n::mesh_in(loc);
    if !on {
        t.network_off.to_owned()
    } else if !m.running || !m.paired {
        t.network_unpaired.to_owned()
    } else {
        let online = 1 + m.nodes.iter().filter(|n| n.online).count();
        i18n::mesh::device_summary_in(loc, m.device_count(), online)
    }
}

fn summary_card(ui: &mut Ui, m: &MeshView, on: bool) -> bool {
    let s = Theme::get(ui.ctx()).scheme;
    let loc = rows::current_locale(ui.ctx());
    let t = i18n::mesh_in(loc);
    let (card, _) = ui.allocate_exact_size(vec2(ui.available_width(), 76.0), Sense::hover());
    paint::container(ui.painter(), card, Radii::all(20.0), s.surface_container, Stroke::NONE);

    let tile = Rect::from_center_size(card.left_center() + vec2(34.0, 0.0), vec2(40.0, 40.0));
    paint::container(ui.painter(), tile, Radii::all(12.0), s.primary_container, Stroke::NONE);
    Icon::SpeakerGroup.widget(false, s.on_primary_container, 24.0).paint_at(ui, tile.shrink(8.0));

    let mut end = ui.new_child(UiBuilder::new().max_rect(card.shrink(12.0)).layout(Layout::right_to_left(Align::Center)));
    let open = end.add(Button::new(i18n::common_in(loc).open).style(Style::Tonal).size(Size::S).id_salt("mesh-open"));
    settings_help::report_control(ui.ctx(), open.rect);
    let left = tile.right() + 12.0;
    let room = (open.rect.left() - left - 12.0).max(0.0);
    let title = mesh_ui::text_line(ui.painter(), t.mesh_network, TypeRole::TitleMedium, s.on_surface, room - settings_help::BTN - 8.0);
    let title_rect = Rect::from_min_size(pos2(left, card.center().y - 11.0 - title.size().y * 0.5), title.size());
    ui.painter().galley(title_rect.min, title, s.on_surface);
    settings_help::help_button_beside(ui, Id::MeshDevices, title_rect);
    let sub = mesh_ui::text_line(ui.painter(), &summary(m, on, loc), TypeRole::BodyMedium, s.on_surface_variant, room);
    ui.painter().galley(pos2(left, card.center().y + 11.0 - sub.size().y * 0.5), sub, s.on_surface_variant);
    open.clicked()
}

fn enabled_shown(mem: &mut DevicesState, m: &MeshView, now: f64) -> bool {
    match mem.enabled_sent {
        Some((v, at)) if v != m.enabled && now - at < SENT_S => v,
        _ => {
            mem.enabled_sent = None;
            m.enabled
        }
    }
}

/// «Удалять FLAC с ПК после бэкапа» («Подробно»): keep on PC, after one
/// backup elsewhere, after two.
fn keep_masters_row(ui: &mut Ui, m: &MeshView, mem: &mut DevicesState, now: f64, out: &mut Vec<Command>) {
    let shown = match mem.keep_sent {
        Some((k, at)) if k != m.keep_masters && now - at < SENT_S => k,
        _ => {
            mem.keep_sent = None;
            m.keep_masters
        }
    };
    let loc = super::rows::current_locale(ui.ctx());
    let note = i18n::settings_in(loc).mesh_keep_masters_note;
    row_note(ui, Id::MeshKeepMasters, Some(Note::Value(note)), |ui| {
        let labels = i18n::mesh::keep_masters_choices_in(loc);
        let at = KeepMasters::ALL.iter().position(|k| *k == shown).unwrap_or(0);
        let (pick, rects) = super::super::connected(ui, egui::Id::new("mesh-keep-masters"), &labels, at, &[]);
        settings_help::report_choices(ui.ctx(), rects);
        if let Some(n) = pick
            && n != at
        {
            mem.keep_sent = Some((KeepMasters::ALL[n], now));
            out.push(Command::MeshSetKeepMasters(KeepMasters::ALL[n]));
        }
    });
}

/// «Связь с устройствами»: the mesh on or off.
fn enabled_row(ui: &mut Ui, m: &MeshView, on: bool, mem: &mut DevicesState, now: f64, out: &mut Vec<Command>) {
    row(ui, Id::MeshEnabled, |ui| {
        let mut v = on;
        ui.add(Switch::new(&mut v).enabled(m.configurable).id_salt(("set-switch", Id::MeshEnabled)));
        if v != on {
            mem.enabled_sent = Some((v, now));
            out.push(Command::MeshSetEnabled(v));
        }
    });
}

#[cfg(test)]
mod tests {
    use nikgob_view::{MeshNearbyView, MeshNodeView};

    use super::*;

    #[test]
    fn codes_read_in_two_halves() {
        assert_eq!(mesh_ui::MeshUi::spaced_code("042917"), "042 917");
        assert_eq!(mesh_ui::MeshUi::spaced_code("42"), "42");
    }

    #[test]
    fn this_computer_goes_by_the_name_set_or_its_own() {
        let mut m = MeshView::default();
        assert_eq!(mesh_ui::this_name(&m), "Этот компьютер");
        m.this.name = "DESKTOP-1".into();
        assert_eq!(mesh_ui::this_name(&m), "DESKTOP-1");
        m.name_setting = "  ".into();
        assert_eq!(mesh_ui::this_name(&m), "DESKTOP-1", "a blank name set is no name");
        m.name_setting = "Кабинет".into();
        assert_eq!(mesh_ui::this_name(&m), "Кабинет");
    }

    fn view() -> ViewState {
        let mut state = ViewState::default();
        state.mesh.enabled = true;
        state.mesh.running = true;
        state.mesh.configurable = true;
        state.mesh.paired = true;
        state.mesh.nodes = vec![
            MeshNodeView { id: "pi".into(), name: "Raspberry Pi".into(), online: true, ..Default::default() },
            MeshNodeView { id: "phone".into(), name: "Phone".into(), ..Default::default() },
        ];
        state.mesh.nearby.push(MeshNearbyView { id: "tv".into(), name: "Nearby TV".into(), ..Default::default() });
        state
    }

    #[test]
    fn counts_include_this_computer_and_exclude_nearby_players() {
        let mut m = view().mesh;
        assert_eq!(summary(&m, true, i18n::Locale::Ru), "3 устройства · 2 в сети");
        assert_eq!(summary(&m, true, i18n::Locale::En), "3 devices · 2 online");
        assert_eq!(summary(&m, false, i18n::Locale::En), "Off");
        m.paired = false;
        assert_eq!(summary(&m, true, i18n::Locale::Ru), "Не подключено");
    }

    fn context() -> egui::Context {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        crate::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        crate::icons::install(&ctx);
        Theme::default().install(&ctx);
        ctx
    }

    #[test]
    fn the_summary_opens_mesh_without_listing_devices() {
        let ctx = context();
        let state = view();
        let mut pages = PageState::default();
        let mut out = Vec::new();
        let mut t = 0.0;
        let mut step = |events: Vec<egui::Event>| {
            t += 0.25;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 900.0))),
                time: Some(t),
                events,
                ..Default::default()
            };
            let mut done = ctx.run_ui(input, |ui| {
                rows::set_mode(ui.ctx(), rows::Mode { deep: true, dev: false, opacity: 1.0, stage: false });
                show(ui, &state, &mut pages, &mut out);
            });
            done.textures_delta.clear();
            for shape in done.shapes {
                if let egui::Shape::Text(txt) = shape.shape {
                    assert!(!matches!(txt.galley.text(), "Raspberry Pi" | "Nearby TV"));
                    assert_ne!(txt.galley.text(), i18n::mesh().add_device);
                }
            }
        };
        step(vec![]);
        let drawn = settings_help::drawn_rows(&ctx).1;
        assert_eq!(drawn.iter().map(|r| r.id).collect::<Vec<_>>(), [Id::MeshEnabled, Id::MeshDevices, Id::MeshKeepMasters]);
        let pos = drawn[1].control.expect("Open button").center();
        step(vec![egui::Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            step(vec![egui::Event::PointerButton {
                pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
            }]);
        }
        assert_eq!(pages.pending_nav, Some(Route::Devices));
        assert!(out.is_empty());
    }
}
