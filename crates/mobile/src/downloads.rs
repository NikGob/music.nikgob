//! Native mobile Downloads screen (`Route::Downloads`): clean two-tab layout
//! (`Active` | `History`) tailored for Spotify & YouTube downloads — without
//! desktop FLAC/Qobuz/Soulseek/Torrent/Seeding tabs.

use std::sync::Arc;

use egui::{Color32, Galley, Id, Rect, Sense, Stroke, Ui, UiBuilder, pos2, text::TextWrapping, vec2};
use nikgob_core::i18n::{Locale, common_in, downloads_in};
use nikgob_core::model::SourceId;
use nikgob_md3e::components::paint::{self, Radii};
use nikgob_md3e::components::{Button, Checkbox, IconButton, Size, Style, wavy_progress, wavy_progress_indeterminate};
use nikgob_md3e::{Icon, Theme, TypeRole, TypeStyle};
use nikgob_view::{
    Command, Confirm, ConfirmPick, DownloadsTab, Job, StorageView, ViewState, WishlistId, WishlistRow, WishlistSelect,
    WishlistStatus,
};

use crate::parts::{self, PageOut};
use crate::settings::segmented_bar;
use crate::{PageFrame, text};

const GROUP_END: f32 = 20.0;
const GROUP_INNER: f32 = 4.0;
const ROW_GAP: f32 = 3.0;
const ACTION_GAP: f32 = 12.0;
const ACTION_H: f32 = Size::S.height();
const PROGRESS_H: f32 = 22.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum Tab {
    #[default]
    Active,
    History,
}

#[derive(Default)]
pub(crate) struct Downloads {
    tab: Tab,
}

impl Downloads {
    pub(crate) fn set_tab(&mut self, tab: DownloadsTab) {
        self.tab = match tab {
            DownloadsTab::History => Tab::History,
            DownloadsTab::Active
            | DownloadsTab::Confirm
            | DownloadsTab::Wishlist
            | DownloadsTab::Seeding => Tab::Active,
        };
    }

    pub(crate) fn show(&mut self, ui: &mut Ui, frame: PageFrame, state: &ViewState, out: &mut Vec<Command>) -> PageOut {
        let mut page = PageOut::default();
        let rect = frame.rect;
        let s = Theme::get(ui.ctx()).scheme;
        let loc = state.prefs.resolved_locale();
        let words = downloads_in(loc);

        // Top bar: Back arrow + "Downloads" title.
        let head = Rect::from_min_size(pos2(rect.left(), rect.top() + frame.top), vec2(rect.width(), parts::BAR_H));
        let back_r = Rect::from_min_size(pos2(head.left() + 4.0, head.center().y - 24.0), vec2(48.0, 48.0));
        if parts::put(ui, back_r, IconButton::new(Icon::ArrowBack).id_salt("phone-dl-back")).clicked() {
            page.back = true;
        }
        let style = TypeRole::TitleLarge.emphasized();
        text::paint_line(
            ui,
            pos2(back_r.right() + 4.0, head.center().y - style.line_height * 0.5),
            words.title,
            style,
            s.on_surface,
            (head.right() - 16.0 - (back_r.right() + 4.0)).max(48.0),
        );

        let body = Rect::from_min_max(pos2(rect.left(), head.bottom()), rect.max);
        let mut bui = ui.new_child(UiBuilder::new().max_rect(body).id_salt("phone-dl-body"));
        bui.set_clip_rect(body.intersect(ui.clip_rect()));
        let drag = !nikgob_md3e::is_horizontal_drag(ui.ctx());
        let so = crate::scroll_drag(&bui, ("phone-downloads", self.tab), frame.reset, drag).show(&mut bui, |ui| {
            storage_card(ui, &state.downloads.storage, loc);

            // Clean full-width 2-segment bar: Active | History.
            ui.add_space(6.0);
            let (seg_slot, _) = ui.allocate_exact_size(vec2(ui.available_width(), 48.0), Sense::hover());
            let seg_rect = seg_slot.shrink2(vec2(16.0, 2.0));
            let active_idx = usize::from(self.tab == Tab::History);
            if let Some(picked) = segmented_bar(ui, "phone-dl-tabs", seg_rect, &[words.tab_active, words.tab_history], active_idx) {
                self.tab = if picked == 0 { Tab::Active } else { Tab::History };
            }
            ui.add_space(12.0);

            match self.tab {
                Tab::Active => show_active(ui, state, loc, out),
                Tab::History => show_history(ui, state, loc, out),
            }
            ui.add_space(24.0 + frame.bottom_pad);
        });
        parts::scroll_divider(ui, body, so.state.offset.y);
        page
    }
}

fn row_radii(i: usize, n: usize) -> Radii {
    let top = if i == 0 { GROUP_END } else { GROUP_INNER };
    let bottom = if i + 1 >= n { GROUP_END } else { GROUP_INNER };
    Radii([top, top, bottom, bottom])
}

fn storage_card(ui: &mut Ui, st: &StorageView, loc: Locale) {
    let Some(line) = st.line_in(loc) else { return };
    let s = Theme::get(ui.ctx()).scheme;
    let disk = match st.disks.as_slice() {
        [one] if one.total > 0 => Some(one.used_fraction()),
        _ => None,
    };
    let card_h = if disk.is_some() { 54.0 } else { 42.0 };
    let (slot, _) = ui.allocate_exact_size(vec2(ui.available_width(), card_h + 6.0), Sense::hover());
    let card = Rect::from_min_size(pos2(slot.left() + 16.0, slot.top() + 2.0), vec2((slot.width() - 32.0).max(64.0), card_h));
    paint::container(ui.painter(), card, Radii::all(18.0), s.surface_container, Stroke::NONE);

    let ts = TypeRole::BodyMedium.style();
    text::paint_line(
        ui,
        pos2(card.left() + 16.0, card.top() + 12.0),
        line,
        ts,
        s.on_surface_variant,
        (card.width() - 32.0).max(32.0),
    );
    if let Some(used) = disk {
        const BAR: f32 = 4.0;
        let bar = Rect::from_min_size(
            pos2(card.left() + 16.0, card.bottom() - 12.0 - BAR),
            vec2((card.width() - 32.0).max(32.0), BAR),
        );
        let x = bar.left() + bar.width() * used.clamp(0.0, 1.0);
        let active = if used >= 0.95 { s.error } else { s.primary };
        let round = egui::CornerRadius::same((BAR / 2.0) as u8);
        if used > 0.0 {
            let w = (x - bar.left()).max(BAR);
            ui.painter().rect_filled(Rect::from_min_size(bar.min, vec2(w, BAR)), round, active);
        }
        let track = x + 4.0;
        if track + BAR < bar.right() {
            let r = Rect::from_min_max(pos2(track, bar.top()), bar.max);
            ui.painter().rect_filled(r, round, s.secondary_container);
            ui.painter().circle_filled(pos2(bar.right() - BAR / 2.0, bar.center().y), BAR / 2.0, active);
        }
    }
}

fn wishlist_title(w: &WishlistRow) -> String {
    if w.artist.is_empty() {
        w.title.clone()
    } else {
        format!("{} — {}", w.artist, w.title)
    }
}

fn format_progress_percent(progress: f32) -> String {
    let pct = if progress.is_finite() {
        (progress.clamp(0.0, 1.0) * 100.0).round() as u32
    } else {
        0
    };
    format!("{pct}%")
}

// Transfer lines floor the percentage. Only the badge should show it when present.
fn progress_detail(detail: &str, has_badge: bool) -> String {
    if !has_badge || !detail.contains('%') {
        return detail.to_owned();
    }
    detail
        .split('·')
        .map(str::trim)
        .filter(|part| {
            !part.is_empty()
                && !part.strip_suffix('%').is_some_and(|n| {
                    let n = n.trim_end();
                    !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())
                })
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

fn progress_bar(
    ui: &mut Ui,
    card: Rect,
    width: f32,
    progress: Option<f32>,
    ui_salt: impl egui::AsId,
    bar_salt: impl egui::AsId,
) {
    let ink = Theme::get(ui.ctx()).scheme.primary;
    let left = card.left() + 16.0;
    let cy = card.bottom() - 18.0;
    let mut bar_w = width;
    if let Some(p) = progress {
        let label = text::line(ui, format_progress_percent(p), TypeRole::LabelSmall.emphasized(), ink, 48.0);
        let x = left + width - label.size().x;
        bar_w = (x - left - 8.0).max(1.0);
        ui.painter().galley(pos2(x, cy - label.size().y * 0.5), label, ink);
    }
    let rect = Rect::from_min_size(pos2(left, cy - 5.0), vec2(bar_w, 10.0));
    let mut bar = ui.new_child(UiBuilder::new().max_rect(rect).id_salt(ui_salt));
    if let Some(p) = progress {
        wavy_progress(&mut bar, bar_salt, p, bar_w);
    } else {
        wavy_progress_indeterminate(&mut bar, bar_w);
    }
}

fn find_retryable_wishlist(job: &Job, items: &[WishlistRow]) -> Option<WishlistId> {
    if job.error.is_none() {
        return None;
    }
    let is_retryable = |w: &&WishlistRow| {
        matches!(w.status, WishlistStatus::Failed | WishlistStatus::NoTorrent | WishlistStatus::Waiting)
    };
    items
        .iter()
        .filter(is_retryable)
        .find(|w| wishlist_title(w) == job.title)
        .or_else(|| {
            items
                .iter()
                .filter(is_retryable)
                .find(|w| !w.title.is_empty() && w.title == job.title)
        })
        .map(|w| w.id)
}

fn show_active(ui: &mut Ui, state: &ViewState, loc: Locale, out: &mut Vec<Command>) {
    let words = downloads_in(loc);
    let confirm_cards: Vec<&Confirm> = state.downloads.confirm.iter().filter(|c| c.answerable()).collect();
    let active_jobs = &state.downloads.active;

    let has_active_job_for = |w: &WishlistRow| {
        let full = wishlist_title(w);
        active_jobs
            .iter()
            .any(|j| j.title == full || (!w.title.is_empty() && j.title == w.title))
    };
    let has_confirm_card_for = |w: &WishlistRow| {
        let full = wishlist_title(w);
        confirm_cards
            .iter()
            .any(|c| c.title == full || (!w.title.is_empty() && c.title == w.title))
    };

    let mut wishlist_active: Vec<&WishlistRow> = Vec::new();
    let mut wishlist_failed: Vec<&WishlistRow> = Vec::new();
    for w in &state.downloads.wishlist.items {
        match w.status {
            WishlistStatus::Searching | WishlistStatus::New | WishlistStatus::Waiting => {
                wishlist_active.push(w);
            }
            WishlistStatus::Confirm => {
                if !has_confirm_card_for(w) {
                    wishlist_active.push(w);
                }
            }
            WishlistStatus::Downloading => {
                if !has_active_job_for(w) {
                    wishlist_active.push(w);
                }
            }
            WishlistStatus::Failed | WishlistStatus::NoTorrent => {
                wishlist_failed.push(w);
            }
            WishlistStatus::Done | WishlistStatus::Dismissed => {}
        }
    }

    let active_total = active_jobs.len() + wishlist_active.len();
    if confirm_cards.is_empty() && active_total == 0 && wishlist_failed.is_empty() {
        empty_state(ui, Icon::Download, words.nothing_downloading);
        return;
    }

    for (i, c) in confirm_cards.iter().enumerate() {
        confirm_card(ui, c, loc, out);
        if i + 1 < confirm_cards.len() {
            ui.add_space(8.0);
        }
    }
    if !confirm_cards.is_empty() && (active_total > 0 || !wishlist_failed.is_empty()) {
        ui.add_space(10.0);
    }

    for (i, j) in active_jobs.iter().enumerate() {
        job_card(ui, j, (i, active_total), true, loc, None, out);
    }
    for (k, w) in wishlist_active.iter().enumerate() {
        wishlist_active_card(ui, w, (active_jobs.len() + k, active_total), loc, out);
    }

    if !wishlist_failed.is_empty() {
        if active_total > 0 {
            ui.add_space(10.0);
        }
        let n_failed = wishlist_failed.len();
        for (i, w) in wishlist_failed.iter().enumerate() {
            wishlist_failed_card(ui, w, (i, n_failed), loc, out);
        }
    }
}

fn show_history(ui: &mut Ui, state: &ViewState, loc: Locale, out: &mut Vec<Command>) {
    let words = downloads_in(loc);
    let history = &state.downloads.history;
    if history.is_empty() {
        empty_state(ui, Icon::Check, words.history_empty);
        return;
    }
    let total = history.len();
    for (i, j) in history.iter().enumerate() {
        let retry_wid = find_retryable_wishlist(j, &state.downloads.wishlist.items);
        job_card(ui, j, (i, total), false, loc, retry_wid, out);
    }
}

fn confirm_card(ui: &mut Ui, c: &Confirm, loc: Locale, out: &mut Vec<Command>) {
    let s = Theme::get(ui.ctx()).scheme;
    let words = downloads_in(loc);
    let width = (ui.available_width() - 32.0).max(64.0);
    egui::Frame::NONE
        .outer_margin(egui::Margin::symmetric(16, 0))
        .fill(s.surface_container)
        .corner_radius(GROUP_END as u8)
        .inner_margin(egui::Margin::same(16))
        .show(ui, |ui| {
            ui.set_width((width - 32.0).max(48.0));
            ui.spacing_mut().item_spacing.y = 4.0;
            ui.add(egui::Label::new(TypeRole::TitleMedium.emphasized().rich(&c.title, s.on_surface)).wrap());
            if !c.origin.is_empty() {
                ui.add(egui::Label::new(TypeRole::BodySmall.style().rich(&c.origin, s.on_surface_variant)).wrap());
            }
            if !c.question.is_empty() {
                ui.add_space(4.0);
                ui.add(egui::Label::new(TypeRole::LabelLarge.style().rich(&c.question, s.on_surface_variant)).wrap());
            }
            ui.add_space(4.0);

            if let Some(pick) = &c.pick {
                confirm_pick_body(ui, c, pick, loc, out);
                return;
            }

            let key = Id::new(("phone-dl-cf-choice", c.id));
            let mut choice: usize = ui
                .ctx()
                .data(|m| m.get_temp(key))
                .unwrap_or_else(|| c.options.iter().position(|o| o.recommended).unwrap_or(0));
            if c.yes_no {
                for o in &c.options {
                    ui.add(egui::Label::new(TypeRole::TitleSmall.style().rich(&o.label, s.on_surface)).wrap());
                    if !o.detail.is_empty() {
                        ui.add(egui::Label::new(TypeRole::BodySmall.style().rich(&o.detail, s.on_surface_variant)).wrap());
                    }
                    ui.add_space(4.0);
                }
            } else {
                for (i, o) in c.options.iter().enumerate() {
                    let selected = choice == i;
                    let fill = if selected {
                        s.secondary_container.gamma_multiply(0.65)
                    } else {
                        s.surface_container_high.gamma_multiply(0.6)
                    };
                    let row = egui::Frame::NONE
                        .fill(fill)
                        .corner_radius(12)
                        .inner_margin(egui::Margin { left: 40, ..egui::Margin::same(10) })
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.set_min_height(28.0);
                            let title = TypeRole::TitleSmall.style().rich_para(&o.label, s.on_surface);
                            ui.add(egui::Label::new(title).wrap().selectable(false));
                            if o.recommended {
                                egui::Frame::NONE
                                    .fill(s.primary_container)
                                    .corner_radius(6)
                                    .inner_margin(egui::Margin::symmetric(6, 2))
                                    .show(ui, |ui| {
                                        let label = TypeRole::LabelSmall.emphasized().rich(words.recommended, s.on_primary_container);
                                        ui.add(egui::Label::new(label).selectable(false));
                                    });
                            }
                            if !o.detail.is_empty() {
                                let detail = TypeRole::BodySmall.style().rich_para(&o.detail, s.on_surface_variant);
                                ui.add(egui::Label::new(detail).wrap().selectable(false));
                            }
                        });
                    let rect = row.response.rect;
                    let center = pos2(rect.left() + 20.0, rect.top() + 20.0);
                    let ink = if selected { s.primary } else { s.on_surface_variant };
                    ui.painter().circle_stroke(center, 9.0, Stroke::new(2.0, ink));
                    if selected {
                        ui.painter().circle_filled(center, 5.0, ink);
                    }
                    let hit = ui.interact(rect, Id::new(("phone-dl-cf-row", c.id, i)), Sense::click());
                    hit.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::RadioButton, true, selected, &o.label));
                    if hit.clicked() {
                        choice = i;
                    }
                }
                ui.ctx().data_mut(|m| m.insert_temp(key, choice));
            }

            let accepted = if c.yes_no {
                (!c.options.is_empty()).then_some(0)
            } else {
                (choice < c.options.len()).then_some(choice)
            };
            ui.add_space(ACTION_GAP - ui.spacing().item_spacing.y);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                if ui
                    .add(
                        Button::new(c.accept_label.as_str())
                            .style(Style::Filled)
                            .size(Size::S)
                            .enabled(accepted.is_some())
                            .id_salt(("phone-dl-cf-ok", c.id)),
                    )
                    .clicked()
                    && let Some(option) = accepted
                {
                    out.push(Command::ConfirmChoice { id: c.id, option: Some(option) });
                }
                if !c.skip_label.is_empty()
                    && ui
                        .add(Button::new(c.skip_label.as_str()).style(Style::Text).size(Size::S).id_salt(("phone-dl-cf-skip", c.id)))
                        .clicked()
                {
                    out.push(Command::ConfirmChoice { id: c.id, option: None });
                }
            });
        });
}

fn confirm_pick_body(ui: &mut Ui, c: &Confirm, pick: &ConfirmPick, loc: Locale, out: &mut Vec<Command>) {
    let s = Theme::get(ui.ctx()).scheme;
    let key = Id::new(("phone-dl-cf-pick", c.id));
    let n = c.options.len().min(pick.sources.len());
    let sources = &pick.sources[..n];
    let stored: Vec<SourceId> = ui.ctx().data(|m| m.get_temp(key)).unwrap_or_default();
    let mut ticked: Vec<SourceId> = sources.iter().filter(|src| stored.contains(src)).copied().collect();

    if n > 1 {
        let all = ticked.len() == n;
        let mixed = !ticked.is_empty() && !all;
        let mut flag = all;
        let row = ui.horizontal(|ui| {
            let cb = ui.add(Checkbox::new(&mut flag).mixed(mixed).id_salt(("phone-dl-cf-pick-all", c.id)));
            ui.label(TypeRole::LabelLarge.style().rich(downloads_in(loc).select_all, s.on_surface));
            cb
        });
        let hit = ui.interact(row.response.rect, Id::new(("phone-dl-cf-pick-all-row", c.id)), Sense::click());
        if row.inner.changed() || hit.clicked() {
            ticked = if all { Vec::new() } else { sources.to_vec() };
        }
    }

    for (i, (o, src)) in c.options.iter().zip(sources).enumerate() {
        let on = ticked.contains(src);
        let mut flag = on;
        let row = ui.horizontal(|ui| {
            let cb = ui.add(Checkbox::new(&mut flag).id_salt(("phone-dl-cf-pick-box", c.id, i)));
            let w = (ui.available_width() - 4.0).max(32.0);
            ui.vertical(|ui| {
                ui.set_max_width(w);
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.add(egui::Label::new(TypeRole::TitleSmall.style().rich(&o.label, s.on_surface)).wrap());
                if !o.detail.is_empty() {
                    ui.add(egui::Label::new(TypeRole::BodySmall.style().rich(&o.detail, s.on_surface_variant)).wrap());
                }
            });
            cb
        });
        let hit = ui.interact(row.response.rect, Id::new(("phone-dl-cf-pick-row", c.id, i)), Sense::click());
        if row.inner.changed() || hit.clicked() {
            if on {
                ticked.retain(|x| x != src);
            } else {
                ticked.push(*src);
            }
        }
    }

    let ticked_now: Vec<SourceId> = sources.iter().filter(|src| ticked.contains(src)).copied().collect();
    let k = ticked_now.len();
    ui.add_space(ACTION_GAP - ui.spacing().item_spacing.y);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
        if ui
            .add(
                Button::new(ConfirmPick::words(&pick.accept, k))
                    .style(Style::Filled)
                    .size(Size::S)
                    .enabled(k > 0)
                    .id_salt(("phone-dl-cf-ok", c.id)),
            )
            .clicked()
            && k > 0
        {
            out.push(Command::ConfirmPicked { id: c.id, sources: ticked_now.clone(), accept: true });
            ticked.clear();
        }
        if ui
            .add(
                Button::new(ConfirmPick::words(&pick.skip, k))
                    .style(Style::Text)
                    .size(Size::S)
                    .enabled(k > 0)
                    .id_salt(("phone-dl-cf-skip", c.id)),
            )
            .clicked()
            && k > 0
        {
            out.push(Command::ConfirmPicked { id: c.id, sources: ticked_now.clone(), accept: false });
            ticked.clear();
        }
    });
    ui.ctx().data_mut(|m| m.insert_temp(key, ticked));
}

fn job_card(
    ui: &mut Ui,
    j: &Job,
    pos: (usize, usize),
    active: bool,
    loc: Locale,
    retry_wid: Option<WishlistId>,
    out: &mut Vec<Command>,
) {
    let s = Theme::get(ui.ctx()).scheme;
    let width = (ui.available_width() - 32.0).max(64.0);
    let cancel_room = if active && j.controllable { 48.0 } else { 0.0 };
    let text_w = (width - 32.0 - cancel_room).max(48.0);

    let mut sub = progress_detail(&j.subtitle, active && j.progress.is_some());
    for extra in [j.rate.as_deref(), j.eta.as_deref()].into_iter().flatten().filter(|v| !v.is_empty()) {
        if !sub.is_empty() {
            sub.push_str(" · ");
        }
        sub.push_str(extra);
    }
    let title_g = wrapped_lines(ui, &j.title, TypeRole::BodyLarge.emphasized(), s.on_surface, text_w, 2);
    let (detail_text, detail_color) = match &j.error {
        Some(err) => (err.as_str(), s.error),
        None => (sub.as_str(), s.on_surface_variant),
    };
    let detail_g = wrapped_lines(
        ui,
        detail_text,
        TypeRole::BodySmall.style(),
        detail_color,
        text_w,
        if !active || j.error.is_some() { 3 } else { 2 },
    );
    let has_bar = active && (j.progress.is_some() || !j.queued);
    let progress_h = if has_bar { PROGRESS_H } else { 0.0 };
    let show_retry = !active && j.error.is_some() && retry_wid.is_some();
    let retry_h = if show_retry { ACTION_GAP + ACTION_H } else { 0.0 };
    let detail_h = if detail_text.is_empty() { 0.0 } else { 3.0 + detail_g.size().y };
    let card_h = (14.0 + title_g.size().y + detail_h + progress_h + retry_h + 14.0).max(64.0);

    let (slot, _) = ui.allocate_exact_size(vec2(ui.available_width(), card_h + ROW_GAP), Sense::hover());
    let card = Rect::from_min_size(pos2(slot.left() + 16.0, slot.top()), vec2(width, card_h));
    paint::container(ui.painter(), card, row_radii(pos.0, pos.1), s.surface_container, Stroke::NONE);

    let tx = card.left() + 16.0;
    let ty = card.top() + 14.0;
    let detail_y = ty + title_g.size().y;
    ui.painter().galley(pos2(tx, ty), title_g, s.on_surface);
    if detail_h > 0.0 {
        ui.painter().galley(pos2(tx, detail_y + 3.0), detail_g, detail_color);
    }

    if active {
        if has_bar {
            progress_bar(ui, card, text_w, j.progress, ("phone-dl-prog", j.id), ("phone-dl-bar", j.id));
        }
        if j.controllable {
            let btn_r = Rect::from_center_size(pos2(card.right() - 28.0, card.center().y), vec2(48.0, 48.0));
            if parts::put(ui, btn_r, IconButton::new(Icon::Close).size(Size::S).id_salt(("phone-dl-cancel", j.id))).clicked() {
                out.push(Command::CancelJob(j.id));
            }
        }
    } else if show_retry
        && let Some(wid) = retry_wid
    {
        let act_rect = Rect::from_min_size(pos2(tx, detail_y + detail_h + ACTION_GAP), vec2(text_w, ACTION_H));
        let mut aui = ui.new_child(UiBuilder::new().max_rect(act_rect).id_salt(("phone-dl-hist-act", j.id)));
        aui.horizontal(|ui| {
            if ui
                .add(
                    Button::new(common_in(loc).retry)
                        .icon(Icon::Refresh)
                        .style(Style::Tonal)
                        .size(Size::S)
                        .id_salt(("phone-dl-hist-retry", j.id)),
                )
                .clicked()
            {
                out.push(Command::WishlistRetry(wid));
            }
        });
    }
}

fn wishlist_active_card(ui: &mut Ui, w: &WishlistRow, pos: (usize, usize), loc: Locale, out: &mut Vec<Command>) {
    let s = Theme::get(ui.ctx()).scheme;
    let width = (ui.available_width() - 32.0).max(64.0);
    let show_start = w.status == WishlistStatus::Waiting;
    let action_room = if show_start { 96.0 } else { 48.0 };
    let text_w = (width - 32.0 - action_room).max(48.0);
    let title = wishlist_title(w);
    let progress = if w.status == WishlistStatus::Downloading {
        w.transfer.and_then(|t| t.fraction())
    } else {
        None
    };
    let subtitle = match w.status {
        WishlistStatus::Searching => w.note.clone().unwrap_or_else(|| match loc {
            Locale::Ru => "Поиск на YouTube…".to_owned(),
            Locale::En => "Finding on YouTube…".to_owned(),
        }),
        WishlistStatus::New => w.note.clone().unwrap_or_else(|| match loc {
            Locale::Ru => "В очереди".to_owned(),
            Locale::En => "Queued".to_owned(),
        }),
        WishlistStatus::Waiting => w.note.clone().unwrap_or_else(|| match loc {
            Locale::Ru => "Ожидает загрузки".to_owned(),
            Locale::En => "Waiting to download".to_owned(),
        }),
        WishlistStatus::Confirm => w.note.clone().unwrap_or_else(|| match loc {
            Locale::Ru => "Ожидает подтверждения".to_owned(),
            Locale::En => "Waiting for confirmation".to_owned(),
        }),
        WishlistStatus::Downloading => w
            .transfer
            .map(|t| progress_detail(&t.line_in(loc, w.source.as_deref()), progress.is_some()))
            .or_else(|| w.note.clone())
            .unwrap_or_else(|| match loc {
                Locale::Ru => "Загрузка…".to_owned(),
                Locale::En => "Downloading…".to_owned(),
            }),
        _ => w.note.clone().unwrap_or_default(),
    };

    let has_bar = matches!(
        w.status,
        WishlistStatus::Searching | WishlistStatus::New | WishlistStatus::Downloading
    );
    let title_g = wrapped_lines(ui, title, TypeRole::BodyLarge.emphasized(), s.on_surface, text_w, 2);
    let sub_g = wrapped_lines(ui, subtitle, TypeRole::BodySmall.style(), s.on_surface_variant, text_w, 2);
    let progress_h = if has_bar { PROGRESS_H } else { 0.0 };
    let card_h = (14.0 + title_g.size().y + 3.0 + sub_g.size().y + progress_h + 14.0).max(if has_bar { 74.0 } else { 64.0 });

    let (slot, _) = ui.allocate_exact_size(vec2(ui.available_width(), card_h + ROW_GAP), Sense::hover());
    let card = Rect::from_min_size(pos2(slot.left() + 16.0, slot.top()), vec2(width, card_h));
    paint::container(ui.painter(), card, row_radii(pos.0, pos.1), s.surface_container, Stroke::NONE);

    let tx = card.left() + 16.0;
    let ty = card.top() + 14.0;
    ui.painter().galley(pos2(tx, ty), title_g.clone(), s.on_surface);
    ui.painter().galley(pos2(tx, ty + title_g.size().y + 3.0), sub_g, s.on_surface_variant);

    if has_bar {
        progress_bar(ui, card, text_w, progress, ("phone-dl-res-prog", w.id), ("phone-dl-res-bar", w.id));
    }

    if show_start {
        let start_r = Rect::from_center_size(pos2(card.right() - 28.0 - 48.0, card.center().y), vec2(48.0, 48.0));
        if parts::put(
            ui,
            start_r,
            IconButton::new(Icon::Download)
                .style(Style::Tonal)
                .size(Size::S)
                .id_salt(("phone-dl-wish-start", w.id)),
        )
        .clicked()
        {
            out.push(Command::WishlistDownload(WishlistSelect::Items(vec![w.id])));
        }
    }

    let cancel_r = Rect::from_center_size(pos2(card.right() - 28.0, card.center().y), vec2(48.0, 48.0));
    if parts::put(ui, cancel_r, IconButton::new(Icon::Close).size(Size::S).id_salt(("phone-dl-res-cancel", w.id))).clicked() {
        out.push(Command::WishlistDismiss(vec![w.id]));
    }
}

fn wishlist_failed_card(ui: &mut Ui, w: &WishlistRow, pos: (usize, usize), loc: Locale, out: &mut Vec<Command>) {
    let s = Theme::get(ui.ctx()).scheme;
    let words = downloads_in(loc);
    let width = (ui.available_width() - 32.0).max(64.0);
    let text_w = (width - 32.0).max(48.0);
    let title = wishlist_title(w);
    let err_text = w
        .note
        .as_deref()
        .filter(|n| !n.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| match (w.status, loc) {
            (WishlistStatus::NoTorrent, _) => words.chip_not_found.to_owned(),
            (_, Locale::Ru) => "Не удалось скачать".to_owned(),
            (_, Locale::En) => "Download failed".to_owned(),
        });

    let title_g = wrapped_lines(ui, title, TypeRole::BodyLarge.emphasized(), s.on_surface, text_w, 2);
    let err_g = wrapped_lines(ui, err_text, TypeRole::BodySmall.style(), s.error, text_w, 3);
    let card_h = 14.0 + title_g.size().y + 3.0 + err_g.size().y + ACTION_GAP + ACTION_H + 14.0;

    let (slot, _) = ui.allocate_exact_size(vec2(ui.available_width(), card_h + ROW_GAP), Sense::hover());
    let card = Rect::from_min_size(pos2(slot.left() + 16.0, slot.top()), vec2(width, card_h));
    paint::container(ui.painter(), card, row_radii(pos.0, pos.1), s.surface_container, Stroke::NONE);

    let tx = card.left() + 16.0;
    let ty = card.top() + 14.0;
    let err_y = ty + title_g.size().y + 3.0;
    let err_h = err_g.size().y;
    ui.painter().galley(pos2(tx, ty), title_g, s.on_surface);
    ui.painter().galley(pos2(tx, err_y), err_g, s.error);

    let act_rect = Rect::from_min_size(pos2(tx, err_y + err_h + ACTION_GAP), vec2(text_w, ACTION_H));
    let mut aui = ui.new_child(UiBuilder::new().max_rect(act_rect).id_salt(("phone-dl-fail-act", w.id)));
    aui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        if ui
            .add(
                Button::new(common_in(loc).retry)
                    .icon(Icon::Refresh)
                    .style(Style::Tonal)
                    .size(Size::S)
                    .id_salt(("phone-dl-wish-retry", w.id)),
            )
            .clicked()
        {
            out.push(Command::WishlistRetry(w.id));
        }
        if ui
            .add(
                Button::new(words.dont_download)
                    .style(Style::Text)
                    .size(Size::S)
                    .id_salt(("phone-dl-wish-dismiss", w.id)),
            )
            .clicked()
        {
            out.push(Command::WishlistDismiss(vec![w.id]));
        }
    });
}

fn wrapped_lines(ui: &Ui, text: impl Into<String>, style: TypeStyle, color: Color32, max_w: f32, max_rows: usize) -> Arc<Galley> {
    let mut job = style.job(text, color);
    job.wrap = TextWrapping {
        max_width: max_w.max(1.0),
        max_rows: max_rows.max(1),
        break_anywhere: false,
        overflow_character: Some('…'),
    };
    nikgob_md3e::typography::layout(ui.painter(), job)
}

fn empty_state(ui: &mut Ui, icon: Icon, message: &str) {
    let s = Theme::get(ui.ctx()).scheme;
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 200.0), Sense::hover());
    icon.widget(false, s.on_surface_variant, 48.0)
        .paint_at(ui, Rect::from_center_size(pos2(r.center().x, r.top() + 72.0), vec2(48.0, 48.0)));
    let g = text::centred(ui, message, TypeRole::TitleMedium.style(), s.on_surface_variant, (r.width() - 48.0).max(64.0), 2);
    ui.painter().galley(pos2(r.center().x, r.top() + 114.0), g, s.on_surface_variant);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mobile_downloads_only_exposes_active_and_history_tabs() {
        let mut dl = Downloads::default();
        assert_eq!(dl.tab, Tab::Active);
        dl.set_tab(DownloadsTab::History);
        assert_eq!(dl.tab, Tab::History);
        for legacy in [DownloadsTab::Active, DownloadsTab::Confirm, DownloadsTab::Wishlist, DownloadsTab::Seeding] {
            dl.set_tab(legacy);
            assert_eq!(dl.tab, Tab::Active);
        }
    }

    #[test]
    fn mobile_downloads_renders_active_jobs_and_emits_cancel_without_seeding_tabs() {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        nikgob_md3e::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        nikgob_md3e::icons::install(&ctx);
        Theme::default().install(&ctx);

        let mut dl = Downloads::default();
        let mut state = ViewState::default();
        state.prefs.language = nikgob_view::LangPref::En;
        state.downloads.active.push(Job {
            id: 42,
            title: "Кино — Группа крови".into(),
            subtitle: "YouTube · 39 MB of 42 MB · 92%".into(),
            progress: Some(39.0 / 42.0),
            rate: Some("62 KB/s".into()),
            eta: Some("50 s".into()),
            paused: false,
            queued: false,
            controllable: true,
            pausable: false,
            error: None,
            at: 1,
        });

        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(392.0, 852.0));
        let frame = PageFrame { rect: screen, top: 0.0, bottom_pad: 0.0, reset: false };
        let mut out = Vec::new();
        let mut t = 0.0;
        let mut step = |events: Vec<egui::Event>| {
            t += 0.1;
            let mut done = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), time: Some(t), events, ..Default::default() },
                |root| {
                    egui::CentralPanel::default().frame(egui::Frame::NONE).show(root, |ui| {
                        dl.show(ui, frame, &state, &mut out);
                    });
                },
            );
            done.textures_delta.clear();
            done.shapes
        };

        let shapes = step(Vec::new());
        let texts: Vec<String> = shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(txt) => Some(txt.galley.text().to_owned()),
                _ => None,
            })
            .collect();
        assert!(texts.iter().any(|x| x == "Active"), "{texts:?}");
        assert!(texts.iter().any(|x| x == "History"), "{texts:?}");
        assert!(texts.iter().any(|x| x == "YouTube · 39 MB of 42 MB · 62 KB/s · 50 s"), "{texts:?}");
        let percentages: Vec<_> = texts.iter().map(String::as_str).filter(|x| x.contains('%')).collect();
        assert_eq!(percentages, ["93%"]);
        assert!(!texts.iter().any(|x| x == "Seeding"), "no Seeding tab on mobile: {texts:?}");
        assert!(!texts.iter().any(|x| x == "Confirm"), "no Confirm tab on mobile: {texts:?}");
        assert!(!texts.iter().any(|x| x == "Wishlist"), "no Wishlist tab on mobile: {texts:?}");

        let title_rect = shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(txt) if txt.galley.text() == "Кино — Группа крови" => {
                    Some(txt.galley.rect.translate(txt.pos.to_vec2()))
                }
                _ => None,
            })
            .expect("active download job title");
        let cancel_pos = pos2(screen.right() - 16.0 - 28.0, title_rect.bottom() + 6.0);
        let click = |pos: egui::Pos2, pressed: bool| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        step(vec![egui::Event::PointerMoved(cancel_pos)]);
        step(vec![click(cancel_pos, true)]);
        step(vec![click(cancel_pos, false)]);
        assert!(out.contains(&Command::CancelJob(42)), "{out:?}");
    }

    fn test_ctx() -> egui::Context {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        nikgob_md3e::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        nikgob_md3e::icons::install(&ctx);
        Theme::default().install(&ctx);
        ctx
    }

    fn make_wish(n: u128, artist: &str, title: &str, status: WishlistStatus, note: Option<&str>) -> WishlistRow {
        WishlistRow {
            id: WishlistId(nikgob_core::model::Uuid::from_u128(n)),
            title: title.into(),
            artist: artist.into(),
            album: None,
            track: None,
            release: None,
            artist_id: None,
            status,
            scope: nikgob_view::WishlistScope::Track,
            origin: nikgob_view::WishlistOrigin::Manual,
            note: note.map(str::to_owned),
            next_try: None,
            attempts: 1,
            can_save_from_youtube: true,
            cover: None,
            transfer: None,
            confirm_files: false,
            missing: 0,
            has_copy: false,
            source: None,
            upgrade: None,
        }
    }

    fn click_at(
        ctx: &egui::Context,
        dl: &mut Downloads,
        frame: PageFrame,
        state: &ViewState,
        t: &mut f64,
        pos: egui::Pos2,
        out: &mut Vec<Command>,
    ) {
        let click = |pressed: bool| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        for events in [
            vec![egui::Event::PointerMoved(pos)],
            vec![click(true)],
            vec![click(false)],
        ] {
            *t += 0.1;
            let mut done = ctx.run_ui(
                egui::RawInput { screen_rect: Some(frame.rect), time: Some(*t), events, ..Default::default() },
                |root| {
                    egui::CentralPanel::default().frame(egui::Frame::NONE).show(root, |ui| {
                        dl.show(ui, frame, state, out);
                    });
                },
            );
            done.textures_delta.clear();
        }
    }

    #[test]
    fn format_progress_percent_rounds_and_clamps() {
        assert_eq!(format_progress_percent(0.0), "0%");
        assert_eq!(format_progress_percent(0.3), "30%");
        assert_eq!(format_progress_percent(0.996), "100%");
        assert_eq!(format_progress_percent(1.5), "100%");
        assert_eq!(format_progress_percent(-0.2), "0%");
        assert_eq!(format_progress_percent(f32::NAN), "0%");
    }

    #[test]
    fn progress_detail_only_removes_standalone_percentages_when_badged() {
        let detail = "Knaben · 39 МБ из 42 МБ · 92% · 62 КБ/с · 50 с";
        assert_eq!(progress_detail(detail, true), "Knaben · 39 МБ из 42 МБ · 62 КБ/с · 50 с");
        assert_eq!(progress_detail(detail, false), detail);
        assert_eq!(progress_detail("38%", true), "");
        assert_eq!(progress_detail("0% · starting", true), "starting");
        assert_eq!(progress_detail("100% Hits · mix 50%.flac · 100 %", true), "100% Hits · mix 50%.flac");
        assert_eq!(progress_detail("Checking 100% · 10 MB", true), "Checking 100% · 10 MB");
    }

    fn find_text_rect(shapes: &[egui::epaint::ClippedShape], needle: &str) -> Option<Rect> {
        shapes.iter().find_map(|s| match &s.shape {
            egui::Shape::Text(txt) if txt.galley.text() == needle => {
                Some(txt.galley.rect.translate(txt.pos.to_vec2()))
            }
            _ => None,
        })
    }

    #[test]
    fn mobile_downloads_active_surfaces_new_waiting_confirm_and_failed_wishlist_items() {
        let ctx = test_ctx();
        let mut dl = Downloads::default();
        let mut state = ViewState::default();
        state.prefs.language = nikgob_view::LangPref::En;
        let w_new = make_wish(1, "Kino", "Calm Night", WishlistStatus::New, None);
        let w_wait = make_wish(2, "Radiohead", "Nude", WishlistStatus::Waiting, None);
        let w_conf = make_wish(3, "Daft Punk", "Veridis Quo", WishlistStatus::Confirm, None);
        let w_fail = make_wish(4, "Burial", "Archangel", WishlistStatus::Failed, Some("Not found on YouTube"));
        let (id_new, id_wait, id_fail) = (w_new.id, w_wait.id, w_fail.id);
        let mut transfer = make_wish(5, "宇多田ヒカル", "Automatic", WishlistStatus::Downloading, None);
        transfer.source = Some("RuTracker".into());
        transfer.transfer = Some(nikgob_view::Transfer {
            phase: nikgob_view::TransferPhase::Going,
            done: 38,
            total: Some(100),
            bps: 0,
        });
        state.downloads.wishlist.items = vec![w_new, w_wait, w_conf, transfer, w_fail];

        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(392.0, 960.0));
        let frame = PageFrame { rect: screen, top: 0.0, bottom_pad: 0.0, reset: false };
        let mut out = Vec::new();
        let mut t = 0.0;
        let mut done = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), time: Some(0.1), ..Default::default() },
            |root| {
                egui::CentralPanel::default().frame(egui::Frame::NONE).show(root, |ui| {
                    dl.show(ui, frame, &state, &mut out);
                });
            },
        );
        done.textures_delta.clear();
        let texts: Vec<String> = done
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(txt) => Some(txt.galley.text().to_owned()),
                _ => None,
            })
            .collect();
        assert!(texts.iter().any(|x| x.contains("Calm Night")), "{texts:?}");
        assert!(texts.iter().any(|x| x.contains("Nude")), "{texts:?}");
        assert!(texts.iter().any(|x| x.contains("Veridis Quo")), "{texts:?}");
        assert!(texts.iter().any(|x| x.contains("Archangel")), "{texts:?}");
        assert!(texts.iter().any(|x| x.contains("Not found on YouTube")), "{texts:?}");
        assert!(texts.iter().any(|x| x.starts_with("RuTracker · ") && !x.contains('%')), "{texts:?}");
        assert!(texts.iter().any(|x| x == "38%"), "{texts:?}");
        assert!(!texts.iter().any(|x| x == "Nothing is downloading"), "{texts:?}");

        let wait_title = find_text_rect(&done.shapes, "Radiohead — Nude").expect("waiting title rect");
        let start_pos = pos2(screen.right() - 16.0 - 28.0 - 48.0, wait_title.bottom() + 6.0);
        click_at(&ctx, &mut dl, frame, &state, &mut t, start_pos, &mut out);
        assert!(out.contains(&Command::WishlistDownload(WishlistSelect::Items(vec![id_wait]))), "{out:?}");

        let retry_pos = find_text_rect(&done.shapes, "Retry").expect("failed retry button").center();
        click_at(&ctx, &mut dl, frame, &state, &mut t, retry_pos, &mut out);
        assert!(out.contains(&Command::WishlistRetry(id_fail)), "{out:?}");

        let dismiss_pos = find_text_rect(&done.shapes, "Don't download").expect("failed dismiss button").center();
        click_at(&ctx, &mut dl, frame, &state, &mut t, dismiss_pos, &mut out);
        assert!(out.contains(&Command::WishlistDismiss(vec![id_fail])), "{out:?}");

        let new_title = find_text_rect(&done.shapes, "Kino — Calm Night").expect("new title rect");
        let cancel_new_pos = pos2(screen.right() - 16.0 - 28.0, new_title.bottom() + 6.0);
        click_at(&ctx, &mut dl, frame, &state, &mut t, cancel_new_pos, &mut out);
        assert!(out.contains(&Command::WishlistDismiss(vec![id_new])), "{out:?}");
    }

    #[test]
    fn mobile_downloads_renders_confirm_cards_and_emits_confirm_choice() {
        let ctx = test_ctx();
        let scheme = nikgob_md3e::ColorScheme::baseline(false);
        Theme::new(scheme, false).install(&ctx);
        let mut dl = Downloads::default();
        dl.set_tab(DownloadsTab::Confirm);
        let mut state = ViewState::default();
        state.prefs.language = nikgob_view::LangPref::En;
        state.downloads.confirm.push(Confirm {
            id: 77,
            title: "Massive Attack — Mezzanine".into(),
            origin: "Wishlist".into(),
            question: "Which match?".into(),
            options: vec![
                nikgob_view::ConfirmOption {
                    label: "Mezzanine (1998)".into(),
                    detail: "YouTube".into(),
                    recommended: true,
                },
                nikgob_view::ConfirmOption {
                    label: "Mezzanine (Remastered)".into(),
                    detail: "FLAC".into(),
                    recommended: false,
                },
            ],
            skip_label: "Skip".into(),
            accept_label: "Download".into(),
            pick: None,
            yes_no: false,
        });

        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(360.0, 852.0));
        let frame = PageFrame { rect: screen, top: 0.0, bottom_pad: 0.0, reset: false };
        let mut out = Vec::new();
        let mut t = 0.1;
        let mut done = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), time: Some(t), ..Default::default() },
            |root| {
                egui::CentralPanel::default().frame(egui::Frame::NONE).show(root, |ui| {
                    dl.show(ui, frame, &state, &mut out);
                });
            },
        );
        done.textures_delta.clear();
        let title = find_text_rect(&done.shapes, "Mezzanine (1998)").expect("release");
        let badge = find_text_rect(&done.shapes, "Recommended").expect("recommendation");
        let detail = find_text_rect(&done.shapes, "YouTube").expect("source");
        assert!(title.bottom() < badge.top() && badge.bottom() < detail.top());
        let option = |index: usize| ctx.read_response(Id::new(("phone-dl-cf-row", 77_u64, index))).expect("option").rect;
        for (index, ink) in [scheme.primary, scheme.on_surface_variant].into_iter().enumerate() {
            let rect = option(index);
            assert!(rect.height() >= 48.0 && rect.right() <= screen.right() - 32.0);
            let ring = done.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Circle(c) if rect.contains(c.center) && c.stroke.color == ink && c.stroke.width >= 2.0 => Some(c),
                _ => None,
            }).expect("visible radio ring");
            let dot = done.shapes.iter().any(|s| matches!(&s.shape,
                egui::Shape::Circle(c) if c.center == ring.center && c.radius < ring.radius && c.fill == ink
            ));
            assert_eq!(dot, index == 0);
        }
        click_at(&ctx, &mut dl, frame, &state, &mut t, option(1).center(), &mut out);
        let ok_pos = find_text_rect(&done.shapes, "Download").expect("confirm accept button").center();
        click_at(&ctx, &mut dl, frame, &state, &mut t, ok_pos, &mut out);
        assert!(out.contains(&Command::ConfirmChoice { id: 77, option: Some(1) }), "{out:?}");
    }

    #[test]
    fn mobile_downloads_history_failed_entry_emits_retry_when_retryable() {
        let ctx = test_ctx();
        let mut dl = Downloads::default();
        dl.set_tab(DownloadsTab::History);
        let mut state = ViewState::default();
        state.prefs.language = nikgob_view::LangPref::En;
        let failed_wish = make_wish(99, "Aphex Twin", "Xtal", WishlistStatus::Failed, Some("Network timeout"));
        let wid = failed_wish.id;
        state.downloads.wishlist.items.push(failed_wish);
        state.downloads.history.push(Job {
            id: 501,
            title: "Aphex Twin — Xtal".into(),
            subtitle: "Saving from YouTube".into(),
            progress: Some(1.0),
            rate: None,
            eta: None,
            paused: false,
            queued: false,
            controllable: false,
            pausable: false,
            error: Some("Network timeout".into()),
            at: 100,
        });
        state.downloads.history.push(Job {
            id: 502,
            title: "Boards of Canada — Roygbiv".into(),
            subtitle: "Done · 100%".into(),
            progress: Some(1.0),
            rate: None,
            eta: None,
            paused: false,
            queued: false,
            controllable: false,
            pausable: false,
            error: None,
            at: 99,
        });

        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(392.0, 852.0));
        let frame = PageFrame { rect: screen, top: 0.0, bottom_pad: 0.0, reset: false };
        let mut out = Vec::new();
        let mut t = 0.1;
        let mut done = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), time: Some(t), ..Default::default() },
            |root| {
                egui::CentralPanel::default().frame(egui::Frame::NONE).show(root, |ui| {
                    dl.show(ui, frame, &state, &mut out);
                });
            },
        );
        done.textures_delta.clear();
        let retry_rects: Vec<Rect> = done
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(txt) if txt.galley.text() == "Retry" => {
                    Some(txt.galley.rect.translate(txt.pos.to_vec2()))
                }
                _ => None,
            })
            .collect();
        assert!(find_text_rect(&done.shapes, "Done · 100%").is_some());
        assert_eq!(retry_rects.len(), 1, "only the retryable failed history entry should show Retry");
        click_at(&ctx, &mut dl, frame, &state, &mut t, retry_rects[0].center(), &mut out);
        assert!(out.contains(&Command::WishlistRetry(wid)), "{out:?}");
    }
}
