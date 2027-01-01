//! Загрузки → «Хочу скачать»: stream tracks on
//! their way to a file (likes, «Скачать», imports). Filter chips by status
//! (their counts are the only numbers said), the grouping with «Скачать
//! все» and «Искать снова» on its line, the list grouped by album or by
//! artist. A row says in words only what holds it up (no coloured pills,
//! no status the chips say) and offers the one thing that helps now: «Скачать»,
//! «Проверить», or for a track nothing was found for «Искать снова ▾» (with
//! no source on, «Сохранить с YouTube ▾») with the ways to bring a file in
//! by hand. Dismissed items can come back. The list draws only the
//! rows on screen, so thousands of imported likes stay smooth.

use std::collections::HashMap;

use egui::{Id, Rect, Sense, Stroke, Ui, UiBuilder, pos2, vec2};
use nikgob_view::{
    Command, QueueOrigin, Route, Transfer, TransferPhase, ViewState, WishlistAttach, WishlistGroup, WishlistId,
    WishlistRow, WishlistScope, WishlistSelect, WishlistStatus as St,
};

use super::{Ask, PageState, connected, widgets};
use crate::{
    Icon, Theme, TypeRole,
    components::{
        Button, Card, FilterChip, IconButton, Leading, ListItem, LoadingIndicator, Menu, MenuItem, Radii, Size,
        SplitButton, Style, paint,
    },
    tokens::shape,
};

/// What the filter chips pick.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Filter {
    /// Everything not done and not dismissed.
    #[default]
    All,
    Waiting,
    Searching,
    Downloading,
    Confirm,
    NoTorrent,
    Done,
    Dismissed,
}

impl Filter {
    /// How many chips there are, whatever their words.
    const COUNT: usize = 8;

    /// The chips in `loc`'s words, in the order they are drawn.
    fn chips_in(loc: nikgob_core::i18n::Locale) -> [(Self, &'static str); Self::COUNT] {
        let s = nikgob_core::i18n::downloads_in(loc);
        [
            (Self::All, s.chip_all),
            (Self::Waiting, s.chip_waiting),
            (Self::Searching, s.chip_searching),
            (Self::Downloading, s.chip_downloading),
            (Self::Confirm, s.chip_confirm),
            (Self::NoTorrent, s.chip_not_found),
            (Self::Done, s.chip_done),
            (Self::Dismissed, s.chip_dismissed),
        ]
    }

    /// The chips in the active locale.
    fn chips() -> [(Self, &'static str); Self::COUNT] {
        Self::chips_in(nikgob_core::i18n::locale())
    }

    /// Without a download source nothing searches: what is queued waits
    /// with the rest («Ждут»), and «Ищу» stays away.
    fn takes(self, st: St, torrents: bool) -> bool {
        match self {
            Self::All => !matches!(st, St::Done | St::Dismissed),
            Self::Waiting => st == St::Waiting || (!torrents && matches!(st, St::New | St::Searching)),
            Self::Searching => torrents && matches!(st, St::New | St::Searching),
            Self::Downloading => st == St::Downloading,
            Self::Confirm => st == St::Confirm,
            Self::NoTorrent => matches!(st, St::NoTorrent | St::Failed),
            Self::Done => st == St::Done,
            Self::Dismissed => st == St::Dismissed,
        }
    }

    fn key() -> Id {
        Id::new("wish-filter")
    }
}

/// How many items each chip takes, counted once over the items: the chips
/// and the buttons say the same numbers.
struct Counts([usize; Filter::COUNT]);

impl Counts {
    fn of(items: &[WishlistRow], torrents: bool) -> Self {
        let mut n = [0; Filter::COUNT];
        for r in items {
            for (i, (f, _)) in Filter::chips().iter().enumerate() {
                n[i] += usize::from(f.takes(r.status, torrents));
            }
        }
        Self(n)
    }

    fn get(&self, f: Filter) -> usize {
        Filter::chips().iter().position(|(c, _)| *c == f).map_or(0, |i| self.0[i])
    }
}

/// What an item's supporting line says of its state: only what nothing
/// else on its row shows and what holds it up. The chips, its button
/// («Скачать», «Проверить», «Искать снова», «Вернуть») and its progress bar
/// say the rest.
fn status_text(r: &WishlistRow) -> Option<String> {
    // A file the library has, looked for in better quality: the runtime
    // words which file it is («MP3 128 · ищу lossless»).
    if let Some(u) = &r.upgrade {
        return Some(u.clone());
    }
    let d = nikgob_core::i18n::downloads();
    match r.status {
        // Waiting in a peer's queue or paused: the bar does not say it.
        St::Downloading => {
            let t = r.transfer.unwrap_or_default();
            matches!(t.phase, TransferPhase::Queued(_) | TransferPhase::Paused)
                .then(|| t.status_in(nikgob_core::i18n::locale(), r.source.as_deref()))
        }
        St::NoTorrent | St::Failed if r.has_copy => Some(
            r.note.clone().unwrap_or_else(|| {
                nikgob_core::i18n::status::fmt_wish_note_in(
                    nikgob_core::i18n::locale(),
                    nikgob_core::i18n::status::WishNote::HasCopy,
                )
                .to_owned()
            }),
        ),
        St::NoTorrent | St::Failed => Some(d.not_found.to_owned()),
        St::Done if r.missing > 0 => Some(nikgob_core::i18n::downloads::fmt_without_file_in(nikgob_core::i18n::locale(), r.missing)),
        _ => None,
    }
}

/// Which grouping the tab shows.
fn by_artist(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(Id::new("wish-by-artist"))).unwrap_or(false)
}

/// One line of the list: a group's head or an item (and the head it is
/// under).
enum Line<'a> {
    Head { g: &'a WishlistGroup, waiting: u32, open: Vec<WishlistId> },
    Item(&'a WishlistRow, Under),
}

impl Line<'_> {
    fn height(&self) -> f32 {
        match self {
            Line::Head { .. } => 56.0,
            Line::Item(..) => crate::components::list::TWO_LINE,
        }
    }
}

pub fn show(ui: &mut Ui, state: &ViewState, pages: &mut PageState, out: &mut Vec<Command>) -> Option<Route> {
    let s = Theme::get(ui.ctx()).scheme;
    let d = nikgob_core::i18n::downloads();
    let w = &state.downloads.wishlist;
    let torrents = w.can_search;
    if !w.loaded {
        ui.add(LoadingIndicator::new());
        return None;
    }
    if w.items.is_empty() {
        widgets::empty_state(ui, Icon::Download, d.nothing_yet, "", None);
        return None;
    }

    // Without any download source nothing downloads by itself: say it first.
    if !torrents {
        Card::filled().id_salt("wish-no-torrents").show(ui, |ui| {
            let w = ui.available_width();
            ui.set_width(w);
            if w < 440.0 {
                ui.vertical(|ui| {
                    ui.add(egui::Label::new(TypeRole::TitleSmall.style().rich_para(d.all_sources_off, s.on_surface)).wrap());
                    ui.add_space(8.0);
                    if ui.add(Button::new(d.where_from).icon(Icon::Settings).style(Style::Tonal).id_salt("wish-setup")).clicked() {
                        pages.open_setting(super::SettingId::DownloadSource(nikgob_view::SourceKey::Torrents));
                    }
                });
            } else {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;
                    if ui.add(Button::new(d.where_from).icon(Icon::Settings).style(Style::Tonal).id_salt("wish-setup")).clicked() {
                        pages.open_setting(super::SettingId::DownloadSource(nikgob_view::SourceKey::Torrents));
                    }
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.add(egui::Label::new(TypeRole::TitleSmall.style().rich_para(d.all_sources_off, s.on_surface)).wrap());
                    });
                });
            }
        });
        ui.add_space(12.0);
    }

    let by_id: HashMap<WishlistId, &WishlistRow> = w.items.iter().map(|r| (r.id, r)).collect();
    // One count for the chips and the buttons.
    let counts = Counts::of(&w.items, torrents);
    // What «Скачать все» starts.
    let waiting = if torrents { counts.get(Filter::Waiting) } else { 0 };
    // A source added since: what was not found is searched for in all of
    // them again.
    let missed = if torrents { counts.get(Filter::NoTorrent) } else { 0 };

    // Filter chips (the ones with something in them) and the grouping.
    let mut f: Filter = ui.ctx().data(|d| d.get_temp(Filter::key())).unwrap_or_default();
    if f != Filter::All && counts.get(f) == 0 {
        f = Filter::All;
    }
    let artist_view = by_artist(ui.ctx());
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
        for (chip, label) in Filter::chips() {
            let n = counts.get(chip);
            if n == 0 && chip != Filter::All {
                continue;
            }
            if ui.add(FilterChip::new(format!("{label} {n}"), f == chip).id_salt(("wish-chip", label))).clicked() {
                f = chip;
            }
        }
    });
    ui.ctx().data_mut(|d| d.insert_temp(Filter::key(), f));
    let grouped = !matches!(f, Filter::Done | Filter::Dismissed);
    // The grouping, and what starts the waiting items or searches again for
    // the missed ones. On narrow/phone widths stack into two rows so
    // «Search again (N)» never collides with «By artist».
    if grouped || waiting > 0 || missed > 0 {
        ui.add_space(8.0);
        let phone = crate::is_phone(ui.ctx());
        let narrow = phone || ui.available_width() < 460.0;
        let show_actions = |ui: &mut Ui, out: &mut Vec<Command>| {
            if waiting > 0
                && ui
                    .add(
                        Button::new(nikgob_core::i18n::downloads::fmt_download_all_in(nikgob_core::i18n::locale(), waiting))
                            .icon(Icon::Download)
                            .style(Style::Filled)
                            .id_salt("wish-all"),
                    )
                    .clicked()
            {
                out.push(Command::WishlistDownload(WishlistSelect::AllWaiting));
            }
            if missed > 0
                && ui
                    .add(
                        Button::new(nikgob_core::i18n::downloads::fmt_search_again_in(nikgob_core::i18n::locale(), missed))
                            .icon(Icon::Refresh)
                            .style(if waiting > 0 { Style::Tonal } else { Style::Filled })
                            .id_salt("wish-retry-all"),
                    )
                    .clicked()
            {
                out.push(Command::WishlistRetryAll);
            }
        };
        if narrow {
            if grouped {
                ui.horizontal(|ui| {
                    if let (Some(i), _) =
                        connected(ui, Id::new("wish-group"), &[d.by_album, d.by_artist], usize::from(artist_view), &[])
                    {
                        ui.ctx().data_mut(|d| d.insert_temp(Id::new("wish-by-artist"), i == 1));
                    }
                });
            }
            if waiting > 0 || missed > 0 {
                if grouped {
                    ui.add_space(8.0);
                }
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                    show_actions(ui, out);
                });
            }
        } else {
            ui.allocate_ui_with_layout(vec2(ui.available_width(), 40.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                if grouped
                    && let (Some(i), _) =
                        connected(ui, Id::new("wish-group"), &[d.by_album, d.by_artist], usize::from(artist_view), &[])
                {
                    ui.ctx().data_mut(|d| d.insert_temp(Id::new("wish-by-artist"), i == 1));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    show_actions(ui, out);
                });
            });
        }
    }
    ui.add_space(8.0);

    // The lines: group heads and their items (only what the chip takes).
    // Groups (including loose tracks) are ordered by their highest-priority
    // matching item in `w.items` so real missing requests always appear ahead
    // of background quality-upgrade misses (e.g. «FLAC не нашлось»).
    let mut lines: Vec<Line<'_>> = Vec::new();
    if grouped {
        let rank_by_id: HashMap<WishlistId, usize> =
            w.items.iter().enumerate().map(|(i, r)| (r.id, i)).collect();
        let groups = if artist_view { &w.by_artist } else { &w.by_album };
        let under = if artist_view { Under::Artist } else { Under::Album };
        let mut shown = std::collections::HashSet::new();
        let mut sections: Vec<(usize, &WishlistGroup, Vec<&WishlistRow>, Under)> = Vec::new();
        for g in groups {
            let mut rows: Vec<&WishlistRow> =
                g.items.iter().filter_map(|id| by_id.get(id).copied()).filter(|r| f.takes(r.status, torrents)).collect();
            if rows.is_empty() {
                continue;
            }
            rows.sort_by_key(|r| rank_by_id.get(&r.id).copied().unwrap_or(usize::MAX));
            let best = rank_by_id.get(&rows[0].id).copied().unwrap_or(usize::MAX);
            shown.extend(rows.iter().map(|r| r.id));
            sections.push((best, g, rows, under));
        }
        // Items no group took (no album or artist known).
        let mut rest: Vec<&WishlistRow> =
            w.items.iter().filter(|r| f.takes(r.status, torrents) && !shown.contains(&r.id)).collect();
        if !rest.is_empty() {
            rest.sort_by_key(|r| rank_by_id.get(&r.id).copied().unwrap_or(usize::MAX));
            let best = rank_by_id.get(&rest[0].id).copied().unwrap_or(usize::MAX);
            sections.push((best, &LOOSE, rest, Under::Nothing));
        }
        sections.sort_by_key(|(best, ..)| *best);
        for (_, g, rows, u) in sections {
            let waiting = rows.iter().filter(|r| r.status == St::Waiting).count() as u32;
            let open = rows.iter().map(|r| r.id).collect();
            lines.push(Line::Head { g, waiting, open });
            lines.extend(rows.into_iter().map(|r| Line::Item(r, u)));
        }
    } else {
        lines.extend(w.items.iter().filter(|r| f.takes(r.status, torrents)).map(|r| Line::Item(r, Under::Nothing)));
    }
    // Laid out at their heights; drawn only where they meet the viewport.
    let gap = 4.0;
    let mut tops = Vec::with_capacity(lines.len());
    let mut y = 0.0;
    for l in &lines {
        tops.push(y);
        y += l.height() + gap;
    }
    let width = ui.available_width();
    let (area, _) = ui.allocate_exact_size(vec2(width, y.max(0.0)), Sense::hover());
    let clip = ui.clip_rect();
    for (i, l) in lines.iter().enumerate() {
        let r = Rect::from_min_size(pos2(area.left(), area.top() + tops[i]), vec2(width, l.height()));
        if r.bottom() < clip.top() - 80.0 || r.top() > clip.bottom() + 80.0 {
            continue;
        }
        let mut child = ui.new_child(UiBuilder::new().max_rect(r).id_salt(("wish-line", i)));
        match l {
            Line::Head { g, waiting, open } => {
                group_head(&mut child, g, if torrents { *waiting } else { 0 }, open, artist_view, out);
            }
            Line::Item(row, under) => item(&mut child, row, *under, torrents, pages, out),
        }
    }
    None
}

/// The group of items without an album or artist.
static LOOSE: WishlistGroup = WishlistGroup {
    title: String::new(),
    subtitle: String::new(),
    release: None,
    artist: None,
    items: Vec::new(),
    waiting: 0,
};

/// An album's (or artist's) head: its name and, when several wait (and
/// torrents can fetch them), «Скачать N»; ⋮: the whole group, or none of it.
fn group_head(ui: &mut Ui, g: &WishlistGroup, waiting: u32, open: &[WishlistId], artist_view: bool, out: &mut Vec<Command>) {
    let s = Theme::get(ui.ctx()).scheme;
    let d = nikgob_core::i18n::downloads();
    let more_word = nikgob_core::i18n::common().more;
    let salt = (&g.title, &g.subtitle, open.len());
    ui.allocate_ui_with_layout(vec2(ui.available_width(), 56.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        // The rows' side padding: their ⋮ and this one in one column.
        ui.add_space(16.0);
        let more = ui.add(IconButton::new(Icon::MoreVert).size(Size::Xs).tooltip(more_word).id_salt(("wish-group-more", salt)));
        let select = || match (artist_view, g.release, g.artist) {
            (false, Some(r), _) => WishlistSelect::Album(r),
            (true, _, Some(a)) => WishlistSelect::Artist(a),
            _ => WishlistSelect::Items(open.to_vec()),
        };
        let download_all = nikgob_core::i18n::downloads::fmt_download_all_in(nikgob_core::i18n::locale(), waiting as usize);
        // Nothing waiting: nothing to download from here.
        let mut menu = Menu::new(("wish-group-menu", salt)).align_right(true);
        if waiting > 0 {
            menu = menu.item(MenuItem::new(download_all.clone()).icon(Icon::Download)).divider();
        }
        let picked = menu.item(MenuItem::new(d.dismiss_group).icon(Icon::Block)).attach(&more);
        match picked.map(|k| if waiting > 0 { k } else { k + 1 }) {
            Some(0) => out.push(Command::WishlistDownload(select())),
            Some(1) => out.push(Command::WishlistDismiss(open.to_vec())),
            _ => {}
        }
        // One waiting item has its own button: no second one here.
        if waiting >= 2
            && ui
                .add(
                    Button::new(download_all)
                        .icon(Icon::Download)
                        .style(Style::Tonal)
                        .size(Size::S)
                        .id_salt(("wish-group-dl", salt)),
                )
                .clicked()
        {
            out.push(Command::WishlistDownload(select()));
        }
        // Allocate title + subtitle in the remaining width so long names truncate cleanly.
        let left_w = ui.available_width().max(40.0);
        ui.allocate_ui_with_layout(vec2(left_w, 56.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.set_max_width(left_w);
            let title = if g.title.is_empty() { d.loose_tracks } else { g.title.as_str() };
            let mut job = TypeRole::TitleMedium.style().job(title, s.on_surface);
            if !g.subtitle.is_empty() {
                job.append(
                    &format!(" · {}", g.subtitle),
                    0.0,
                    TypeRole::BodyMedium.style().text_format(s.on_surface_variant),
                );
            }
            ui.add(egui::Label::new(job).truncate());
        });
    });
}

/// The head a row is drawn under: what it says need not be said again.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Under {
    Album,
    Artist,
    Nothing,
}

/// One item: cover, title, what it is (less what its head says) and where
/// it is, the one action that helps now, ⋮ for the rest. Double click
/// plays it.
fn item(ui: &mut Ui, r: &WishlistRow, under: Under, torrents: bool, pages: &mut PageState, out: &mut Vec<Command>) {
    let id = r.id;
    let d = nikgob_core::i18n::downloads();
    let more_word = nikgob_core::i18n::common().more;
    let album = r.album.as_deref().filter(|a| !a.is_empty());
    let what = match (under, r.scope, album) {
        (Under::Album, WishlistScope::Album, _) => d.whole_album.to_owned(),
        (Under::Album, ..) => String::new(),
        (Under::Artist, WishlistScope::Album, _) => d.album.to_owned(),
        (Under::Artist, _, Some(a)) => a.to_owned(),
        (Under::Artist, _, None) => String::new(),
        (Under::Nothing, WishlistScope::Album, _) => format!("{} · {}", d.album, r.artist),
        (Under::Nothing, _, Some(a)) => format!("{} · {a}", r.artist),
        (Under::Nothing, _, None) => r.artist.clone(),
    };
    let line = match status_text(r) {
        Some(status) if what.is_empty() => status,
        Some(status) => format!("{what} · {status}"),
        None => what,
    };
    let phone = crate::is_phone(ui.ctx());
    let compact = phone || ui.available_width() < 520.0;
    let mut more = None;
    let mut split: Option<SplitPick> = None;
    let mut li = ListItem::new(&r.title);
    if !line.is_empty() {
        li = li.supporting(line);
    }
    let o = li
        .leading(Leading::Image(
            r.cover.as_ref().map(|c| c.uri()),
            if r.scope == WishlistScope::Album { Icon::Album } else { Icon::MusicNote },
        ))
        .muted(r.status == St::Dismissed)
        .trailing(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if r.status != St::Dismissed {
                    more = Some(ui.add(IconButton::new(Icon::MoreVert).size(Size::Xs).tooltip(more_word).id_salt(("wish-more", id))));
                }
                let can_save = r.can_save_from_youtube && !r.has_copy;
                match r.status {
                    St::Waiting if torrents => {
                        if can_save && compact {
                            let o = SplitButton::new(("wish-wait-split", id), d.download)
                                .size(Size::S)
                                .style(Style::Tonal)
                                .item(MenuItem::new(d.save_from_youtube).icon(Icon::Download))
                                .trigger_tooltip(d.other_ways)
                                .show(ui);
                            if o.main.clicked() {
                                out.push(Command::WishlistDownload(WishlistSelect::Items(vec![id])));
                            }
                            if o.picked == Some(0) {
                                out.push(Command::WishlistSaveFromYoutube(id));
                            }
                        } else {
                            if ui.add(Button::new(d.download).style(Style::Tonal).size(Size::S).id_salt(("wish-dl", id))).clicked() {
                                out.push(Command::WishlistDownload(WishlistSelect::Items(vec![id])));
                            }
                            if can_save {
                                save_button(ui, id, false, Style::Outlined, out);
                            }
                        }
                    }
                    St::Waiting | St::New | St::Searching if can_save => {
                        save_button(ui, id, compact, Style::Tonal, out);
                    }
                    St::Confirm => {
                        if ui.add(Button::new(d.check).style(Style::Tonal).size(Size::S).id_salt(("wish-confirm", id))).clicked() {
                            pages.downloads_tab = super::downloads::tab_index(nikgob_view::DownloadsTab::Confirm);
                        }
                    }
                    St::Downloading => progress(ui, r.transfer.unwrap_or_default()),
                    St::NoTorrent | St::Failed => {
                        // When YouTube can save the audio, offer it directly as
                        // the primary action with «Искать снова» in the menu.
                        let save = can_save;
                        if phone {
                            // On narrow phone rows keep the trailing action compact
                            // so track titles aren't truncated to 4–5 characters;
                            // secondary options live in the adjacent ⋮ menu.
                            let icon = if save { Icon::Download } else { Icon::Refresh };
                            let tip = if save { d.save_from_youtube } else { d.search_again };
                            if ui
                                .add(
                                    IconButton::new(icon)
                                        .style(Style::Tonal)
                                        .size(Size::S)
                                        .tooltip(tip)
                                        .id_salt(("wish-phone-act", id)),
                                )
                                .clicked()
                            {
                                out.push(if save { Command::WishlistSaveFromYoutube(id) } else { Command::WishlistRetry(id) });
                            }
                        } else {
                            let main = if save {
                                if compact { "YouTube" } else { d.save_from_youtube }
                            } else {
                                d.search_again
                            };
                            let mut btn = SplitButton::new(("wish-split", id), main).size(Size::S).style(Style::Tonal);
                            if save {
                                btn = btn.icon(Icon::Download);
                            }
                            let mut split_acts = Vec::new();
                            btn = btn.item(MenuItem::new(d.own_torrent).icon(Icon::AttachFile));
                            split_acts.push(SplitPick::Torrent);
                            btn = btn.item(MenuItem::new(d.magnet_link).icon(Icon::Link));
                            split_acts.push(SplitPick::Magnet);
                            btn = btn.item(MenuItem::new(d.own_file).icon(Icon::UploadFile));
                            split_acts.push(SplitPick::File);
                            btn = btn.item(MenuItem::new(d.album_folder).icon(Icon::Folder));
                            split_acts.push(SplitPick::Folder);
                            if save {
                                btn = btn.item(MenuItem::new(d.search_again).icon(Icon::Refresh));
                                split_acts.push(SplitPick::Retry);
                            } else {
                                btn = btn.item(MenuItem::new(d.save_from_youtube).icon(Icon::Download).enabled(can_save));
                                split_acts.push(SplitPick::Youtube);
                            }
                            btn = btn
                                .item(MenuItem::new(d.dont_download).icon(Icon::Block))
                                .trigger_tooltip(d.other_ways);
                            split_acts.push(SplitPick::Dismiss);
                            let o = btn.show(ui);
                            if o.main.clicked() {
                                out.push(if save { Command::WishlistSaveFromYoutube(id) } else { Command::WishlistRetry(id) });
                            }
                            split = o.picked.and_then(|k| split_acts.get(k).copied());
                        }
                    }
                    St::Dismissed => {
                        let back = ui.add(Button::new(d.restore).style(Style::Text).size(Size::S).id_salt(("wish-restore", id)));
                        if back.clicked() {
                            out.push(Command::WishlistRestore(vec![id]));
                        }
                    }
                    _ => {}
                }
            });
        })
        .id_salt(("wish-row", id))
        .show(ui);
    if o.response.double_clicked() {
        match (r.track, r.release) {
            (Some(t), _) if r.scope == WishlistScope::Track => out.push(Command::PlayTracks {
                tracks: vec![t],
                start: 0,
                context: QueueOrigin::Wishlist,
            }),
            (_, Some(rel)) => out.push(Command::PlayRelease { id: rel, start: None, shuffle: false }),
            (Some(t), None) => out.push(Command::PlayTracks { tracks: vec![t], start: 0, context: QueueOrigin::Wishlist }),
            _ => {}
        }
    }
    match split {
        Some(SplitPick::Torrent) => attach_pick(3, r, pages, out),
        Some(SplitPick::Magnet) => attach_pick(4, r, pages, out),
        Some(SplitPick::File) => attach_pick(5, r, pages, out),
        Some(SplitPick::Folder) => attach_pick(6, r, pages, out),
        Some(SplitPick::Retry) => out.push(Command::WishlistRetry(id)),
        Some(SplitPick::Youtube) => out.push(Command::WishlistSaveFromYoutube(id)),
        Some(SplitPick::Dismiss) => out.push(Command::WishlistDismiss(vec![id])),
        None => {}
    }
    let menu = |key: &str| {
        let (menu, acts) = widgets::menu_of((key, id), wish_rows(r, phone));
        (menu.align_right(true), acts)
    };
    let mut picked = more.as_ref().and_then(|m| {
        let (menu, acts) = menu("wish-menu");
        menu.attach(m).and_then(|k| acts.get(k).copied())
    });
    if r.status != St::Dismissed && !Menu::context_idle(&o.response, ("wish-ctx", id)) {
        let (menu, acts) = menu("wish-ctx");
        picked = picked.or_else(|| menu.context_menu(&o.response).and_then(|k| acts.get(k).copied()));
    }
    match picked {
        Some(WishAct::Download) => out.push(Command::WishlistDownload(WishlistSelect::Items(vec![id]))),
        Some(WishAct::Retry) => out.push(Command::WishlistRetry(id)),
        Some(WishAct::Album) => {
            if let Some(rel) = r.release {
                out.push(Command::DownloadRelease(rel));
            }
        }
        Some(WishAct::Youtube) => out.push(Command::WishlistSaveFromYoutube(id)),
        Some(WishAct::Torrent) => attach_pick(3, r, pages, out),
        Some(WishAct::Magnet) => attach_pick(4, r, pages, out),
        Some(WishAct::File) => attach_pick(5, r, pages, out),
        Some(WishAct::Folder) => attach_pick(6, r, pages, out),
        Some(WishAct::Dismiss) => out.push(Command::WishlistDismiss(vec![id])),
        None => {}
    }
}

/// What a split button's dropdown pick does on `St::NoTorrent | St::Failed`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SplitPick {
    Torrent,
    Magnet,
    File,
    Folder,
    Retry,
    Youtube,
    Dismiss,
}

/// What a wishlist row's ⋮ does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WishAct {
    Download,
    Retry,
    Album,
    Youtube,
    Torrent,
    Magnet,
    File,
    Folder,
    Dismiss,
}

/// A wishlist row's ⋮: what its status allows (nothing greyed: what
/// cannot work now is not there) │ the hand-made ways in │ «Не качать».
/// Desktop-only `rfd` file/folder pickers are omitted on phone.
fn wish_rows(r: &WishlistRow, phone: bool) -> Vec<widgets::Row<WishAct>> {
    use WishAct as A;
    use widgets::Row;
    let d = nikgob_core::i18n::downloads();
    let mut rows = Vec::new();
    if matches!(r.status, St::Waiting | St::NoTorrent | St::Failed) {
        rows.push(Row::Item(A::Download, MenuItem::new(d.download).icon(Icon::Download)));
    }
    if r.status != St::Downloading {
        rows.push(Row::Item(A::Retry, MenuItem::new(d.search_again).icon(Icon::Refresh)));
    }
    if r.scope == WishlistScope::Track && r.release.is_some() {
        rows.push(Row::Item(A::Album, MenuItem::new(d.download_album).icon(Icon::Album)));
    }
    rows.push(Row::Divider);
    if r.can_save_from_youtube && !r.has_copy {
        rows.push(Row::Item(A::Youtube, MenuItem::new(d.save_from_youtube).icon(Icon::Download)));
    }
    if !phone {
        rows.push(Row::Item(A::Torrent, MenuItem::new(d.own_torrent).icon(Icon::AttachFile)));
    }
    rows.push(Row::Item(A::Magnet, MenuItem::new(d.magnet_link).icon(Icon::Link)));
    if !phone {
        rows.push(Row::Item(A::File, MenuItem::new(d.own_file).icon(Icon::UploadFile)));
        rows.push(Row::Item(A::Folder, MenuItem::new(d.album_folder).icon(Icon::Folder)));
    }
    rows.push(Row::Divider);
    rows.push(Row::Item(A::Dismiss, MenuItem::new(d.dont_download).icon(Icon::Block)));
    rows
}

/// The hand-made ways in: 3 .torrent, 4 magnet, 5 file, 6 folder, 8
/// dismiss (the split button's menu maps onto these from 0).
fn attach_pick(i: usize, r: &WishlistRow, pages: &mut PageState, out: &mut Vec<Command>) {
    let id = r.id;
    let d = nikgob_core::i18n::downloads();
    match i {
        3 => super::dialogs::file(
            |dlg| dlg.set_title(d.torrent_dialog_title).add_filter(d.torrent_filter, &["torrent"]),
            move |f| Command::WishlistAttach { item: id, what: WishlistAttach::TorrentFile(f) },
            out,
        ),
        4 => pages.open_ask(Ask::WishMagnet(id)),
        5 => super::dialogs::files(
            |dlg| {
                dlg.set_title(d.track_file_dialog_title)
                    .add_filter(d.music_filter, &["flac", "wav", "alac", "aiff", "mp3", "m4a", "ogg", "opus"])
            },
            move |files| Command::WishlistAttach { item: id, what: WishlistAttach::Files(files) },
            out,
        ),
        6 => super::dialogs::folder(
            |dlg| dlg.set_title(d.album_folder_dialog_title),
            move |dir| Command::WishlistAttach { item: id, what: WishlistAttach::Folder(dir) },
            out,
        ),
        7 => out.push(Command::WishlistRetry(id)),
        8 => out.push(Command::WishlistDismiss(vec![id])),
        _ => {}
    }
}

/// «Сохранить с YouTube» right on the row. On compact/phone widths renders a
/// compact tonal icon button so long track titles remain readable.
fn save_button(ui: &mut Ui, id: WishlistId, compact: bool, style: Style, out: &mut Vec<Command>) {
    let d = nikgob_core::i18n::downloads();
    let clicked = if compact {
        ui.add(
            IconButton::new(Icon::Download)
                .style(style)
                .size(Size::S)
                .tooltip(d.save_from_youtube)
                .id_salt(("wish-yt", id)),
        )
        .clicked()
    } else {
        ui.add(Button::new(d.save_from_youtube).icon(Icon::Download).style(style).size(Size::S).id_salt(("wish-yt", id)))
            .on_hover_text(d.save_from_youtube_hint)
            .clicked()
    };
    if clicked {
        out.push(Command::WishlistSaveFromYoutube(id));
    }
}

/// A thin bar of the item's download: filled as far as its bytes (the
/// percent its line says), none while it waits in a peer's queue, a moving
/// piece while how much is not known yet.
fn progress(ui: &mut Ui, t: Transfer) {
    let s = Theme::get(ui.ctx()).scheme;
    let (rect, _) = ui.allocate_exact_size(vec2(96.0, 24.0), Sense::hover());
    if matches!(t.phase, TransferPhase::Queued(_)) {
        return;
    }
    let bar = Rect::from_center_size(rect.center(), vec2(rect.width(), 4.0));
    paint::container(ui.painter(), bar, Radii::all(shape::FULL), s.secondary_container, Stroke::NONE);
    match t.percent() {
        Some(p) => {
            let fill = Rect::from_min_size(bar.min, vec2(bar.width() * f32::from(p.min(100)) / 100.0, bar.height()));
            if fill.width() > 0.5 {
                paint::container(ui.painter(), fill, Radii::all(shape::FULL), s.primary, Stroke::NONE);
            }
        }
        None => {
            // Not known yet: a short piece moving along.
            let t = ui.ctx().input(|i| i.time) as f32;
            let x = (t * 0.6).fract() * (bar.width() - 24.0);
            let fill = Rect::from_min_size(pos2(bar.left() + x, bar.top()), vec2(24.0, bar.height()));
            paint::container(ui.painter(), fill, Radii::all(shape::FULL), s.primary, Stroke::NONE);
            ui.ctx().request_repaint();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nikgob_view::WishlistOrigin;

    fn row(n: u128, status: St, scope: WishlistScope) -> WishlistRow {
        WishlistRow {
            id: WishlistId(nikgob_core::model::Uuid::from_u128(n)),
            title: format!("t{n}"),
            artist: "a".into(),
            album: None,
            track: None,
            release: None,
            artist_id: None,
            status,
            scope,
            origin: WishlistOrigin::Like,
            note: None,
            next_try: None,
            attempts: 0,
            can_save_from_youtube: false,
            cover: None,
            transfer: None,
            confirm_files: false,
            missing: 0,
            has_copy: false,
            source: None,
            upgrade: None,
        }
    }

    /// «Все» is the sum of the chips of the statuses on their way, whatever
    /// is a track and whatever an album: one count, no second number.
    #[test]
    fn the_chips_add_up_to_all() {
        let items = vec![
            row(1, St::Downloading, WishlistScope::Track),
            row(2, St::Downloading, WishlistScope::Track),
            row(3, St::Downloading, WishlistScope::Track),
            row(4, St::Searching, WishlistScope::Track),
            row(5, St::New, WishlistScope::Track),
            row(6, St::Searching, WishlistScope::Album),
            row(7, St::Waiting, WishlistScope::Track),
            row(8, St::Done, WishlistScope::Track),
            row(9, St::Dismissed, WishlistScope::Track),
            row(10, St::NoTorrent, WishlistScope::Track),
            row(11, St::Confirm, WishlistScope::Album),
        ];
        for torrents in [true, false] {
            let c = Counts::of(&items, torrents);
            let parts = [Filter::Waiting, Filter::Searching, Filter::Downloading, Filter::Confirm, Filter::NoTorrent];
            assert_eq!(parts.iter().map(|f| c.get(*f)).sum::<usize>(), c.get(Filter::All), "torrents: {torrents}");
            assert_eq!(c.get(Filter::All), 9);
            assert_eq!((c.get(Filter::Done), c.get(Filter::Dismissed)), (1, 1));
        }
        let c = Counts::of(&items, true);
        assert_eq!((c.get(Filter::Downloading), c.get(Filter::Searching), c.get(Filter::Waiting)), (3, 3, 1));
        let c = Counts::of(&items, false);
        assert_eq!((c.get(Filter::Searching), c.get(Filter::Waiting)), (0, 4), "without a source nothing searches");
    }

    /// A row says in words only what holds it up: a peer's queue, a pause,
    /// nothing found, files still missing. What its bar, its button or the
    /// chips show is not said again.
    #[test]
    fn a_line_says_only_what_holds_it_up() {
        let mut r = row(1, St::Downloading, WishlistScope::Track);
        r.source = Some("mugilaw".into());
        assert_eq!(status_text(&r), None);
        r.transfer = Some(Transfer { phase: TransferPhase::Going, done: 37, total: Some(100), bps: 0 });
        assert_eq!(status_text(&r), None);
        r.transfer = Some(Transfer { phase: TransferPhase::Queued(Some(3)), ..Transfer::default() });
        assert_eq!(status_text(&r).as_deref(), Some("в очереди у mugilaw · 3-й"));
        for st in [St::Waiting, St::New, St::Searching, St::Confirm, St::Done, St::Dismissed] {
            assert_eq!(status_text(&row(2, st, WishlistScope::Track)), None, "{st:?}");
        }
        assert_eq!(status_text(&row(3, St::NoTorrent, WishlistScope::Track)).as_deref(), Some("не нашёл"));
        let mut copy = row(4, St::NoTorrent, WishlistScope::Track);
        copy.has_copy = true;
        assert!(status_text(&copy).is_some_and(|s| s.contains("YouTube")));
        copy.status = St::Failed;
        assert!(status_text(&copy).is_some_and(|s| s.contains("YouTube")));
        let mut short = row(5, St::Done, WishlistScope::Album);
        short.missing = 2;
        assert_eq!(status_text(&short).as_deref(), Some("без файла 2 тр."));
    }

    #[test]
    fn phone_menu_hides_desktop_file_pickers_and_keeps_youtube_save() {
        let mut r = row(1, St::NoTorrent, WishlistScope::Album);
        r.can_save_from_youtube = true;

        let phone_acts = widgets::row_acts(&wish_rows(&r, true));
        assert!(phone_acts.contains(&WishAct::Youtube));
        assert!(phone_acts.contains(&WishAct::Magnet));
        assert!(!phone_acts.contains(&WishAct::Torrent));
        assert!(!phone_acts.contains(&WishAct::File));
        assert!(!phone_acts.contains(&WishAct::Folder));

        let desktop_acts = widgets::row_acts(&wish_rows(&r, false));
        assert!(desktop_acts.contains(&WishAct::Youtube));
        assert!(desktop_acts.contains(&WishAct::Torrent));
        assert!(desktop_acts.contains(&WishAct::File));
        assert!(desktop_acts.contains(&WishAct::Folder));

        r.has_copy = true;
        let copy_acts = widgets::row_acts(&wish_rows(&r, true));
        assert!(!copy_acts.contains(&WishAct::Youtube));
        assert!(copy_acts.contains(&WishAct::Retry));
    }
}
