//! Главная: the worlds row on top (`worlds.rs`), then the shared Home
//! shelves laid out for the phone's width in a vertical list that scrolls
//! cleanly behind the floating mini-player capsule.

use egui::{Id, Margin, Rect, Sense, Stroke, Ui, UiBuilder, pos2, vec2};
use nikgob_core::i18n::{mobile_in, nav_in};
use nikgob_md3e::components::paint::{self, Radii};
use nikgob_md3e::screens::phone::PhonePages;
use nikgob_md3e::{Icon, Theme, TypeRole};
use nikgob_view::{Command, ViewState};

use crate::parts::{self, PageOut};
use crate::worlds::Worlds;
use crate::{PageFrame, text};

pub(crate) fn show(ui: &mut Ui, frame: PageFrame, shell: &mut PhonePages, worlds: &mut Worlds, state: &ViewState, out: &mut Vec<Command>) -> PageOut {
    let mut page = PageOut::default();
    let s = Theme::get(ui.ctx()).scheme;
    let loc = state.prefs.resolved_locale();
    let rect = frame.rect;
    let body_top = if !state.prefs.mobile_search_in_bar {
        let bar = parts::search_rect(rect, frame.top);
        if parts::search_bar(ui, bar, Id::new("phone-home-search"), loc) {
            page.search = true;
        }
        if let Some(r) = parts::header_shortcuts(ui, rect.right() - 16.0, bar.center().y, "phone-home-top") {
            page.nav = Some(r);
        }
        bar.bottom() + 4.0
    } else {
        let head = Rect::from_min_size(pos2(rect.left(), rect.top() + frame.top), vec2(rect.width(), 52.0));
        let style = TypeRole::TitleLarge.emphasized();
        let max_w = (head.width() - 32.0 - parts::HEADER_SHORTCUTS_W - 8.0).max(48.0);
        text::paint_line(ui, pos2(head.left() + 16.0, head.center().y - style.line_height * 0.5), nav_in(loc).home, style, s.on_surface, max_w);
        if let Some(r) = parts::header_shortcuts(ui, head.right() - 16.0, head.center().y, "phone-home-top") {
            page.nav = Some(r);
        }
        head.bottom()
    };
    let body = Rect::from_min_max(pos2(rect.left(), body_top), rect.max);
    let mut bui = ui.new_child(UiBuilder::new().max_rect(body).id_salt("phone-home-body"));
    bui.set_clip_rect(body.intersect(ui.clip_rect()));
    let drag = !nikgob_md3e::is_horizontal_drag(ui.ctx());
    let scroll_nav = crate::scroll_drag(&bui, "phone-home", frame.reset, drag)
        .show(&mut bui, |ui| {
            ui.add_space(6.0);
            if state.network_offline {
                offline_banner(ui, mobile_in(loc).offline_banner);
                ui.add_space(8.0);
            }
            let world = worlds.show(ui, state, out);
            if state.prefs.home_card_shown() && !state.home.worlds.is_empty() {
                ui.add_space(12.0);
            }
            // The column stays inset; the mix row reads this to scroll to
            // the screen's edges.
            ui.ctx().data_mut(|d| d.insert_temp(Id::new("phone-home-edges"), body));
            let clip = ui.clip_rect();
            let nav = egui::Frame::new()
                .inner_margin(Margin::symmetric(16, 0))
                .show(ui, |ui| {
                    ui.set_clip_rect(Rect::from_x_y_ranges(clip.x_range(), ui.clip_rect().y_range()));
                    shell.home(ui, state, out)
                })
                .inner;
            ui.add_space(24.0 + frame.bottom_pad);
            world.or(nav)
        })
        .inner;
    if page.nav.is_none() {
        page.nav = scroll_nav;
    }
    page
}

fn offline_banner(ui: &mut Ui, label: &str) {
    let s = Theme::get(ui.ctx()).scheme;
    let (slot, _) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::hover());
    let pill = Rect::from_min_size(pos2(slot.left() + 16.0, slot.top()), vec2((slot.width() - 32.0).max(96.0), 36.0));
    paint::container(ui.painter(), pill, Radii::all(18.0), s.secondary_container, Stroke::NONE);
    Icon::DownloadDone
        .widget(true, s.on_secondary_container, 18.0)
        .paint_at(ui, Rect::from_center_size(pos2(pill.left() + 22.0, pill.center().y), vec2(18.0, 18.0)));
    let style = TypeRole::LabelLarge.style();
    text::paint_line(
        ui,
        pos2(pill.left() + 38.0, pill.center().y - style.line_height * 0.5),
        label,
        style,
        s.on_secondary_container,
        (pill.width() - 52.0).max(32.0),
    );
}
