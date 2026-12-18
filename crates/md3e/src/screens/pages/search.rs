//! Поиск: a docked search view
//! (radius 28, 56 dp header with source filter chips) under the bar.
//!
//! «Всё» is one answer ([`nikgob_view::SearchAnswer`]): «Лучший результат»
//! (a large card with ▶) and the first tracks beside it on a wide window
//! (under it on a narrow one), then more tracks («Ещё»), albums, artists,
//! playlists — the library and every usable service merged, without a
//! header per service; empty parts are left out, a service that cannot
//! answer says nothing, one that waits says so in one quiet line. Torrents
//! run only on request (the button, or Enter once Prowlarr is set up).
//!
//! A chip shows one source the old way: Библиотека, Deezer, YouTube Music,
//! Spotify (only while it is connected) — each its own section — or
//! Торренты. A service that cannot answer says why quietly there.

use egui::{Align, Id, Layout, Rect, Sense, Stroke, Ui, UiBuilder, pos2, vec2};
use nikgob_shapes::MaterialShape;
use nikgob_view::{
    Account, Command, Route, SearchAlbum, SearchAnswer, SearchArtist, SearchPick, SearchPlaylist, SearchSources,
    SearchTrack, Service, StreamPage, StreamSearchSection, TOP_TRACKS, TopResult, TorrentResult, ViewState,
};
use nikgob_core::i18n;

use super::{PageState, fmt_size, streams, widgets};
use crate::{
    Icon, Theme, TypeRole,
    components::{Button, FilterChip, IconButton, ListItem, LoadingIndicator, Radii, Size, Style, anim, badge, paint},
    tokens::shape,
};
use widgets::{Lead, PlayFrom};

/// Which sources the view shows (one chip at a time). The services asked
/// follow it ([`Command::SetSearchSources`]); torrents run on request only.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Filter {
    #[default]
    All,
    Settings,
    Library,
    Deezer,
    Youtube,
    Soundcloud,
    Spotify,
    Torrents,
}

impl Filter {
    /// The sources this filter asks.
    fn sources(self) -> SearchSources {
        let only = |library, service: Option<Service>| SearchSources {
            library,
            spotify: service == Some(Service::Spotify),
            youtube: service == Some(Service::Youtube),
            deezer: service == Some(Service::Deezer),
            soundcloud: service == Some(Service::Soundcloud),
            torrents: false,
            mixed: false,
        };
        match self {
            Self::All | Self::Settings => SearchSources::all(),
            Self::Library => only(true, None),
            Self::Deezer | Self::Youtube | Self::Soundcloud | Self::Spotify => only(false, self.service()),
            // The library stays for context; the indexer is asked by its button.
            Self::Torrents => only(true, None),
        }
    }

    fn service(self) -> Option<Service> {
        match self {
            Self::Spotify => Some(Service::Spotify),
            Self::Youtube => Some(Service::Youtube),
            Self::Deezer => Some(Service::Deezer),
            Self::Soundcloud => Some(Service::Soundcloud),
            _ => None,
        }
    }
}

const FILTER_KEY: &str = "md3e-search-filter";

pub fn filter(ctx: &egui::Context) -> Filter {
    ctx.data(|d| d.get_temp(Id::new(FILTER_KEY))).unwrap_or_default()
}

pub fn set_filter(ctx: &egui::Context, f: Filter) {
    ctx.data_mut(|d| d.insert_temp(Id::new(FILTER_KEY), f));
}

/// Ensures unified mixed search sources are active (for example when opening the
/// top search preview after a single-source chip was used on the Search Page).
pub fn ensure_mixed_sources(ctx: &egui::Context, state: &ViewState, out: &mut Vec<Command>) {
    let wanted = SearchSources::all();
    let key = Id::new("md3e-search-asked");
    if state.search.sources == wanted {
        ctx.data_mut(|d| {
            d.remove_temp::<SearchSources>(key);
        });
        return;
    }
    let asked = ctx.data(|d| d.get_temp::<SearchSources>(key));
    if asked != Some(wanted) {
        ctx.data_mut(|d| d.insert_temp(key, wanted));
        set_filter(ctx, Filter::All);
        out.push(Command::SetSearchSources(wanted));
    }
}

/// How far the results are scrolled (kept every frame), and where to put
/// them once they are back (going back to the search from a page).
const SCROLL_KEY: &str = "md3e-search-scroll";
const RESTORE_KEY: &str = "md3e-search-scroll-restore";

/// How far the search results are scrolled now.
pub fn search_scroll(ctx: &egui::Context) -> f32 {
    ctx.data(|d| d.get_temp(Id::new(SCROLL_KEY))).unwrap_or(0.0)
}

/// Scrolls the results to `y` once they are there again.
pub fn restore_search_scroll(ctx: &egui::Context, y: f32) {
    ctx.data_mut(|d| d.insert_temp(Id::new(RESTORE_KEY), y));
}

const HEADER: f32 = 56.0;

/// A service is connected and can answer (its chip shows).
fn usable(state: &ViewState, service: Service) -> bool {
    state.account(service).is_some_and(|a| a.registered && a.usable)
}

pub fn search_results(
    ui: &mut Ui,
    query: &str,
    on_settings: bool,
    state: &ViewState,
    bottom_inset: f32,
    pages: &mut PageState,
    out: &mut Vec<Command>,
) -> Option<Route> {
    let ctx = ui.ctx().clone();
    let theme = Theme::get(&ctx);
    let s = theme.scheme;
    let glass = theme.glass.is_some();
    let area = ui.max_rect();
    let panel = if glass {
        area
    } else {
        let panel = Rect::from_min_max(area.min, pos2(area.right(), area.bottom() - 16.0));
        paint::container(ui.painter(), panel, Radii::all(shape::EXTRA_LARGE), s.surface_container_low, Stroke::NONE);
        panel
    };

    let setting_hits = super::settings::search::search_unified_cached(&ctx, query, super::brand::own_build(), on_settings, state);

    // Header: source filters. Spotify has a chip only while connected; a
    // chip that went away falls back to «Всё».
    let header = Rect::from_min_size(panel.min, vec2(panel.width(), HEADER));
    let mut f = filter(&ctx);
    let spotify = usable(state, Service::Spotify);
    let deezer = state.account(Service::Deezer).is_some_and(|a| a.registered);
    let soundcloud = usable(state, Service::Soundcloud) && state.prefs.soundcloud_enabled;
    if (f == Filter::Spotify && !spotify)
        || (f == Filter::Deezer && !deezer)
        || (f == Filter::Soundcloud && !soundcloud)
        || (f == Filter::Settings && setting_hits.is_empty())
    {
        f = Filter::All;
    }
    let header_inner = if glass { header } else { header.shrink2(vec2(16.0, 0.0)) };
    let mut hui = ui.new_child(
        UiBuilder::new()
            .max_rect(header_inner)
            .layout(Layout::left_to_right(Align::Center))
            .id_salt("search-chips"),
    );
    hui.set_clip_rect(header_inner.expand2(vec2(0.0, 4.0)).intersect(ui.clip_rect()));
    crate::horizontal_scroll(&hui, "search-chips-scroll")
        .show(&mut hui, |ui| {
            ui.horizontal_centered(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let mut chips: Vec<(std::borrow::Cow<'static, str>, Filter)> =
                    vec![(i18n::library().tab_all.into(), Filter::All)];
                if !setting_hits.is_empty() {
                    let label = format!("{} · {}", i18n::nav().settings, setting_hits.len());
                    chips.push((label.into(), Filter::Settings));
                }
                chips.push((i18n::nav().library.into(), Filter::Library));
                if deezer {
                    chips.push(("Deezer".into(), Filter::Deezer));
                }
                chips.push(("YouTube Music".into(), Filter::Youtube));
                if soundcloud {
                    chips.push(("SoundCloud".into(), Filter::Soundcloud));
                }
                if spotify {
                    chips.push(("Spotify".into(), Filter::Spotify));
                }
                chips.push((i18n::search().chip_torrents.into(), Filter::Torrents));
                for (name, chip) in chips {
                    if ui.add(FilterChip::new(name.as_ref(), f == chip).id_salt(("sf", chip as u8))).clicked() {
                        f = chip;
                    }
                }
                ui.add_space(8.0);
            });
        });

    // Body.
    let body = if glass {
        Rect::from_min_max(pos2(panel.left(), header.bottom() + 4.0), panel.max)
    } else {
        Rect::from_min_max(
            pos2(panel.left() + 16.0, header.bottom() + 1.0),
            pos2(panel.right() - 16.0, panel.bottom()),
        )
    };
    let mut bui = ui.new_child(UiBuilder::new().max_rect(body).id_salt("search-body"));
    bui.set_clip_rect(body.expand2(vec2(6.0, 0.0)).intersect(ui.clip_rect()));
    let mut nav = None;
    let mut area = egui::ScrollArea::vertical().id_salt(("search-scroll", f as u8)).auto_shrink([false, false]);
    if !crate::is_phone(&ctx) {
        use egui::containers::scroll_area::ScrollSource;
        area = area.scroll_source(ScrollSource::SCROLL_BAR | ScrollSource::MOUSE_WHEEL);
    }
    // Back from a page: where the results were, once every source has
    // answered again (until then they are shorter).
    let settled = state.search.query.trim() == query.trim()
        && !state.search.searching
        && !state.search.answer.searching
        && state.search.streams.iter().all(|x| !x.searching);
    if settled && let Some(y) = ctx.data_mut(|d| d.remove_temp::<f32>(Id::new(RESTORE_KEY))) {
        area = area.vertical_scroll_offset(y);
    }
    let scrolled = area
        .show(&mut bui, |ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            ui.add_space(8.0);
            match f {
                Filter::All => {
                    nav = all_page(ui, query, state, pages, out).or(nav.take());
                    nav = torrents(ui, query, state, pages, out).or(nav.take());
                }
                Filter::Settings => {
                    settings_section(ui, &setting_hits, setting_hits.len(), pages);
                }
                Filter::Library => {
                    nav = library(ui, query, state, pages, out).or(nav.take());
                }
                Filter::Deezer | Filter::Youtube | Filter::Soundcloud | Filter::Spotify => {
                    if let Some(service) = f.service() {
                        nav = stream_section(ui, query, service, state, pages, out).or(nav.take());
                    }
                }
                Filter::Torrents => {
                    nav = library(ui, query, state, pages, out).or(nav.take());
                    nav = torrents(ui, query, state, pages, out).or(nav.take());
                }
            }
            ui.add_space(bottom_inset);
        })
        .state
        .offset
        .y;
    let prev_scrolled = ctx.data(|d| d.get_temp::<f32>(Id::new(SCROLL_KEY))).unwrap_or(scrolled);
    if !crate::is_phone(&ctx) {
        crate::report_scroll_delta(&ctx, scrolled - prev_scrolled);
    }
    ctx.data_mut(|d| d.insert_temp(Id::new(SCROLL_KEY), scrolled));
    set_filter(&ctx, f);
    // The services asked follow the chip (the runtime searches again).
    let wanted = f.sources();
    let asked_key = Id::new("md3e-search-asked");
    if wanted != state.search.sources {
        let asked = ctx.data(|d| d.get_temp::<SearchSources>(asked_key));
        if asked != Some(wanted) {
            ctx.data_mut(|d| d.insert_temp(asked_key, wanted));
            out.push(Command::SetSearchSources(wanted));
        }
    } else {
        ctx.data_mut(|d| {
            d.remove_temp::<SearchSources>(asked_key);
        });
    }
    if !glass {
        ui.painter().line_segment(
            [header.left_bottom(), header.right_bottom()],
            Stroke::new(1.0, s.outline_variant),
        );
    }
    nav
}

/// A section's head: its name (title-large) with a small loading indicator
/// while its results are on their way (the previous ones stay below, so
/// nothing jumps while typing), and «Все →» to its chip under «Всё».
/// True when «Все» was clicked.
fn section_head(ui: &mut Ui, title: &str, loading: bool, all: bool) -> bool {
    let s = Theme::get(ui.ctx()).scheme;
    let mut clicked = false;
    ui.allocate_ui_with_layout(vec2(ui.available_width(), 40.0), Layout::left_to_right(Align::Center), |ui| {
        ui.label(TypeRole::TitleLarge.style().rich(title, s.on_surface));
        ui.add_space(4.0);
        loading_mark(ui, loading);
        if all {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                clicked = ui
                    .add(Button::new(i18n::common().all).style(Style::Text).icon(Icon::ArrowForward).id_salt(("search-all", title)))
                    .clicked();
            });
        }
    });
    clicked
}

/// A part of a section (Треки, Альбомы…), quieter than the section.
fn part_label(ui: &mut Ui, text: &str) {
    let s = Theme::get(ui.ctx()).scheme;
    ui.add_space(4.0);
    ui.label(TypeRole::TitleSmall.style().rich(text, s.on_surface_variant));
}

/// Height of the loading mark.
const LABEL_H: f32 = 20.0;

/// The section's loading indicator; the same room is kept when idle.
fn loading_mark(ui: &mut Ui, loading: bool) {
    if loading {
        ui.add(LoadingIndicator::new().size(LABEL_H));
    } else {
        ui.allocate_exact_size(vec2(LABEL_H, LABEL_H), egui::Sense::hover());
    }
}

/// A quiet line saying why a section is empty, with an optional text
/// button. True when the button was clicked.
fn quiet(ui: &mut Ui, text: &str, button: Option<(&str, Icon, &str)>) -> bool {
    widgets::quiet_line(ui, text, button.map(|(label, icon, salt)| (label, Some(icon), Style::Text, salt)))
}

/// The library under its chip (and the torrents' one).
fn library(
    ui: &mut Ui,
    query: &str,
    state: &ViewState,
    pages: &mut PageState,
    out: &mut Vec<Command>,
) -> Option<Route> {
    let r = &state.search;
    let mut nav = None;
    let loading = r.query.trim() != query.trim() || r.searching;
    let empty = r.tracks.is_empty() && r.releases.is_empty() && r.artists.is_empty() && r.playlists.is_empty();
    section_head(ui, i18n::nav().library, loading, false);
    if empty && loading {
        return None;
    }
    if empty {
        widgets::empty_state(ui, Icon::Search, i18n::search().no_results, i18n::search().library_none_body, None);
        ui.add_space(widgets::SECTION_GAP);
        return None;
    }
    if !r.tracks.is_empty() {
        part_label(ui, i18n::library().tab_tracks);
        nav = widgets::track_list(
            ui,
            "search",
            &r.tracks,
            Lead::Cover,
            &PlayFrom::SearchRows(nikgob_view::QueueOrigin::Search { service: None }),
            state,
            pages,
            out,
        )
        .or(nav.take());
    }
    if !r.releases.is_empty() {
        part_label(ui, i18n::library().tab_albums);
        widgets::card_row(ui, "search-releases", |ui| {
            for rel in &r.releases {
                // As the album opens everywhere (its own choice, else the setting).
                nav = widgets::release_card(ui, rel, widgets::CARD_W, "search", out).or(nav.take());
            }
        });
    }
    if !r.artists.is_empty() {
        part_label(ui, i18n::library().tab_artists);
        widgets::card_row(ui, "search-artists", |ui| {
            for a in &r.artists {
                nav = widgets::artist_avatar(ui, a, 120.0, out).or(nav.take());
            }
        });
    }
    if !r.playlists.is_empty() {
        part_label(ui, i18n::library().tab_playlists);
        widgets::card_row(ui, "search-playlists", |ui| {
            for p in &r.playlists {
                nav = widgets::playlist_card_with(ui, p, widgets::CARD_W, "search", Some(&mut *pages), out)
                    .or(nav.take());
            }
        });
    }
    ui.add_space(widgets::SECTION_GAP);
    nav
}

fn torrents(ui: &mut Ui, query: &str, state: &ViewState, pages: &mut PageState, out: &mut Vec<Command>) -> Option<Route> {
    let s = Theme::get(ui.ctx()).scheme;
    let t = &state.search.torrents;
    let q = query.trim();
    let stale = t.query.trim() != q;
    section_head(ui, i18n::search().chip_torrents, t.searching, false);

    // The section's own mark says it is looking.
    if t.searching {
        return None;
    }

    if !state.prefs.prowlarr_configured {
        if quiet(
            ui,
            i18n::search().prowlarr_hint,
            Some((i18n::search().setup, Icon::Settings, "tor-settings")),
        ) {
            pages.open_setting(super::SettingId::Prowlarr);
        }
        return None;
    }

    // Not searched for this text yet: offer the search.
    if stale && !q.is_empty() {
        if ui
            .add(Button::new(i18n::search().search_torrents).style(Style::Tonal).icon(Icon::Search).id_salt("tor-search"))
            .clicked()
        {
            out.push(Command::SearchTorrents(q.to_owned()));
        }
    }

    if let Some(err) = &t.error {
        let retry = !stale && quiet(ui, err, Some((i18n::common().retry, Icon::Refresh, "tor-retry")));
        if retry {
            out.push(Command::SearchTorrents(q.to_owned()));
        }
        return None;
    }

    if t.results.is_empty() {
        if !stale && !t.query.is_empty() {
            quiet(ui, i18n::search().none_found, None);
        }
        return None;
    }
    if stale {
        ui.label(TypeRole::BodySmall.style().rich(i18n::search::fmt_results_for(&t.query), s.on_surface_variant));
    }
    // Buttons fit beside the title only in a wide row.
    let wide = ui.available_width() >= 640.0;
    for r in &t.results {
        torrent_row(ui, r, wide, out);
    }
    None
}

fn torrent_row(ui: &mut Ui, r: &TorrentResult, wide: bool, out: &mut Vec<Command>) {
    let mut parts: Vec<String> = Vec::new();
    parts.extend(r.format.clone());
    parts.extend(r.size_bytes.map(fmt_size));
    if let Some(n) = r.seeders {
        parts.push(i18n::pages::fmt_count(u64::from(n), &i18n::search().seeds));
    }
    parts.push(r.indexer.clone());
    let idx = r.index;
    let buttons = |ui: &mut Ui, out: &mut Vec<Command>| {
        if ui
            .add(Button::new(i18n::search().pick_files).style(Style::Outlined).size(crate::components::Size::S).id_salt(("tor-files", idx)))
            .clicked()
        {
            out.push(Command::ListTorrentFiles(idx));
        }
        if ui
            .add(Button::new(i18n::menus().download).style(Style::Tonal).size(crate::components::Size::S).id_salt(("tor-dl", idx)))
            .clicked()
        {
            out.push(Command::DownloadTorrent { result: idx, files: None });
        }
    };
    ListItem::new(&r.title)
        .supporting(parts.join(" · "))
        .leading_icon(Icon::CloudDownload)
        .trailing(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if wide {
                    buttons(ui, out);
                }
                if r.recommended {
                    marker(ui, i18n::search().recommended);
                }
            });
        })
        .id_salt(("torrent", idx))
        .show(ui);
    if !wide {
        ui.allocate_ui_with_layout(
            vec2(ui.available_width(), 40.0),
            Layout::right_to_left(Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                buttons(ui, out);
            },
        );
        ui.add_space(8.0);
    }
}

/// A small tertiary badge ("рекоменд.").
fn marker(ui: &mut Ui, text: &str) {
    let s = Theme::get(ui.ctx()).scheme;
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), TypeRole::LabelSmall.font_id(), s.on_tertiary_container);
    let w = galley.size().x + 8.0;
    let (rect, _) = ui.allocate_exact_size(vec2(w.max(badge::LARGE_HEIGHT), badge::LARGE_HEIGHT), egui::Sense::hover());
    badge::text_badge(ui.painter(), rect.left_center(), text, s.tertiary_container, s.on_tertiary_container);
}

/// Why a service cannot answer now, said quietly, and what helps: off, not
/// in this build, not signed in (Spotify), paused by the service.
enum Why {
    Off,
    Missing,
    SignIn,
    SigningIn,
    Paused(String),
}

fn why_not(state: &ViewState, service: Service) -> Option<Why> {
    let acc = state.account(service);
    if !acc.is_some_and(|a| a.registered) {
        return Some(Why::Missing);
    }
    if !state.prefs.service_enabled(service) {
        return Some(Why::Off);
    }
    let a = acc?;
    if let Some(hm) = &a.paused_until_hm {
        return Some(Why::Paused(hm.clone()));
    }
    // Spotify answers nothing without a login (YouTube Music does).
    if service == Service::Spotify {
        match &a.account {
            Account::LoggingIn(_) => return Some(Why::SigningIn),
            Account::LoggedIn { .. } => {}
            Account::LoggedOut | Account::Failed(_) => return Some(Why::SignIn),
        }
    }
    None
}

/// The results of one service under its chip: tracks, albums, artists,
/// playlists.
fn stream_section(
    ui: &mut Ui,
    query: &str,
    service: Service,
    state: &ViewState,
    pages: &mut PageState,
    out: &mut Vec<Command>,
) -> Option<Route> {
    let mut nav = None;
    let salt = service.as_str();
    let name = service.display_name();
    let sec: Option<&StreamSearchSection> = state.search.streams.iter().find(|x| x.service == service);
    let q = query.trim();
    let stale = state.search.query.trim() != q;
    // A section that waits out a rate limit by itself says so itself.
    let noted = sec.is_some_and(|x| x.note.is_some());
    let why = why_not(state, service).filter(|w| !(noted && matches!(w, Why::Paused(_))));
    let loading = !q.is_empty() && why.is_none() && (stale || sec.is_none_or(|x| x.searching));
    section_head(ui, name, loading, false);
    match why {
        Some(Why::Missing) => {
            quiet(ui, &i18n::search::fmt_not_in_build(name), None);
        }
        Some(Why::Off) => {
            if quiet(ui, &i18n::search::fmt_service_off(name), Some((i18n::search().turn_on, Icon::Settings, &format!("sv-on-{salt}")))) {
                pages.open_setting(match service {
                    Service::Spotify => super::SettingId::SpotifyEnabled,
                    Service::Youtube => super::SettingId::YouTubeEnabled,
                    Service::Deezer => super::SettingId::DeezerEnabled,
                    Service::Soundcloud => super::SettingId::SoundCloudEnabled,
                });
            }
        }
        // Under its own chip the sign-in is all there is to show.
        Some(Why::SignIn) => {
            if widgets::empty_state(
                ui,
                Icon::Login,
                &i18n::search::fmt_sign_in_title(name),
                i18n::search::fmt_sign_in_body(),
                Some(&i18n::search::fmt_sign_in_button(name)),
            ) {
                pages.open_setting(super::SettingId::Spotify);
            }
        }
        Some(Why::SigningIn) => {
            quiet(ui, &i18n::search::fmt_signing_in(name), None);
        }
        Some(Why::Paused(hm)) => {
            quiet(ui, &i18n::search::fmt_paused_until(name, &hm), None);
        }
        None => {
            nav = results(ui, q, service, sec, loading, state, pages, out);
        }
    }
    ui.add_space(widgets::SECTION_GAP);
    nav
}

#[allow(clippy::too_many_arguments)]
fn results(
    ui: &mut Ui,
    q: &str,
    service: Service,
    sec: Option<&StreamSearchSection>,
    loading: bool,
    state: &ViewState,
    pages: &mut PageState,
    out: &mut Vec<Command>,
) -> Option<Route> {
    let salt = service.as_str();
    let mut nav = None;
    let empty = |x: &StreamSearchSection| {
        x.tracks.is_empty() && x.albums.is_empty() && x.artists.is_empty() && x.playlists.is_empty()
    };
    // A rate limit: a quiet line, never a button (the runtime asks again).
    if !q.is_empty()
        && let Some(note) = sec.and_then(|x| x.note.as_deref())
    {
        quiet(ui, note, None);
    }
    match sec {
        _ if q.is_empty() => {}
        None => {}
        Some(x) if loading && empty(x) => {}
        Some(x) if x.note.is_some() && empty(x) => {}
        Some(x) if x.error.is_some() => {
            let e = x.error.as_deref().unwrap_or_default();
            if quiet(ui, e, Some((i18n::common().retry, Icon::Refresh, &format!("sv-retry-{salt}")))) {
                out.push(Command::Search(q.to_owned()));
            }
        }
        Some(x) if empty(x) => {
            quiet(ui, &i18n::search::fmt_nothing_on_service(service.display_name()), None);
        }
        Some(x) => {
            if !x.tracks.is_empty() {
                part_label(ui, i18n::library().tab_tracks);
                let from = streams::StreamFrom::SearchRows(nikgob_view::QueueOrigin::Search { service: Some(service) });
                nav = streams::track_rows(ui, &format!("sv-tracks-{salt}"), &x.tracks, false, &from, state, pages, out)
                    .or(nav.take());
            }
            if !x.albums.is_empty() {
                part_label(ui, i18n::library().tab_albums);
                widgets::card_row(ui, &format!("sv-albums-{salt}"), |ui| {
                    for a in &x.albums {
                        nav = streams::album_card(ui, a, widgets::CARD_W, salt, &state.downloads.wishlist, out).or(nav.take());
                    }
                });
            }
            if !x.artists.is_empty() {
                part_label(ui, i18n::library().tab_artists);
                widgets::card_row(ui, &format!("sv-artists-{salt}"), |ui| {
                    for a in &x.artists {
                        nav = streams::artist_card(ui, a, 120.0, out).or(nav.take());
                    }
                });
            }
            if !x.playlists.is_empty() {
                part_label(ui, i18n::library().tab_playlists);
                widgets::card_row(ui, &format!("sv-playlists-{salt}"), |ui| {
                    for p in &x.playlists {
                        nav = streams::playlist_card(ui, p, widgets::CARD_W, salt, out).or(nav.take());
                    }
                });
            }
        }
    }
    nav
}

// ---------------------------------------------------------------- «Всё»

/// The top result beside the first tracks from this width on.
const WIDE: f32 = 820.0;
/// Tracks under the first ones before «Ещё».
const MORE: usize = 5;
const EXPANDED_KEY: &str = "md3e-search-more-tracks";
/// Height of the top card stacked above the tracks (beside them it is as
/// high as they are).
const TOP_H_NARROW: f32 = 136.0;

/// The merged answer of «Всё» (see the module docs).
fn all_page(
    ui: &mut Ui,
    query: &str,
    state: &ViewState,
    pages: &mut PageState,
    out: &mut Vec<Command>,
) -> Option<Route> {
    let a = &state.search.answer;
    let q = query.trim();
    if q.is_empty() {
        return None;
    }
    // The previous answer stays while the new one is on its way.
    let loading = a.query.trim() != q || a.searching || state.search.query.trim() != q;
    let mut nav = None;
    if let Some(note) = &a.note {
        quiet(ui, note, None);
    }
    if a.is_empty() {
        if a.top_pending && loading {
            ui.add_space(24.0);
            ui.horizontal(|ui| {
                ui.add_space((ui.available_width() - 32.0) * 0.5);
                ui.add(LoadingIndicator::new().size(32.0));
            });
        } else if let Some(e) = a.error.as_deref().filter(|_| !loading) {
            if quiet(ui, e, Some((i18n::common().retry, Icon::Refresh, "sa-retry"))) {
                out.push(Command::Search(q.to_owned()));
            }
        } else if !loading {
            widgets::empty_state(
                ui,
                Icon::Search,
                i18n::search().no_results,
                i18n::search().no_results_body,
                None,
            );
        }
        ui.add_space(widgets::SECTION_GAP);
        return None;
    }

    // One queue for every track shown: the top one first.
    let mut queue: Vec<&SearchTrack> = Vec::with_capacity(a.tracks.len() + 1);
    if let Some(TopResult::Track(t)) = &a.top {
        queue.push(t);
    }
    queue.extend(a.tracks.iter());
    let picks: std::sync::Arc<[SearchPick]> = queue.iter().map(|t| t.pick()).collect();
    // The header of Now Playing says where, never the typed query.
    let context = nikgob_view::QueueOrigin::Search { service: None };
    let offset = usize::from(matches!(a.top, Some(TopResult::Track(_))));
    let first = a.tracks.len().min(TOP_TRACKS);
    let show_top = a.top.is_some() || a.top_pending;

    // Beside each other only when the tracks fill the card's height (four
    // or five rows); else stacked, the card one row high.
    let wide = ui.available_width() >= WIDE && first >= 4;
    let top_h = first as f32 * 72.0 + (first.max(1) - 1) as f32 * 8.0;
    if wide && show_top {
        let w = ui.available_width();
        let left = (w * 0.4).clamp(300.0, 440.0);
        let gap = 24.0;
        let top = ui.cursor().min;
        let lrect = Rect::from_min_size(top, vec2(left, 40.0 + top_h));
        let rrect = Rect::from_min_size(pos2(top.x + left + gap, top.y), vec2(w - left - gap, 40.0 + top_h));
        let mut lui = ui.new_child(UiBuilder::new().max_rect(lrect).id_salt("sa-top-col"));
        part_head(&mut lui, i18n::search().best_result, loading && a.top_pending);
        nav = top_card(&mut lui, a.top.as_ref(), top_h, true, &picks, &context, state, pages, out).or(nav.take());
        let mut rui = ui.new_child(UiBuilder::new().max_rect(rrect).id_salt("sa-tracks-col"));
        rui.spacing_mut().item_spacing.y = 8.0;
        if first > 0 {
            part_head(&mut rui, i18n::library().tab_tracks, loading && !a.top_pending);
            nav = track_rows(&mut rui, a, 0..first, offset, &picks, &context, state, pages, out).or(nav.take());
        }
        let h = lui.min_rect().height().max(rui.min_rect().height());
        ui.allocate_exact_size(vec2(w, h), Sense::hover());
        ui.add_space(widgets::SECTION_GAP);
    } else {
        if show_top {
            part_head(ui, i18n::search().best_result, loading && a.top_pending);
            nav = top_card(ui, a.top.as_ref(), TOP_H_NARROW, false, &picks, &context, state, pages, out).or(nav.take());
            ui.add_space(8.0);
        }
        if first > 0 {
            part_head(ui, i18n::library().tab_tracks, loading && !a.top_pending && !show_top);
            nav = track_rows(ui, a, 0..first, offset, &picks, &context, state, pages, out).or(nav.take());
        }
    }

    // More tracks: the next few, all with «Ещё».
    let rest = a.tracks.len() - first;
    if rest > 0 {
        let key = Id::new(EXPANDED_KEY);
        let expanded = ui.ctx().data(|d| d.get_temp::<String>(key)).is_some_and(|k| k == q);
        if wide && show_top {
            part_head(ui, i18n::search().more_tracks, false);
        }
        let n = if expanded { rest } else { rest.min(MORE) };
        nav = track_rows(ui, a, first..first + n, offset, &picks, &context, state, pages, out).or(nav.take());
        if n < rest
            && ui
                .add(Button::new(i18n::common().more).style(Style::Text).icon(Icon::ExpandMore).id_salt("sa-more-tracks"))
                .clicked()
        {
            ui.ctx().data_mut(|d| d.insert_temp(key, q.to_owned()));
        }
    }
    if !(wide && show_top) || rest > 0 {
        ui.add_space(widgets::SECTION_GAP);
    }

    if !a.albums.is_empty() {
        part_head(ui, i18n::library().tab_albums, false);
        widgets::card_row(ui, "sa-albums", |ui| {
            for x in &a.albums {
                nav = match x {
                    SearchAlbum::Library(r) => widgets::release_card(ui, r, widgets::CARD_W, "sa", out),
                    SearchAlbum::Stream(c) => streams::album_card(ui, c, widgets::CARD_W, "sa", &state.downloads.wishlist, out),
                }
                .or(nav.take());
            }
        });
        ui.add_space(widgets::SECTION_GAP);
    }
    if !a.artists.is_empty() {
        part_head(ui, i18n::library().tab_artists, false);
        widgets::card_row(ui, "sa-artists", |ui| {
            for x in &a.artists {
                nav = match x {
                    SearchArtist::Library(c) => widgets::artist_avatar(ui, c, 120.0, out),
                    SearchArtist::Stream(c) => streams::artist_card(ui, c, 120.0, out),
                }
                .or(nav.take());
            }
        });
        ui.add_space(widgets::SECTION_GAP);
    }
    if !a.playlists.is_empty() {
        part_head(ui, i18n::library().tab_playlists, false);
        widgets::card_row(ui, "sa-playlists", |ui| {
            for x in &a.playlists {
                nav = match x {
                    SearchPlaylist::Library(p) => {
                        widgets::playlist_card_with(ui, p, widgets::CARD_W, "sa", Some(&mut *pages), out)
                    }
                    SearchPlaylist::Stream(p) => streams::playlist_card(ui, p, widgets::CARD_W, "sa", out),
                }
                .or(nav.take());
            }
        });
        ui.add_space(widgets::SECTION_GAP);
    }
    nav
}

/// A part's name (title-medium) with the loading mark while it may change.
fn part_head(ui: &mut Ui, title: &str, loading: bool) {
    let s = Theme::get(ui.ctx()).scheme;
    ui.allocate_ui_with_layout(vec2(ui.available_width(), 32.0), Layout::left_to_right(Align::Center), |ui| {
        ui.label(TypeRole::TitleMedium.style().rich(title, s.on_surface));
        ui.add_space(4.0);
        loading_mark(ui, loading);
    });
}

/// Rows `range` of the answer's tracks: library rows as the library draws
/// them (with «у тебя»), services' rows as theirs; every row plays the one
/// queue from its place (`offset`: the top track before them).
#[allow(clippy::too_many_arguments)]
fn track_rows(
    ui: &mut Ui,
    a: &SearchAnswer,
    range: std::ops::Range<usize>,
    offset: usize,
    picks: &std::sync::Arc<[SearchPick]>,
    context: &nikgob_view::QueueOrigin,
    state: &ViewState,
    pages: &mut PageState,
    out: &mut Vec<Command>,
) -> Option<Route> {
    let mut nav = None;
    for i in range {
        let at = i + offset;
        let id = format!("sa-track-{i}");
        nav = match &a.tracks[i] {
            SearchTrack::Library(t) => {
                let from = PlayFrom::Search { picks: std::sync::Arc::clone(picks), at, context: context.clone() };
                let opts = widgets::TrackListOpts { mark_local: true, ..Default::default() };
                widgets::track_list_ext(ui, &id, std::slice::from_ref(t), Lead::Cover, &from, opts, state, pages, out)
            }
            SearchTrack::Stream(t) => {
                let from = streams::StreamFrom::Search { picks: std::sync::Arc::clone(picks), at, context: context.clone() };
                streams::track_rows(ui, &id, std::slice::from_ref(t), false, &from, state, pages, out)
            }
        }
        .or(nav.take());
    }
    nav
}

/// What the top card shows and does.
struct TopView {
    title: String,
    /// «Исполнитель», «Трек · Кино», «Альбом · Кино · 1988».
    line: String,
    image: Option<String>,
    shape: MaterialShape,
    /// The card opens this (an artist, an album); a track plays instead.
    open: Option<Route>,
    play: Option<Command>,
    salt: String,
}

fn top_view(top: &TopResult, picks: &[SearchPick], context: &nikgob_view::QueueOrigin) -> TopView {
    let play_queue = || Command::PlaySearch { tracks: picks.to_vec(), start: 0, context: context.clone() };
    match top {
        TopResult::Artist(SearchArtist::Library(a)) => TopView {
            title: a.name.clone(),
            line: i18n::search::fmt_artist_in_library(&widgets::artist_kind(a)),
            image: a.image.as_ref().map(|c| c.uri()),
            shape: MaterialShape::Circle,
            open: Some(Route::Artist(a.id)),
            play: Some(Command::PlayArtist { id: a.id, shuffle: false }),
            salt: format!("la-{}", a.id),
        },
        TopResult::Artist(SearchArtist::Stream(a)) => {
            // An artist plays as its own list: a library artist from the
            // library, a service's its newest release.
            let play = Some(match a.artist {
                Some(id) => Command::PlayArtist { id, shuffle: false },
                None => Command::PlayStreamArtist(a.remote.clone()),
            });
            TopView {
                title: a.name.clone(),
                line: i18n::sound_facts().tag_artist.into(),
                image: a.image_url.clone(),
                shape: if a.image_url.is_some() { MaterialShape::Circle } else { widgets::avatar_shape(&a.remote.id) },
                open: Some(match a.artist {
                    Some(id) => Route::Artist(id),
                    None => Route::Stream(StreamPage::Artist(a.remote.clone())),
                }),
                play,
                salt: format!("sa-{}", a.remote),
            }
        }
        TopResult::Track(t) => {
            let (title, artist, image, local, salt) = match t {
                SearchTrack::Library(r) => {
                    (r.title.clone(), r.artist.clone(), r.cover.as_ref().map(|c| c.uri()), r.has_local && !r.temporary, format!("lt-{}", r.id))
                }
                SearchTrack::Stream(r) => (r.title.clone(), r.artist.clone(), r.cover_url.clone(), r.has_local && !r.temporary, format!("st-{}", r.remote)),
            };
            let mut line = i18n::search::fmt_track_kind(&artist);
            if local {
                line.push_str(&format!(" · {}", i18n::pages().you_have));
            }
            TopView { title, line, image, shape: MaterialShape::Square, open: None, play: Some(play_queue()), salt }
        }
        TopResult::Album(SearchAlbum::Library(r)) => TopView {
            title: r.title.clone(),
            line: album_line(&r.artist, r.year),
            image: r.cover.as_ref().map(|c| c.uri()),
            shape: MaterialShape::Square,
            open: Some(Route::Release(r.id)),
            play: Some(Command::PlayRelease { id: r.id, start: None, shuffle: false }),
            salt: format!("lr-{}", r.id),
        },
        TopResult::Album(SearchAlbum::Stream(c)) => TopView {
            title: c.title.clone(),
            line: album_line(&c.artist, c.year),
            image: c.cover_url.clone(),
            shape: MaterialShape::Square,
            open: Some(Route::Stream(StreamPage::Album(c.remote.clone()))),
            play: Some(Command::PlayStreamAlbum { id: c.remote.clone(), start: None, shuffle: false }),
            salt: format!("sr-{}", c.remote),
        },
    }
}

fn album_line(artist: &str, year: Option<i32>) -> String {
    i18n::search::fmt_album_kind(artist, year)
}

/// «Лучший результат»: a large card (picture, name, what it is) with ▶;
/// `tall` beside the tracks, else a row-shaped card above them; a right
/// click opens the menu of what it is. While the top is not settled yet its
/// room is kept, empty.
#[allow(clippy::too_many_arguments)]
fn top_card(
    ui: &mut Ui,
    top: Option<&TopResult>,
    height: f32,
    tall: bool,
    picks: &[SearchPick],
    context: &nikgob_view::QueueOrigin,
    state: &ViewState,
    pages: &mut PageState,
    out: &mut Vec<Command>,
) -> Option<Route> {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let width = ui.available_width();
    let Some(top) = top else {
        // Kept room: nothing jumps when it comes.
        let (rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
        paint::container(ui.painter(), rect, Radii::all(shape::EXTRA_LARGE), s.surface_container, Stroke::NONE);
        return None;
    };
    let v = top_view(top, picks, context);
    let (rect, resp) = ui.allocate_exact_size(vec2(width, height), Sense::click());
    let radii = Radii::all(shape::EXTRA_LARGE);
    paint::container(ui.painter(), rect, radii, s.surface_container_high, Stroke::NONE);
    let layer = anim::fraction(ui.ctx(), ui.id().with(("sa-top-hover", &v.salt)), if !crate::suppress_hover(ui.ctx()) && resp.hovered() { 0.08 } else { 0.0 }, theme.motion.fast_effects);
    paint::state_layer(ui.painter(), rect, radii, s.on_surface, layer);
    let pad = if tall { 24.0 } else { 16.0 };
    let play_size = 56.0;
    // Beside the tracks: the cover as large as the card allows, the name
    // and what it is under it, ▶ at the end of that line — the card is
    // filled, top to bottom. Above the tracks: one row.
    const TEXT_H: f32 = 72.0;
    let img = if tall {
        (height - 2.0 * pad - 16.0 - TEXT_H).min(rect.width() - 2.0 * pad).max(96.0)
    } else {
        height - 2.0 * pad
    };
    let img_rect = if tall {
        // Centred when the card is wider than tall enough for it.
        let block = img + 16.0 + TEXT_H;
        Rect::from_min_size(pos2(rect.left() + pad, rect.top() + ((height - block) * 0.5).max(pad)), vec2(img, img))
    } else {
        Rect::from_min_size(rect.min + vec2(pad, pad), vec2(img, img))
    };
    widgets::shape_image(ui, v.image.as_deref(), &widgets::initials(&v.title), img_rect, v.shape);
    // The current track shows that it plays.
    let playing_now = match top {
        TopResult::Track(SearchTrack::Library(t)) => state.player.current.as_ref().is_some_and(|c| c.id == t.id),
        TopResult::Track(SearchTrack::Stream(t)) => t.track.is_some() && state.player.current.as_ref().map(|c| c.id) == t.track,
        _ => false,
    };
    let text_top = img_rect.bottom() + 16.0;
    let play_rect = if tall {
        Rect::from_center_size(pos2(rect.right() - pad - play_size * 0.5, text_top + TEXT_H * 0.5), vec2(play_size, play_size))
    } else {
        Rect::from_center_size(pos2(rect.right() - pad - play_size * 0.5, rect.center().y), vec2(play_size, play_size))
    };
    let text_rect = if tall {
        Rect::from_min_max(pos2(rect.left() + pad, text_top), pos2(play_rect.left() - 16.0, text_top + TEXT_H))
    } else {
        Rect::from_min_max(pos2(img_rect.right() + 16.0, rect.top() + pad), pos2(play_rect.left() - 12.0, rect.bottom() - pad))
    };
    let mut tui = ui.new_child(
        UiBuilder::new()
            .max_rect(text_rect)
            .layout(Layout::top_down(Align::Min).with_main_align(Align::Center))
            .id_salt(("sa-top-text", &v.salt)),
    );
    let role = if tall { TypeRole::HeadlineMedium } else { TypeRole::HeadlineSmall };
    tui.add(egui::Label::new(role.emphasized().rich(v.title.as_str(), s.on_surface)).truncate());
    tui.add(egui::Label::new(TypeRole::BodyMedium.style().rich(v.line.as_str(), s.on_surface_variant)).truncate());
    let mut pui = ui.new_child(UiBuilder::new().max_rect(play_rect).id_salt(("sa-top-play", &v.salt)));
    let play = v.play.is_some()
        && pui
            .add(
                IconButton::new(if playing_now && state.player.status == nikgob_view::Status::Playing {
                    Icon::Pause
                } else {
                    Icon::PlayArrow
                })
                .size(Size::M)
                .style(Style::Filled)
                .filled_icon(true)
                .tooltip(i18n::common().play)
                .id_salt(("sa-top-play-btn", &v.salt)),
            )
            .clicked();
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    // The same menu as the rows and cards of what it is.
    let menu = match top {
        TopResult::Track(SearchTrack::Library(t)) => pages.track_context_menu(&resp, t, state, out),
        TopResult::Track(SearchTrack::Stream(t)) => streams::track_context_menu(&resp, t, state, pages, out),
        TopResult::Album(SearchAlbum::Library(r)) => widgets::release_menu(&resp, r, out),
        TopResult::Album(SearchAlbum::Stream(a)) => streams::album_menus(&resp, None, a, &state.downloads.wishlist, out),
        TopResult::Artist(SearchArtist::Library(c)) => {
            widgets::artist_menu(&resp, c, out);
            None
        }
        TopResult::Artist(SearchArtist::Stream(c)) => {
            streams::artist_menus(&resp, None, c, out);
            None
        }
    };
    if play || (resp.clicked() && v.open.is_none()) {
        out.push(if playing_now { Command::TogglePlay } else { v.play.clone().unwrap_or(Command::TogglePlay) });
        None
    } else if resp.clicked() {
        v.open
    } else {
        menu
    }
}

/// Renders the «Настройки» section on the dedicated Search Page.
/// Returns `true` when the user clicked «Все →» to switch to the Settings chip.
fn settings_section(
    ui: &mut Ui,
    hits: &[super::settings::search::Hit],
    max_shown: usize,
    pages: &mut PageState,
) -> bool {
    let show_all_btn = hits.len() > max_shown;
    let clicked_all = section_head(ui, i18n::nav().settings, false, show_all_btn);
    for hit in hits.iter().take(max_shown) {
        if super::settings::search::result_card(ui, hit.id) {
            pages.open_setting(hit.id);
        }
    }
    ui.add_space(widgets::SECTION_GAP);
    clicked_all
}

// ------------------------------------------------------------ Предпросмотр

/// Outcome of one frame of the floating Search Preview dropdown.
pub struct PreviewOut {
    /// Bounding rect of the floating dropdown (used for outside-click dismissal).
    pub rect: Rect,
    /// Navigate directly to an artist, album, or playlist clicked in preview.
    pub nav: Option<Route>,
    /// Jump straight to a setting clicked in preview.
    pub open_setting: Option<super::SettingId>,
    /// User clicked a recent query chip -> fill & open Search Page.
    pub pick_query: Option<String>,
    /// User clicked «Все результаты» -> open the dedicated Search Page.
    pub open_full_page: bool,
    /// User clicked «Открыть ссылку» for a pasted music URL.
    pub open_url: Option<String>,
    /// User started playback of a quick track from preview.
    pub played: bool,
}

impl Default for PreviewOut {
    fn default() -> Self {
        Self {
            rect: Rect::NOTHING,
            nav: None,
            open_setting: None,
            pick_query: None,
            open_full_page: false,
            open_url: None,
            played: false,
        }
    }
}

/// Floating compact Search Preview anchored under the top search bar, keeping
/// the current page untouched behind it.
///
/// Distinct from the full Search Page:
/// - Empty bar: recent search chips.
/// - Music URL: instant «Открыть ссылку в плеере» action.
/// - Text query: matching Settings FIRST (if any), then compact top entity +
///   up to 4 quick tracks + quick artist/album links, plus a sticky
///   «Все результаты для «…» · Enter» footer to open the full Search Page.
#[allow(clippy::too_many_arguments)]
pub fn search_preview(
    ctx: &egui::Context,
    anchor: Rect,
    query: &str,
    on_settings: bool,
    is_url: bool,
    state: &ViewState,
    out: &mut Vec<Command>,
) -> PreviewOut {
    let mut res = PreviewOut::default();
    let q = query.trim();

    if q.is_empty() && state.prefs.search_history.is_empty() {
        return res;
    }

    let theme = Theme::get(ctx);
    let s = theme.scheme;
    let card_w = anchor.width().max(260.0);

    let area_resp = egui::Area::new(Id::new("md3e-search-preview"))
        .order(egui::Order::Foreground)
        .fixed_pos(pos2(anchor.left(), anchor.bottom() + 8.0))
        .constrain(true)
        .show(ctx, |ui| {
            let bg_slot = ui.painter().add(egui::Shape::Noop);
            let glass = crate::glass::on(ctx);
            let pad = if glass { (14, 12) } else { (12, 10) };
            let frame = egui::Frame::NONE
                .fill(egui::Color32::TRANSPARENT)
                .inner_margin(egui::Margin::symmetric(pad.0, pad.1));
            let inner = frame.show(ui, |ui| {
                let mut paint_inner = |ui: &mut Ui| {
                    ui.set_width((card_w - f32::from(pad.0) * 2.0).max(220.0));
                    // A preview label belongs to its row's action.
                    ui.style_mut().interaction.selectable_labels = false;
                    if q.is_empty() {
                        preview_history(ui, state, &mut res, out);
                        return;
                    }
                    if is_url {
                        preview_url_row(ui, q, &mut res);
                        return;
                    }

                    let setting_hits =
                        super::settings::search::search_unified_cached(ctx, q, super::brand::own_build(), on_settings, state);
                    let a = &state.search.answer;
                    // Only render music rows that belong to the current query so stale
                    // results from a previous search never flash or corrupt history on click.
                    let fresh_answer = a.query.trim() == q && state.search.sources.mixed;
                    let loading = !fresh_answer || a.searching || state.search.query.trim() != q;

                    // Compact scrollable preview body (capped height so it stays a dropdown).
                    egui::ScrollArea::vertical()
                        .id_salt("search-preview-scroll")
                        .max_height(400.0)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 4.0;
                            let has_settings = !setting_hits.is_empty();

                            // 1. Settings FIRST whenever the query looks like a setting.
                            if has_settings {
                                preview_label(ui, i18n::nav().settings, false);
                                for hit in setting_hits.iter().take(4) {
                                    // Isolate the setting's manual icon layout from the list cursor.
                                    let row = egui::Frame::NONE
                                        .inner_margin(egui::Margin::symmetric(PREVIEW_INSET, 4))
                                        .show(ui, |ui| super::settings::search::preview_row(ui, hit.id));
                                    if row.inner {
                                        res.open_setting = Some(hit.id);
                                    }
                                }
                            }

                            // 2. Quick music preview (top artist/album + up to 4 tracks + quick artists/albums).
                            let mut queue: Vec<&SearchTrack> = Vec::new();
                            if fresh_answer {
                                if let Some(TopResult::Track(t)) = &a.top {
                                    queue.push(t);
                                }
                                queue.extend(a.tracks.iter());
                            }
                            let picks: std::sync::Arc<[SearchPick]> = queue.iter().map(|t| t.pick()).collect();
                            let context = nikgob_view::QueueOrigin::Search { service: None };

                            let has_top_entity = fresh_answer && matches!(a.top, Some(TopResult::Artist(_) | TopResult::Album(_)));
                            let has_music = fresh_answer
                                && (has_top_entity || !queue.is_empty() || !a.artists.is_empty() || !a.albums.is_empty());

                            if has_music {
                                if has_settings {
                                    preview_divider(ui);
                                }
                                preview_label(ui, i18n::search().preview_music, loading);

                                if let Some(top @ (TopResult::Artist(_) | TopResult::Album(_))) = &a.top {
                                    let tv = top_view(top, &picks, &context);
                                    if preview_entity_row(
                                        ui,
                                        &tv.salt,
                                        &tv.title,
                                        &tv.line,
                                        tv.image.as_deref(),
                                        tv.shape,
                                    ) {
                                        if let Some(r) = tv.open {
                                            res.nav = Some(r);
                                        } else if let Some(cmd) = tv.play {
                                            out.push(cmd);
                                            res.played = true;
                                        }
                                    }
                                }

                                for (idx, tr) in queue.iter().take(4).enumerate() {
                                    if preview_track_row(ui, idx, tr) {
                                        out.push(Command::PlaySearch {
                                            tracks: picks.to_vec(),
                                            start: idx,
                                            context: context.clone(),
                                        });
                                        res.played = true;
                                    }
                                }

                                // Up to 2 extra quick artist/album rows (skip duplicating top).
                                let mut extra = 0usize;
                                for ar in &a.artists {
                                    if extra >= 2 {
                                        break;
                                    }
                                    let same_as_top = match (&a.top, ar) {
                                        (Some(TopResult::Artist(SearchArtist::Library(x))), SearchArtist::Library(y)) => x.id == y.id,
                                        (Some(TopResult::Artist(SearchArtist::Stream(x))), SearchArtist::Stream(y)) => x.remote == y.remote,
                                        _ => false,
                                    };
                                    if same_as_top {
                                        continue;
                                    }
                                    let (salt, title, sub, img, route) = match ar {
                                        SearchArtist::Library(c) => (
                                            format!("pa-l-{}", c.id),
                                            c.name.as_str(),
                                            i18n::sound_facts().tag_artist,
                                            c.image.as_ref().map(|i| i.uri()),
                                            Route::Artist(c.id),
                                        ),
                                        SearchArtist::Stream(c) => (
                                            format!("pa-s-{}", c.remote),
                                            c.name.as_str(),
                                            i18n::sound_facts().tag_artist,
                                            c.image_url.clone(),
                                            match c.artist {
                                                Some(id) => Route::Artist(id),
                                                None => Route::Stream(StreamPage::Artist(c.remote.clone())),
                                            },
                                        ),
                                    };
                                    if preview_entity_row(ui, &salt, title, sub, img.as_deref(), MaterialShape::Circle) {
                                        res.nav = Some(route);
                                    }
                                    extra += 1;
                                }
                                if extra < 2 {
                                    for al in &a.albums {
                                        if extra >= 2 {
                                            break;
                                        }
                                        let same_as_top = match (&a.top, al) {
                                            (Some(TopResult::Album(SearchAlbum::Library(x))), SearchAlbum::Library(y)) => x.id == y.id,
                                            (Some(TopResult::Album(SearchAlbum::Stream(x))), SearchAlbum::Stream(y)) => x.remote == y.remote,
                                            _ => false,
                                        };
                                        if same_as_top {
                                            continue;
                                        }
                                        let (salt, title, sub, img, route) = match al {
                                            SearchAlbum::Library(r) => (
                                                format!("pal-l-{}", r.id),
                                                r.title.as_str(),
                                                album_line(&r.artist, r.year),
                                                r.cover.as_ref().map(|i| i.uri()),
                                                Route::Release(r.id),
                                            ),
                                            SearchAlbum::Stream(c) => (
                                                format!("pal-s-{}", c.remote),
                                                c.title.as_str(),
                                                album_line(&c.artist, c.year),
                                                c.cover_url.clone(),
                                                Route::Stream(StreamPage::Album(c.remote.clone())),
                                            ),
                                        };
                                        if preview_entity_row(ui, &salt, title, &sub, img.as_deref(), MaterialShape::Square) {
                                            res.nav = Some(route);
                                        }
                                        extra += 1;
                                    }
                                }
                            } else if loading && !has_settings {
                                ui.horizontal(|ui| {
                                    ui.add_space(6.0);
                                    ui.add(LoadingIndicator::new().size(18.0));
                                    ui.add_space(6.0);
                                    ui.label(TypeRole::BodyMedium.style().rich(i18n::search().searching, s.on_surface_variant));
                                });
                                ui.add_space(4.0);
                            } else if !has_settings {
                                ui.horizontal(|ui| {
                                    ui.add_space(6.0);
                                    ui.label(TypeRole::BodyMedium.style().rich(i18n::search().no_results, s.on_surface_variant));
                                });
                                ui.add_space(4.0);
                            }
                        });

                    // 3. Sticky footer: «Все результаты для «…» · Enter» to open dedicated Search Page.
                    preview_divider(ui);
                    if preview_all_results_footer(ui, q) {
                        res.open_full_page = true;
                    }
                };
                if glass {
                    crate::glass::with_glass_scope(ctx, || paint_inner(ui));
                } else {
                    paint_inner(ui);
                }
            });
            let panel = inner.response.rect;
            if glass {
                crate::glass::Glass::new(panel)
                    .squircle(crate::glass::PANEL_RADIUS)
                    .large(true)
                    .paint_at(ui.painter(), bg_slot);
            } else {
                let shadow_shape = {
                    // Material 3 Level 3 two-layer soft shadow + tonal container surface.
                    let mut shapes = Vec::with_capacity(4);
                    let rounding = egui::CornerRadius::same(shape::LARGE as u8);
                    for layer in crate::tokens::Elevation::Level3.shadow_layers(theme.dark) {
                        if layer.color.a() > 0 {
                            shapes.push(egui::Shape::from(layer.as_shape(panel, rounding)));
                        }
                    }
                    shapes.push(egui::Shape::rect_filled(
                        panel,
                        rounding,
                        s.surface_container_high,
                    ));
                    shapes.push(egui::Shape::rect_stroke(
                        panel,
                        rounding,
                        Stroke::new(1.0, s.outline_variant.gamma_multiply(0.35)),
                        egui::StrokeKind::Inside,
                    ));
                    egui::Shape::Vec(shapes)
                };
                ui.painter().set(bg_slot, shadow_shape);
            }
        });

    res.rect = area_resp.response.rect;
    res
}

const PREVIEW_INSET: i8 = 8;
const HISTORY_HEIGHT: f32 = 40.0;
const HISTORY_GAP: f32 = 2.0;

fn preview_bounds(row: Rect) -> Rect {
    row.shrink2(vec2(f32::from(PREVIEW_INSET), 0.0))
}

fn preview_highlight(bounds: Rect) -> Rect {
    bounds.shrink2(vec2(0.0, 4.0))
}

struct HistoryRow {
    highlight: Rect,
    query: Rect,
    remove: Rect,
}

impl HistoryRow {
    fn new(row: Rect) -> Self {
        let bounds = preview_bounds(row);
        let highlight = preview_highlight(bounds);
        let remove = Rect::from_center_size(bounds.right_center() - vec2(20.0, 0.0), vec2(32.0, 32.0));
        let mut query = bounds;
        query.set_right(remove.left() - 6.0);
        Self { highlight, query, remove }
    }

    fn on_remove(&self, pos: egui::Pos2) -> bool {
        self.remove.center().distance(pos) <= self.remove.width() * 0.5
    }
}

// egui can pick a nearby widget in a gap. Check the actual pointer against
// the target, retaining keyboard/accessibility clicks without a pointer.
fn preview_action(resp: egui::Response, contains: impl Fn(egui::Pos2) -> bool) -> (bool, bool) {
    let inside = |p| resp.interact_rect.contains(p) && contains(p);
    let hovered = resp.hover_pos().is_some_and(inside) && !crate::suppress_hover(&resp.ctx);
    if hovered {
        resp.ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let clicked = resp.clicked() && resp.interact_pointer_pos().is_none_or(inside);
    (hovered, clicked)
}

fn preview_history(ui: &mut Ui, state: &ViewState, res: &mut PreviewOut, out: &mut Vec<Command>) {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let title = i18n::search().recent_searches;
    let clear_label = i18n::common().clear;
    let mut remove: Option<usize> = None;

    // Reserve Clear first so a long title cannot push it out of a narrow dropdown.
    // Clip the XS button's usual 48 dp target to the 32 dp header.
    let (_, header) = ui.allocate_space(vec2(ui.available_width(), Size::Xs.height()));
    let header = preview_bounds(header);
    let mut actions = ui.new_child(UiBuilder::new().max_rect(header).layout(Layout::right_to_left(Align::Center)));
    actions.shrink_clip_rect(header);
    let clear = actions.add(Button::new(clear_label).style(Style::Text).size(Size::Xs).id_salt("search-hist-clear"));
    let (_, clear_all) = preview_action(clear, |_| true);
    let title = crate::components::text_line(
        ui.painter(), title, TypeRole::LabelLarge.style(), s.on_surface_variant, actions.available_width(),
    );
    let at = header.left_center() - vec2(0.0, title.size().y * 0.5);
    ui.painter().galley(at, title, s.on_surface_variant);
    ui.add_space(4.0);

    egui::ScrollArea::vertical()
        .id_salt("search-hist-scroll")
        .max_height(320.0)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = HISTORY_GAP;
            for (idx, item) in state.prefs.search_history.iter().take(10).enumerate() {
                let (id, rect) = ui.allocate_space(vec2(ui.available_width(), HISTORY_HEIGHT));
                let row = HistoryRow::new(rect);
                let resp = ui.interact(row.query, id, Sense::click());
                let remove_resp = ui.interact(row.remove, ui.id().with(("search-hist-rm", idx)), Sense::click());
                let (row_hovered, picked) = preview_action(resp, |_| true);
                let (remove_hovered, removed) = preview_action(remove_resp, |p| row.on_remove(p));
                if row_hovered {
                    let fill = if theme.glass.is_some() {
                        row_hover(ui)
                    } else {
                        s.on_surface.gamma_multiply(crate::tokens::state::HOVER)
                    };
                    paint::container(ui.painter(), row.highlight, Radii::all(shape::SMALL), fill, Stroke::NONE);
                }
                // Leading tonal circular badge with search icon (M3 docked search list item).
                let badge_center = row.highlight.left_center() + vec2(20.0, 0.0);
                let badge_bg = if theme.glass.is_some() {
                    crate::glass::inner_fill(&theme, 0.9)
                } else {
                    s.surface_container_highest
                };
                ui.painter().circle_filled(badge_center, 14.0, badge_bg);
                let icon_rect = Rect::from_center_size(badge_center, vec2(18.0, 18.0));
                Icon::Search.widget(false, s.on_surface_variant, 18.0).paint_at(ui, icon_rect);

                // Query label vertically centered between leading badge and trailing remove button.
                let text_rect = Rect::from_min_max(pos2(badge_center.x + 24.0, rect.top()), row.query.max);
                let mut tui = ui.new_child(
                    UiBuilder::new()
                        .max_rect(text_rect)
                        .layout(Layout::left_to_right(Align::Center))
                        .id_salt(("search-hist-txt", idx)),
                );
                tui.add(egui::Label::new(TypeRole::BodyLarge.style().rich(item, s.on_surface)).truncate());

                // Trailing remove action with M3 circular state layer.
                let remove_center = row.remove.center();
                if remove_hovered {
                    let fill = s.on_surface.gamma_multiply(crate::tokens::state::HOVER);
                    ui.painter().circle_filled(remove_center, row.remove.width() * 0.5, fill);
                }
                let close_rect = Rect::from_center_size(remove_center, vec2(18.0, 18.0));
                let close_color = if remove_hovered { s.on_surface } else { s.on_surface_variant };
                Icon::Close.widget(false, close_color, 18.0).paint_at(ui, close_rect);

                if removed {
                    remove = Some(idx);
                } else if picked {
                    res.pick_query = Some(item.clone());
                }
            }
        });

    if clear_all {
        out.push(Command::SetPref(nikgob_view::PrefPatch::SearchHistory(Vec::new())));
    } else if let Some(idx) = remove {
        let mut next = state.prefs.search_history.clone();
        if idx < next.len() {
            next.remove(idx);
            out.push(Command::SetPref(nikgob_view::PrefPatch::SearchHistory(next)));
        }
    }
}

// Reserve the whole row once. Painting icons with ui.put would move the
// layout cursor back to the bottom of the icon and overlap the next row.
fn preview_row(ui: &mut Ui, height: f32) -> (Rect, bool, bool) {
    let (id, row) = ui.allocate_space(vec2(ui.available_width(), height));
    let rect = preview_bounds(row);
    let (hovered, clicked) = preview_action(ui.interact(rect, id, Sense::click()), |_| true);
    if hovered {
        paint::container(ui.painter(), preview_highlight(rect), Radii::all(shape::SMALL), row_hover(ui), Stroke::NONE);
    }
    (rect, hovered, clicked)
}

fn preview_url_row(ui: &mut Ui, url: &str, res: &mut PreviewOut) {
    let s = Theme::get(ui.ctx()).scheme;
    let title = i18n::search().open_link_in_player;
    let (rect, _, clicked) = preview_row(ui, 52.0);
    let icon_rect = Rect::from_center_size(pos2(rect.left() + 24.0, rect.center().y), vec2(22.0, 22.0));
    Icon::OpenInNew.widget(false, s.primary, 22.0).paint_at(ui, icon_rect);
    let inner = Rect::from_min_max(pos2(rect.left() + 48.0, rect.top() + 6.0), pos2(rect.right() - 68.0, rect.bottom() - 6.0));
    let mut tui = ui.new_child(UiBuilder::new().max_rect(inner).layout(Layout::top_down(Align::Min)).id_salt("prev-url"));
    tui.add(egui::Label::new(TypeRole::TitleSmall.emphasized().rich(title, s.primary)).truncate());
    tui.add(egui::Label::new(TypeRole::BodySmall.style().rich(url, s.on_surface_variant)).truncate());
    preview_keycap(ui, pos2(rect.right() - 34.0, rect.center().y), "Enter");
    if clicked {
        res.open_url = Some(url.to_owned());
    }
}

fn preview_label(ui: &mut Ui, text: &str, loading: bool) {
    let s = Theme::get(ui.ctx()).scheme;
    ui.horizontal(|ui| {
        ui.add_space(6.0);
        ui.label(TypeRole::LabelMedium.emphasized().rich(text, s.on_surface_variant));
        if loading {
            ui.add_space(4.0);
            ui.add(LoadingIndicator::new().size(14.0));
        }
    });
}

fn preview_divider(ui: &mut Ui) {
    let theme = Theme::get(ui.ctx());
    let stroke = crate::glass::surface::divider(&theme, true)
        .unwrap_or_else(|| Stroke::new(1.0, theme.scheme.outline_variant));
    ui.add_space(4.0);
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().line_segment([r.left_center(), r.right_center()], stroke);
    ui.add_space(4.0);
}

fn preview_track_row(ui: &mut Ui, idx: usize, tr: &SearchTrack) -> bool {
    let s = Theme::get(ui.ctx()).scheme;
    let (title, artist, img, local, salt) = match tr {
        SearchTrack::Library(r) => (
            r.title.as_str(),
            r.artist.as_str(),
            r.cover.as_ref().map(|c| c.uri()),
            r.has_local && !r.temporary,
            format!("pt-l-{idx}-{}", r.id),
        ),
        SearchTrack::Stream(r) => (
            r.title.as_str(),
            r.artist.as_str(),
            r.cover_url.clone(),
            r.has_local && !r.temporary,
            format!("pt-s-{idx}-{}", r.remote),
        ),
    };
    let (rect, hovered, clicked) = preview_row(ui, 48.0);
    let img_rect = Rect::from_center_size(pos2(rect.left() + 26.0, rect.center().y), vec2(36.0, 36.0));
    widgets::shape_image(ui, img.as_deref(), &widgets::initials(title), img_rect, MaterialShape::Square);

    let sub = if local {
        format!("{artist} · {}", i18n::pages().you_have)
    } else {
        artist.to_owned()
    };
    let text_rect = Rect::from_min_max(pos2(rect.left() + 54.0, rect.top() + 5.0), pos2(rect.right() - 40.0, rect.bottom() - 5.0));
    let mut tui = ui.new_child(
        UiBuilder::new()
            .max_rect(text_rect)
            .layout(Layout::top_down(Align::Min).with_main_align(Align::Center))
            .id_salt(&salt),
    );
    tui.add(egui::Label::new(TypeRole::BodyMedium.emphasized().rich(title, s.on_surface)).truncate());
    tui.add(egui::Label::new(TypeRole::BodySmall.style().rich(sub, s.on_surface_variant)).truncate());

    let play_col = if hovered { s.primary } else { s.on_surface_variant };
    let play_rect = Rect::from_center_size(pos2(rect.right() - 20.0, rect.center().y), vec2(20.0, 20.0));
    Icon::PlayArrow.widget(hovered, play_col, 20.0).paint_at(ui, play_rect);

    clicked
}

fn preview_entity_row(
    ui: &mut Ui,
    salt: &str,
    title: &str,
    sub: &str,
    img: Option<&str>,
    shape_kind: MaterialShape,
) -> bool {
    let s = Theme::get(ui.ctx()).scheme;
    let (rect, _, clicked) = preview_row(ui, 48.0);
    let img_rect = Rect::from_center_size(pos2(rect.left() + 26.0, rect.center().y), vec2(36.0, 36.0));
    widgets::shape_image(ui, img, &widgets::initials(title), img_rect, shape_kind);

    let text_rect = Rect::from_min_max(pos2(rect.left() + 54.0, rect.top() + 5.0), pos2(rect.right() - 36.0, rect.bottom() - 5.0));
    let mut tui = ui.new_child(
        UiBuilder::new()
            .max_rect(text_rect)
            .layout(Layout::top_down(Align::Min).with_main_align(Align::Center))
            .id_salt(salt),
    );
    tui.add(egui::Label::new(TypeRole::BodyMedium.emphasized().rich(title, s.on_surface)).truncate());
    tui.add(egui::Label::new(TypeRole::BodySmall.style().rich(sub, s.on_surface_variant)).truncate());

    let arrow_rect = Rect::from_center_size(pos2(rect.right() - 18.0, rect.center().y), vec2(18.0, 18.0));
    Icon::ArrowForward.widget(false, s.on_surface_variant, 18.0).paint_at(ui, arrow_rect);

    clicked
}

fn preview_all_results_footer(ui: &mut Ui, q: &str) -> bool {
    let s = Theme::get(ui.ctx()).scheme;
    let label = i18n::search::fmt_all_results_for(q);
    let (rect, _, clicked) = preview_row(ui, 42.0);
    let icon_rect = Rect::from_center_size(pos2(rect.left() + 22.0, rect.center().y), vec2(20.0, 20.0));
    Icon::Search.widget(false, s.primary, 20.0).paint_at(ui, icon_rect);

    let text_rect = Rect::from_min_max(pos2(rect.left() + 44.0, rect.top()), pos2(rect.right() - 68.0, rect.bottom()));
    let mut tui = ui.new_child(
        UiBuilder::new()
            .max_rect(text_rect)
            .layout(Layout::left_to_right(Align::Center))
            .id_salt("prev-all-footer"),
    );
    tui.add(egui::Label::new(TypeRole::TitleSmall.emphasized().rich(label, s.primary)).truncate());
    preview_keycap(ui, pos2(rect.right() - 32.0, rect.center().y), "Enter");

    clicked
}

fn preview_keycap(ui: &mut Ui, center: egui::Pos2, key: &str) {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let g = ui.painter().layout_job(TypeRole::LabelSmall.emphasized().job(key.to_owned(), s.on_surface_variant));
    let rect = Rect::from_center_size(center, vec2(g.size().x + 14.0, 22.0));
    let fill = if theme.glass.is_some() { crate::glass::inner_fill(&theme, 0.8) } else { s.surface_container };
    let border = crate::glass::surface::divider(&theme, true).unwrap_or_else(|| Stroke::new(1.0, s.outline_variant));
    paint::container(ui.painter(), rect, Radii::all(6.0), fill, border);
    ui.painter().galley(pos2(rect.center().x - g.size().x * 0.5, rect.center().y - g.size().y * 0.5), g, s.on_surface_variant);
}

/// A preview row's hover fill: on glass a tonal layer, not another surface.
fn row_hover(ui: &Ui) -> egui::Color32 {
    let theme = Theme::get(ui.ctx());
    if theme.glass.is_some() { crate::glass::inner_fill(&theme, 0.9) } else { theme.scheme.surface_container_highest }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_highlights_are_inset_and_separated() {
        for (width, pad) in [(260.0, 12.0), (1024.0, 14.0)] {
            let panel = Rect::from_min_size(pos2(14.0, 67.0), vec2(width, 180.0));
            let slot = Rect::from_min_size(panel.min + vec2(pad, 48.0), vec2(width - 2.0 * pad, HISTORY_HEIGHT));
            let row = HistoryRow::new(slot);
            let next = HistoryRow::new(slot.translate(vec2(0.0, HISTORY_HEIGHT + HISTORY_GAP)));
            assert!(panel.contains_rect(row.highlight));
            assert_eq!(row.highlight.left() - panel.left(), pad + 8.0);
            assert_eq!(panel.right() - row.highlight.right(), pad + 8.0);
            assert_eq!(row.highlight.height(), 32.0);
            assert_eq!(row.highlight.center(), slot.center());
            assert_eq!(next.highlight.top() - row.highlight.bottom(), 10.0);
            assert!(!row.query.intersects(next.query));
            assert!(!row.remove.intersects(next.remove));
        }
    }

    #[test]
    fn history_remove_circle_is_inside_row_and_disjoint_from_query() {
        let slot = Rect::from_min_size(pos2(24.0, 42.0), vec2(220.0, HISTORY_HEIGHT));
        let row = HistoryRow::new(slot);
        assert!(slot.contains_rect(row.query));
        assert!(slot.shrink(4.0).contains_rect(row.remove));
        assert_eq!(row.query.height(), 40.0);
        assert_eq!(row.remove.size(), vec2(32.0, 32.0));
        assert_eq!(row.remove.center(), slot.right_center() - vec2(28.0, 0.0));
        assert!(!row.query.intersects(row.remove));
        assert_eq!(row.remove.left() - row.query.right(), 6.0);
        assert!(row.on_remove(row.remove.center()));
        assert!(row.on_remove(row.remove.left_center()));
        assert!(!row.on_remove(row.remove.min));
        assert!(!row.on_remove(row.query.right_center()));
    }

    #[test]
    fn painting_history_icons_preserves_row_stride_and_clear_target() {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        crate::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        crate::icons::install(&ctx);
        let mut state = ViewState::default();
        state.prefs.search_history = vec!["first".into(), "second".into()];
        ctx.run_ui(Default::default(), |ui| {
            ui.set_width(400.0);
            ui.style_mut().interaction.selectable_labels = false;
            preview_history(ui, &state, &mut PreviewOut::default(), &mut Vec::new());
        })
        .drop_without_applying_deltas();

        let targets = ctx.interactive_rects_last_pass();
        let queries: Vec<_> = targets.iter().filter(|r| r.height() == 40.0).collect();
        let clear = targets.iter().find(|r| r.height() == 32.0 && r.width() > 32.0).unwrap();
        assert_eq!(queries.len(), 2);
        assert!(clear.bottom() < queries[0].top());
        assert_eq!(queries[1].top() - queries[0].bottom(), 2.0);
        for query in queries {
            let remove = Rect::from_min_size(query.max + vec2(6.0, -36.0), vec2(32.0, 32.0));
            assert!(targets.contains(&remove));
        }
    }
}
