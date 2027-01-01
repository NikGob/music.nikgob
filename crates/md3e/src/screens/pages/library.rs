//! Библиотека: a header with «только скачанное», the view and the sort (the
//! instant filter is the search bar over the page); «Всё» as
//! an overview (rows of playlists, the latest and the most played albums,
//! the first rows of the album grid, artists), each section leading on to
//! its tab; albums under headers that follow the sort; a virtualized track
//! table on «Треки».

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use egui::{Align, Id, Rect, Sense, Stroke, Ui, UiBuilder, Widget as _, pos2, vec2};
use nikgob_view::{
    ArtistCard, Command, LibraryTab, PlaylistCard, ReleaseCard, ReleaseSort, ReleaseType, Route, TrackRow,
    TrackSort, ViewState,
};
use nikgob_core::i18n;

use super::{PageState, shelf, widgets};
use crate::{
    Icon, Theme, TypeRole,
    components::{
        Card, ConnectedGroup, Equalizer, FilterChip, IconButton, Leading, ListItem, LoadingIndicator, Menu,
        MenuItem, Radii, Size, Style, anim, paint,
    },
    screens::common,
    tokens::{shape, state as state_layer},
};

fn tab_list() -> [(LibraryTab, &'static str); 7] {
    let s = i18n::library();
    [
        (LibraryTab::All, s.tab_all),
        (LibraryTab::Playlists, s.tab_playlists),
        (LibraryTab::Albums, s.tab_albums),
        (LibraryTab::Artists, s.tab_artists),
        (LibraryTab::Tracks, s.tab_tracks),
        (LibraryTab::Downloaded, s.tab_downloaded),
        (LibraryTab::Trash, s.tab_trash),
    ]
}

fn sorts() -> [(ReleaseSort, &'static str); 4] {
    let s = i18n::library();
    [
        (ReleaseSort::Artist, s.sort_artist),
        (ReleaseSort::Title, s.sort_title),
        (ReleaseSort::Year, s.sort_year),
        (ReleaseSort::Added, s.sort_added),
    ]
}

/// The «Любимые» chip of «Альбомы» (after «Всё», «Альбомы», «Синглы», «EP»).
const LIKED_FILTER: usize = 4;

/// Artist avatars in grids and rows.
const AVATAR: f32 = 136.0;

/// Grid (false) or list (true) for playlists, releases and artists.
fn list_view(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(Id::new("lib-list-view"))).unwrap_or(false)
}

pub(super) fn set_list_view(ctx: &egui::Context, list: bool) {
    ctx.data_mut(|d| d.insert_temp(Id::new("lib-list-view"), list));
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

pub fn show(ui: &mut Ui, state: &ViewState, pages: &mut PageState, out: &mut Vec<Command>) -> Option<Route> {
    let lib = &state.library;
    header(ui, state, pages, out);
    ui.add_space(8.0);
    tabs(ui, pages, lib.track_sort, out);
    if std::mem::take(&mut pages.reopen_library_tab) {
        let tab = pages.library_tab;
        open_tab(pages, tab, lib.track_sort, out);
    }
    ui.add_space(16.0);

    let tab = pages.library_tab;
    if tab == LibraryTab::Trash {
        return trash(ui, state, pages, out);
    }
    if tab == LibraryTab::Downloaded {
        return downloaded(ui, state, pages, out);
    }
    if !lib.loaded {
        // A short wait (the library is read at start): the indicator alone.
        ui.add_space(48.0);
        ui.vertical_centered(|ui| ui.add(LoadingIndicator::new()));
        return None;
    }
    if lib.releases.is_empty() && lib.playlists.len() <= 1 && lib.artists.is_empty() && lib.track_count == 0 {
        if widgets::empty_state(
            ui,
            Icon::LibraryMusic,
            i18n::library().empty_title,
            i18n::library().empty_body,
            Some(i18n::pages().add_folder),
        ) {
            super::dialogs::folder(|d| d, Command::ImportFolder, out);
        }
        return None;
    }
    if tab == LibraryTab::Tracks {
        filter_tracks(pages, out);
        return tracks(ui, state, pages, out);
    }
    let words = shelf::words(&pages.library_filter);
    let is_list = list_view(ui.ctx());
    match tab {
        LibraryTab::All if words.is_empty() => overview(ui, state, pages, out, is_list),
        LibraryTab::All => found(ui, state, pages, out, &words, is_list),
        LibraryTab::Playlists => playlists_tab(ui, state, pages, out, &words, is_list),
        LibraryTab::Albums => albums_tab(ui, state, pages, out, &words, is_list),
        LibraryTab::Artists => artists_tab(ui, state, pages, out, &words, is_list),
        LibraryTab::Tracks | LibraryTab::Downloaded | LibraryTab::Trash => None,
    }
}

/// «Треки» asks the runtime for what the filter matches, once per change.
fn filter_tracks(pages: &mut PageState, out: &mut Vec<Command>) {
    let q = pages.library_filter.trim();
    if q != pages.track_filter_sent {
        pages.track_filter_sent = q.to_owned();
        out.push(Command::FilterTracks(q.to_owned()));
    }
}

/// The title, then at the end of its row the tools of the tab:
/// «только скачанное», the view and the sort, close together. The filter
/// is the search bar over the page ([`super::library_bar`]).
fn header(ui: &mut Ui, state: &ViewState, pages: &mut PageState, out: &mut Vec<Command>) {
    let s = Theme::get(ui.ctx()).scheme;
    let tab = pages.library_tab;
    let lib = &state.library;
    let row = vec2(ui.available_width(), 48.0);
    ui.allocate_ui_with_layout(row, egui::Layout::left_to_right(Align::Center), |ui| {
        ui.label(TypeRole::HeadlineMedium.style().rich(i18n::nav().library, s.on_surface));
        if matches!(tab, LibraryTab::Trash | LibraryTab::Downloaded) {
            return;
        }
        let narrow = ui.available_width() < 480.0;
        let sorts = matches!(tab, LibraryTab::All | LibraryTab::Albums);
        let views = tab != LibraryTab::Tracks;
        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            // The sort orders the album grid (the table sorts by its header).
            if sorts {
                sort_button(ui, lib.release_sort, narrow, out);
            }
            if views {
                let is_list = list_view(ui.ctx());
                // The group lays out left to right inside this right-to-left row.
                let picked = ui
                    .allocate_ui_with_layout(vec2(82.0, 40.0), egui::Layout::left_to_right(Align::Center), |ui| {
                    ConnectedGroup::new("lib-view", &[i18n::library().view_grid, i18n::library().view_list])
                            .icons(&[Icon::GridView, Icon::ViewList])
                            .show(ui, usize::from(is_list))
                    })
                    .inner;
                if let Some(i) = picked {
                    set_list_view(ui.ctx(), i == 1);
                }
            }
            only_downloaded(ui, state, out);
        });
    });
}

fn sort_button(ui: &mut Ui, cur: ReleaseSort, narrow: bool, out: &mut Vec<Command>) {
    let label = sorts().iter().find(|s| s.0 == cur).map_or(i18n::library().sort, |s| s.1);
    let resp = if narrow {
        ui.add(IconButton::new(Icon::Sort).tooltip(i18n::library::fmt_sort_tooltip(label)).id_salt("lib-sort"))
    } else {
        ui.add(crate::components::Button::new(label).icon(Icon::Sort).style(Style::Text).id_salt("lib-sort"))
    };
    let mut menu = Menu::new("lib-sort-menu").align_right(true);
    for (sort, label) in sorts() {
        menu = menu.item(MenuItem::new(label).selected(cur == sort));
    }
    if let Some(i) = menu.attach(&resp)
        && sorts()[i].0 != cur
    {
        out.push(Command::SortReleases(sorts()[i].0));
    }
}

/// «Только скачанное»: a filled toggle icon button,
/// its tooltip saying what it does in either state.
fn only_downloaded(ui: &mut Ui, state: &ViewState, out: &mut Vec<Command>) {
    let on = state.prefs.library_only_downloaded;
    let resp = ui.add(
        IconButton::new(Icon::DownloadDone)
            .style(Style::Filled)
            .selected(on)
            .tooltip(if on {
                i18n::library().only_downloaded_on
            } else {
                i18n::library().only_downloaded_off
            })
            .id_salt("lib-only-downloaded"),
    );
    if resp.clicked() {
        out.push(Command::SetPref(nikgob_view::PrefPatch::LibraryOnlyDownloaded(!on)));
    }
}

/// What the filter looks through on each tab (the bar's placeholder).
pub(super) fn filter_hint(tab: LibraryTab) -> &'static str {
    match tab {
        LibraryTab::Playlists => i18n::library().hint_playlists,
        LibraryTab::Albums => i18n::library().hint_albums,
        LibraryTab::Artists => i18n::library().hint_artists,
        LibraryTab::Tracks => i18n::library().hint_tracks,
        LibraryTab::All | LibraryTab::Downloaded | LibraryTab::Trash => i18n::library().hint_default,
    }
}

fn tabs(ui: &mut Ui, pages: &mut PageState, track_sort: TrackSort, out: &mut Vec<Command>) {
    let tabs = tab_list();
    let labels = tabs.map(|(_, label)| label);
    let idx = tabs.iter().position(|t| t.0 == pages.library_tab).unwrap_or(0);
    let tabs_w = super::connected_width(ui, &labels);
    let draw = |ui: &mut Ui| {
        ui.allocate_ui_with_layout(vec2(tabs_w, 40.0), egui::Layout::left_to_right(Align::Center), |ui| {
            ConnectedGroup::new("lib-tabs", &labels).show(ui, idx)
        })
        .inner
    };
    let picked = if ui.available_width() < 680.0_f32.max(tabs_w) {
        crate::horizontal_scroll(ui, "lib-tabs-scroll").show(ui, |ui| {
            ui.set_min_width(tabs_w + 8.0);
            draw(ui)
        }).inner
    } else {
        draw(ui)
    };
    if let Some(i) = picked {
        open_tab(pages, tabs[i].0, track_sort, out);
    }
}

fn open_tab(pages: &mut PageState, tab: LibraryTab, track_sort: TrackSort, out: &mut Vec<Command>) {
    pages.library_tab = tab;
    if tab == LibraryTab::Tracks {
        pages.track_window = (0, 0);
        out.push(Command::LoadTracks { offset: 0, limit: 200, sort: track_sort });
    }
    if tab == LibraryTab::Trash {
        out.push(Command::LoadTrash);
    }
    if tab == LibraryTab::Downloaded {
        out.push(Command::LoadDownloaded);
    }
}

/// A quiet line at the top of a tab: what is there, and the tab's own
/// controls at its end.
fn count_line(ui: &mut Ui, text: &str, add: impl FnOnce(&mut Ui)) {
    let s = Theme::get(ui.ctx()).scheme;
    ui.allocate_ui_with_layout(vec2(ui.available_width(), 40.0), egui::Layout::left_to_right(Align::Center), |ui| {
        ui.label(TypeRole::LabelLarge.style().rich(text, s.on_surface_variant));
        ui.with_layout(egui::Layout::right_to_left(Align::Center), add);
    });
    ui.add_space(8.0);
}


/// «Ничего не найдено» for the filter, with «Сбросить» (also the chips).
fn no_results(ui: &mut Ui, pages: &mut PageState) {
    // The title and what to do next, no line under it.
    let q = pages.library_filter.trim().to_owned();
    if q.is_empty() {
        if widgets::empty_state(ui, Icon::Search, i18n::library().no_results, "", Some(i18n::common().reset)) {
            pages.release_filter = 0;
            pages.release_source = 0;
        }
    } else if widgets::empty_state(ui, Icon::Search, i18n::library().no_results, "", Some(i18n::library().search_everywhere)) {
        pages.search_everywhere = Some(q);
    }
}

/// «Всё»: the library at a glance, every section leading on to its tab.
fn overview(
    ui: &mut Ui,
    state: &ViewState,
    pages: &mut PageState,
    out: &mut Vec<Command>,
    is_list: bool,
) -> Option<Route> {
    let lib = &state.library;
    let mut nav = None;
    widgets::edition_offers(ui, state, None, out);
    let cols = widgets::columns(ui.available_width(), widgets::CARD_W);
    let apart = !state.prefs.liked_albums_with_playlists;
    let sections = shelf::overview(shelf::Counts {
        liked_albums: if apart { lib.liked_albums.len() } else { 0 },
        recent: lib.recently_added.len(),
        often: lib.often_played.len(),
        albums: lib.releases.len(),
        artists: lib.artists.len(),
    });
    for (n, section) in sections.into_iter().enumerate() {
        if n > 0 {
            ui.add_space(widgets::SECTION_GAP);
        }
        match section {
            shelf::Overview::Playlists => {
                if widgets::section_header(ui, i18n::library().tab_playlists, true) {
                    open_tab(pages, LibraryTab::Playlists, lib.track_sort, out);
                }
                // «Новый плейлист» first, then every playlist (and liked
                // album, when they sit together).
                let items = shelf_items(lib, &[], !apart);
                widgets::card_row_virtual(ui, "lib-playlists", items.len() + 1, widgets::CARD_W, |ui, i| match i {
                    0 => new_playlist_card(ui, pages, widgets::CARD_W),
                    i => nav = shelf_card(ui, items[i - 1], widgets::CARD_W, pages, out).or(nav.take()),
                });
            }
            shelf::Overview::LikedAlbums => {
                if widgets::section_header(ui, i18n::nav().liked_albums, true) {
                    pages.release_filter = LIKED_FILTER;
                    open_tab(pages, LibraryTab::Albums, lib.track_sort, out);
                }
                widgets::card_row_virtual(ui, "lib-liked-albums", lib.liked_albums.len(), widgets::CARD_W, |ui, i| {
                    nav = widgets::release_card(ui, &lib.liked_albums[i].1, widgets::CARD_W, "lib-liked", out).or(nav.take());
                });
            }
            shelf::Overview::RecentlyAdded => {
                if widgets::section_header(ui, i18n::library().recently_added, true) {
                    // The whole list in the same order.
                    if lib.release_sort != ReleaseSort::Added {
                        out.push(Command::SortReleases(ReleaseSort::Added));
                    }
                    open_tab(pages, LibraryTab::Albums, lib.track_sort, out);
                }
                widgets::card_row(ui, "lib-recent", |ui| {
                    for r in &lib.recently_added {
                        nav = widgets::release_card(ui, r, widgets::CARD_W, "recent", out).or(nav.take());
                    }
                });
            }
            shelf::Overview::OftenPlayed => {
                // A top of its own: no tab holds this order.
                widgets::section_header(ui, i18n::library().often_played, false);
                widgets::card_row(ui, "lib-often", |ui| {
                    for r in &lib.often_played {
                        nav = widgets::release_card(ui, r, widgets::CARD_W, "often", out).or(nav.take());
                    }
                });
            }
            shelf::Overview::Albums => {
                let total = lib.releases.len();
                let shown = shelf::overview_albums(total, if is_list { 4 } else { cols });
                let all = i18n::library::fmt_all_count(total);
                let action = (shown < total).then_some((all.as_str(), Icon::ArrowForward));
                if widgets::section_header_with(ui, i18n::library().tab_albums, action) {
                    open_tab(pages, LibraryTab::Albums, lib.track_sort, out);
                }
                let first: Vec<&ReleaseCard> = lib.releases.iter().take(shown).collect();
                nav = release_items(ui, &first, is_list, "ov", out).or(nav);
            }
            shelf::Overview::Artists => {
                if widgets::section_header(ui, i18n::library().tab_artists, true) {
                    open_tab(pages, LibraryTab::Artists, lib.track_sort, out);
                }
                widgets::card_row_virtual(ui, "lib-artists", lib.artists.len(), AVATAR, |ui, i| {
                    nav = widgets::artist_avatar(ui, &lib.artists[i], AVATAR, out).or(nav.take());
                });
            }
        }
    }
    nav
}

/// «Всё» with the filter: what matches, by kind; the tracks are one click
/// away on their tab.
fn found(
    ui: &mut Ui,
    state: &ViewState,
    pages: &mut PageState,
    out: &mut Vec<Command>,
    words: &[String],
    is_list: bool,
) -> Option<Route> {
    let lib = &state.library;
    let playlists: Vec<&PlaylistCard> = lib.playlists.iter().filter(|p| shelf::playlist_matches(words, p)).collect();
    let releases: Vec<&ReleaseCard> = lib.releases.iter().filter(|r| shelf::release_matches(words, r)).collect();
    let artists: Vec<&ArtistCard> = lib.artists.iter().filter(|a| shelf::artist_matches(words, a)).collect();
    let mut nav = None;
    let nothing = playlists.is_empty() && releases.is_empty() && artists.is_empty();
    if !nothing {
        if !artists.is_empty() {
            widgets::section_header(ui, &format!("{} · {}", i18n::library().tab_artists, artists.len()), false);
            nav = artist_items(ui, &artists, is_list, out).or(nav);
            ui.add_space(widgets::SECTION_GAP);
        }
        if !releases.is_empty() {
            widgets::section_header(ui, &format!("{} · {}", i18n::library().tab_albums, releases.len()), false);
            nav = release_items(ui, &releases, is_list, "found", out).or(nav);
            ui.add_space(widgets::SECTION_GAP);
        }
        if !playlists.is_empty() {
            widgets::section_header(ui, &format!("{} · {}", i18n::library().tab_playlists, playlists.len()), false);
            let items: Vec<ShelfItem<'_>> = playlists.iter().map(|p| ShelfItem::Playlist(p)).collect();
            nav = playlist_items(ui, &items, pages, is_list, out).or(nav);
            ui.add_space(widgets::SECTION_GAP);
        }
    } else {
        no_results(ui, pages);
        ui.add_space(16.0);
    }
    // Tracks are searched by the runtime: their own tab, the filter kept;
    // beside it the same text looked for everywhere (an empty answer
    // offers that itself).
    // Under the empty state, centred like its own button; under found
    // sections, at their start.
    let layout = if nothing { egui::Layout::top_down(Align::Center) } else { egui::Layout::left_to_right(Align::Center) };
    let (open, all) = ui
        .allocate_ui_with_layout(vec2(ui.available_width(), 40.0), layout, |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let open = ui
                .add(
                    crate::components::Button::new(i18n::library().search_tracks)
                        .icon(Icon::MusicNote)
                        .style(Style::Tonal)
                        .id_salt("lib-found-tracks"),
                )
                .clicked();
            let all = !nothing
                && ui
                    .add(
                        crate::components::Button::new(i18n::library().search_everywhere)
                            .icon(Icon::Search)
                            .style(Style::Tonal)
                            .id_salt("lib-found-all"),
                    )
                    .clicked();
            (open, all)
        })
        .inner;
    if open {
        open_tab(pages, LibraryTab::Tracks, lib.track_sort, out);
    }
    if all {
        pages.search_everywhere = Some(pages.library_filter.trim().to_owned());
    }
    nav
}

fn playlists_tab(
    ui: &mut Ui,
    state: &ViewState,
    pages: &mut PageState,
    out: &mut Vec<Command>,
    words: &[String],
    is_list: bool,
) -> Option<Route> {
    let lib = &state.library;
    let shown = shelf_items(lib, words, state.prefs.liked_albums_with_playlists);
    if !words.is_empty() && shown.is_empty() {
        no_results(ui, pages);
        return None;
    }
    let albums = shown.iter().filter(|i| matches!(i, ShelfItem::Album(_))).count();
    let lib = i18n::library();
    let mut line = i18n::pages::fmt_count((shown.len() - albums) as u64, &lib.playlists);
    if albums > 0 {
        line = format!("{line} · {}", i18n::pages::fmt_count(albums as u64, &lib.albums));
    }
    count_line(ui, &line, |_| {});
    // «Новый плейлист» first, unless the list is filtered.
    if words.is_empty() {
        if is_list {
            if ListItem::new(i18n::library().new_playlist)
                .leading_icon(Icon::PlaylistAdd)
                .id_salt("new-playlist-row")
                .show(ui)
                .response
                .clicked()
            {
                pages.open_ask(super::Ask::NewPlaylist { then_add: Vec::new() });
            }
        } else {
            return playlist_grid(ui, &shown, pages, true, out);
        }
    }
    playlist_items(ui, &shown, pages, is_list, out)
}

const DAY_MS: i64 = 24 * 3600 * 1000;

#[derive(Clone, PartialEq, Eq)]
struct AlbumsCacheKey {
    data_hash: u64,
    sort: ReleaseSort,
    release_filter: usize,
    release_source: usize,
    only_downloaded: bool,
    query: String,
    cols: usize,
    is_list: bool,
    day_bucket: i64,
    locale: i18n::Locale,
}

#[derive(Clone)]
struct AlbumsTabCache {
    last_revision: u64,
    key: AlbumsCacheKey,
    shown_indices: Arc<Vec<usize>>,
    groups: Arc<Vec<shelf::Group>>,
}

/// Fast zero-allocation structural digest of `lib.releases` and `lib.liked_albums`
/// so playback-tick `ViewState::revision` bumps never rebuild album grouping.
fn albums_data_hash(lib: &nikgob_view::LibraryView, include_liked: bool) -> u64 {
    let mut h = DefaultHasher::new();
    lib.releases.len().hash(&mut h);
    for r in &lib.releases {
        r.id.hash(&mut h);
        (r.release_type as u8).hash(&mut h);
        r.local_tracks.hash(&mut h);
        r.mine.hash(&mut h);
        r.mine_local.hash(&mut h);
        r.total_tracks.hash(&mut h);
        r.year.hash(&mut h);
        r.added_at.hash(&mut h);
        r.title.as_bytes().hash(&mut h);
        r.artist.as_bytes().hash(&mut h);
    }
    if include_liked {
        lib.liked_albums.len().hash(&mut h);
        for (_, l) in &lib.liked_albums {
            l.id.hash(&mut h);
        }
    }
    h.finish()
}

fn cached_albums(
    ctx: &egui::Context,
    state: &ViewState,
    pages: &PageState,
    words: &[String],
    cols: usize,
    is_list: bool,
    now: i64,
) -> Arc<AlbumsTabCache> {
    let lib = &state.library;
    let sort = lib.release_sort;
    let day_bucket = if sort == ReleaseSort::Added { now / DAY_MS } else { 0 };
    let locale = state.prefs.resolved_locale();
    let cache_id = Id::new("lib-albums-tab-cache");

    let prev = ctx.data(|d| d.get_temp::<Arc<AlbumsTabCache>>(cache_id));
    if let Some(ref c) = prev
        && c.last_revision == state.revision
        && c.key.sort == sort
        && c.key.release_filter == pages.release_filter
        && c.key.release_source == pages.release_source
        && c.key.only_downloaded == state.prefs.library_only_downloaded
        && c.key.query == pages.library_filter
        && c.key.cols == cols
        && c.key.is_list == is_list
        && c.key.day_bucket == day_bucket
        && c.key.locale == locale
    {
        return Arc::clone(c);
    }

    let data_hash = albums_data_hash(lib, pages.release_filter == LIKED_FILTER);
    let key = AlbumsCacheKey {
        data_hash,
        sort,
        release_filter: pages.release_filter,
        release_source: pages.release_source,
        only_downloaded: state.prefs.library_only_downloaded,
        query: pages.library_filter.clone(),
        cols,
        is_list,
        day_bucket,
        locale,
    };

    if let Some(ref c) = prev
        && c.key == key
    {
        let refreshed = Arc::new(AlbumsTabCache {
            last_revision: state.revision,
            key: c.key.clone(),
            shown_indices: Arc::clone(&c.shown_indices),
            groups: Arc::clone(&c.groups),
        });
        ctx.data_mut(|d| d.insert_temp(cache_id, Arc::clone(&refreshed)));
        return refreshed;
    }

    // Looked up once per rebuild, not scanned for each release.
    let liked: std::collections::HashSet<_> = if pages.release_filter == LIKED_FILTER {
        lib.liked_albums.iter().map(|(_, l)| l.id).collect()
    } else {
        std::collections::HashSet::new()
    };
    let shown_indices: Vec<usize> = lib
        .releases
        .iter()
        .enumerate()
        .filter(|(_, r)| match pages.release_filter {
            1 => matches!(r.release_type, ReleaseType::Album | ReleaseType::Compilation),
            2 => r.release_type == ReleaseType::Single,
            3 => r.release_type == ReleaseType::Ep,
            LIKED_FILTER => liked.contains(&r.id),
            _ => true,
        })
        .filter(|(_, r)| match pages.release_source {
            _ if state.prefs.library_only_downloaded => true,
            1 => r.local_tracks > 0,
            // An album only some songs of which are the user's lacks only
            // those without a file.
            2 => match r.mine {
                Some(n) => r.mine_local < n,
                None => r.total_tracks.map_or(r.local_tracks == 0, |t| r.local_tracks < t),
            },
            _ => true,
        })
        .filter(|(_, r)| shelf::release_matches(words, r))
        .map(|(i, _)| i)
        .collect();
    let keys: Vec<String> = shown_indices
        .iter()
        .map(|&i| shelf::group_key(sort, &lib.releases[i], now))
        .collect();
    // Letters join into spans of two rows or more.
    let groups = shelf::groups(sort, &keys, cols * 2);
    let built = Arc::new(AlbumsTabCache {
        last_revision: state.revision,
        key,
        shown_indices: Arc::new(shown_indices),
        groups: Arc::new(groups),
    });
    ctx.data_mut(|d| d.insert_temp(cache_id, Arc::clone(&built)));
    built
}

fn albums_tab(
    ui: &mut Ui,
    state: &ViewState,
    pages: &mut PageState,
    out: &mut Vec<Command>,
    words: &[String],
    is_list: bool,
) -> Option<Route> {
    let lib = &state.library;
    widgets::edition_offers(ui, state, None, out);
    let cols = if is_list { 4 } else { widgets::columns(ui.available_width(), widgets::CARD_W) };
    let now = now_ms();
    let cache = cached_albums(ui.ctx(), state, pages, words, cols, is_list, now);
    album_chips(ui, state, pages, cache.shown_indices.len(), !lib.liked_albums.is_empty());
    if cache.shown_indices.is_empty() {
        no_results(ui, pages);
        return None;
    }
    let mut nav = None;
    if !shelf::worth_headers(cache.groups.len(), cache.shown_indices.len(), is_list, cols) {
        return release_items_indexed(ui, &lib.releases, &cache.shown_indices, is_list, "grid", out);
    }
    for (n, g) in cache.groups.iter().enumerate() {
        group_label(ui, &g.label, n == 0);
        nav = release_items_indexed(
            ui,
            &lib.releases,
            &cache.shown_indices[g.range.clone()],
            is_list,
            &g.label,
            out,
        )
        .or(nav);
    }
    nav
}

/// The kind and source chips of «Альбомы» («Любимые» while there are
/// liked albums), the count at the end.
fn album_chips(ui: &mut Ui, state: &ViewState, pages: &mut PageState, n: usize, liked: bool) {
    let s = Theme::get(ui.ctx()).scheme;
    if !liked && pages.release_filter == LIKED_FILTER {
        pages.release_filter = 0;
    }
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let l = i18n::library();
        let kinds = [l.tab_all, l.tab_albums, l.chip_singles, "EP", l.chip_liked];
        for (idx, label) in kinds.iter().enumerate().take(if liked { kinds.len() } else { LIKED_FILTER }) {
            if ui.add(FilterChip::new(*label, pages.release_filter == idx).id_salt(("rel-filter", idx))).clicked() {
                pages.release_filter = idx;
            }
        }
        // Where the albums play from: files, or only a service (no use
        // while «только скачанное» hides the stream anyway).
        if !state.prefs.library_only_downloaded {
            let sources = [i18n::library().source_all, i18n::library().source_downloaded, i18n::library().source_stream];
            let cur = pages.release_source.min(2);
            let chip = ui.add(FilterChip::new(sources[cur], cur != 0).trailing_icon(Icon::ExpandMore).id_salt("rel-source"));
            if !Menu::attach_idle(&chip, "rel-source-menu") {
                let mut menu = Menu::new("rel-source-menu");
                for (i, l) in sources.iter().enumerate() {
                    menu = menu.item(MenuItem::new(*l).selected(i == cur));
                }
                if let Some(i) = menu.attach(&chip) {
                    pages.release_source = i;
                }
            }
        }
        let count = i18n::pages::fmt_count(n as u64, &l.albums);
        ui.add(egui::Label::new(TypeRole::LabelLarge.style().rich(count, s.on_surface_variant)).extend());
    });
    ui.add_space(8.0);
}

/// A header over a run of the album grid («A – D», «1990-е», «За неделю»).
fn group_label(ui: &mut Ui, label: &str, first: bool) {
    if !first {
        ui.add_space(12.0);
    }
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::hover());
    if ui.is_rect_visible(rect) {
        let s = Theme::get(ui.ctx()).scheme;
        let g = plain(ui.painter(), label, TypeRole::TitleMedium.style(), s.on_surface);
        ui.painter().galley(pos2(rect.left(), rect.center().y - g.size().y * 0.5), g, s.on_surface);
    }
    ui.add_space(4.0);
}

fn artists_tab(
    ui: &mut Ui,
    state: &ViewState,
    pages: &mut PageState,
    out: &mut Vec<Command>,
    words: &[String],
    is_list: bool,
) -> Option<Route> {
    let shown: Vec<&ArtistCard> = state.library.artists.iter().filter(|a| shelf::artist_matches(words, a)).collect();
    if shown.is_empty() {
        if words.is_empty() {
            widgets::empty_state(ui, Icon::Person, i18n::library().artists_empty, "", None);
        } else {
            no_results(ui, pages);
        }
        return None;
    }
    count_line(ui, &i18n::pages::fmt_count(shown.len() as u64, &i18n::common().artists), |_| {});
    artist_items(ui, &shown, is_list, out)
}

/// «+ Новый плейлист»: an outlined card the size of the others.
fn new_playlist_card(ui: &mut Ui, pages: &mut PageState, w: f32) {
    let s = Theme::get(ui.ctx()).scheme;
    let o = Card::outlined()
        .clickable(true)
        .width(w)
        .min_height(w + 56.0)
        .label(i18n::library().new_playlist)
        .id_salt(("new-playlist-card", w as u32))
        .show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(w * 0.3);
                Icon::Add.widget(false, s.primary, 40.0).ui(ui);
                ui.add_space(8.0);
                ui.label(TypeRole::TitleSmall.style().rich(i18n::library().new_playlist, s.on_surface));
            });
        });
    if o.response.clicked() {
        pages.open_ask(super::Ask::NewPlaylist { then_add: Vec::new() });
    }
}

/// Playlists as a grid (with «Новый плейлист» first when `new`).
/// A card of «Плейлисты»: a playlist, or an album liked as a whole.
#[derive(Clone, Copy)]
enum ShelfItem<'a> {
    New,
    Playlist(&'a PlaylistCard),
    Album(&'a ReleaseCard),
}

/// The playlists matching `words` and, with `albums`, the liked albums
/// too, in the library's order (latest first, «Любимые» first of all).
fn shelf_items<'a>(lib: &'a nikgob_view::LibraryView, words: &[String], albums: bool) -> Vec<ShelfItem<'a>> {
    let mut albums = lib.liked_albums.iter().take(if albums { usize::MAX } else { 0 }).peekable();
    let mut items = Vec::new();
    let album = |r: &'a ReleaseCard, items: &mut Vec<ShelfItem<'a>>| {
        if shelf::release_matches(words, r) {
            items.push(ShelfItem::Album(r));
        }
    };
    for (i, p) in lib.playlists.iter().enumerate() {
        while let Some((_, r)) = albums.next_if(|a| a.0 <= i) {
            album(r, &mut items);
        }
        if shelf::playlist_matches(words, p) {
            items.push(ShelfItem::Playlist(p));
        }
    }
    for (_, r) in albums {
        album(r, &mut items);
    }
    items
}

/// The card of `item` in the grid or a row of cards.
fn shelf_card(ui: &mut Ui, item: ShelfItem<'_>, w: f32, pages: &mut PageState, out: &mut Vec<Command>) -> Option<Route> {
    match item {
        ShelfItem::New => {
            new_playlist_card(ui, pages, w);
            None
        }
        ShelfItem::Playlist(p) => widgets::playlist_card_with(ui, p, w, "lib", Some(pages), out),
        ShelfItem::Album(r) => widgets::release_card(ui, r, w, "lib-liked", out),
    }
}

fn playlist_grid(
    ui: &mut Ui,
    items: &[ShelfItem<'_>],
    pages: &mut PageState,
    new: bool,
    out: &mut Vec<Command>,
) -> Option<Route> {
    let mut all = Vec::with_capacity(items.len() + usize::from(new));
    if new {
        all.push(ShelfItem::New);
    }
    all.extend_from_slice(items);
    widgets::grid(
        ui,
        &all,
        widgets::CARD_W,
        |_, w| crate::components::MediaCard::height(w),
        |ui, item, w| shelf_card(ui, *item, w, pages, out),
    )
}

fn playlist_items(
    ui: &mut Ui,
    items: &[ShelfItem<'_>],
    pages: &mut PageState,
    is_list: bool,
    out: &mut Vec<Command>,
) -> Option<Route> {
    if !is_list {
        return playlist_grid(ui, items, pages, false, out);
    }
    let mut nav = None;
    widgets::virtual_rows(
        ui,
        ("playlist-items", items.len()),
        items.len(),
        crate::components::list::TWO_LINE,
        |ui, i| {
            nav = match items[i] {
                ShelfItem::Playlist(p) => playlist_row(ui, p, pages, out),
                ShelfItem::Album(r) => release_row(ui, r, out),
                ShelfItem::New => None,
            }
            .or(nav.take());
        },
    );
    nav
}

fn release_items_indexed(
    ui: &mut Ui,
    releases: &[ReleaseCard],
    indices: &[usize],
    is_list: bool,
    row: &str,
    out: &mut Vec<Command>,
) -> Option<Route> {
    if is_list {
        let mut nav = None;
        widgets::virtual_rows(
            ui,
            ("release-items", row),
            indices.len(),
            crate::components::list::TWO_LINE,
            |ui, i| {
                nav = release_row(ui, &releases[indices[i]], out).or(nav.take());
            },
        );
        return nav;
    }
    widgets::media_grid(ui, indices.len(), |ui, i, w| {
        widgets::release_card(ui, &releases[indices[i]], w, row, out)
    })
}

#[allow(dead_code)]
fn release_items(ui: &mut Ui, items: &[&ReleaseCard], is_list: bool, row: &str, out: &mut Vec<Command>) -> Option<Route> {
    if is_list {
        let mut nav = None;
        widgets::virtual_rows(
            ui,
            ("release-items", row),
            items.len(),
            crate::components::list::TWO_LINE,
            |ui, i| {
                nav = release_row(ui, items[i], out).or(nav.take());
            },
        );
        return nav;
    }
    widgets::grid(ui, items, widgets::CARD_W, |_, w| crate::components::MediaCard::height(w), |ui, r, w| widgets::release_card(ui, r, w, row, out))
}

fn artist_items(ui: &mut Ui, items: &[&ArtistCard], is_list: bool, out: &mut Vec<Command>) -> Option<Route> {
    if is_list {
        let mut nav = None;
        widgets::virtual_rows(
            ui,
            ("artist-items", items.len()),
            items.len(),
            crate::components::list::TWO_LINE,
            |ui, i| {
                nav = artist_row(ui, items[i], out).or(nav.take());
            },
        );
        return nav;
    }
    widgets::grid(ui, items, AVATAR, |a, w| widgets::artist_avatar_height(a, w), |ui, a, w| widgets::artist_avatar(ui, a, w, out))
}

/// A small tonal label for list rows («3 из 12», «стрим»).
fn meta_badge(ui: &mut Ui, text: &str) {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let (fill, fg, stroke) = crate::glass::surface::badge_pill(&theme, false)
        .unwrap_or((s.secondary_container, s.on_secondary_container, Stroke::NONE));
    let g = plain(ui.painter(), text, TypeRole::LabelMedium.style(), fg);
    let (rect, _) = ui.allocate_exact_size(vec2(g.size().x + 16.0, 24.0), Sense::hover());
    paint::container(ui.painter(), rect, Radii::all(shape::SMALL), fill, stroke);
    ui.painter().galley(rect.center() - g.size() * 0.5, g, fg);
}

/// A fixed-width cell of the list rows' meta, right-aligned so the columns
/// line up from row to row.
fn meta_cell(ui: &mut Ui, w: f32, add: impl FnOnce(&mut Ui)) {
    let (rect, _) = ui.allocate_exact_size(vec2(w, 40.0), Sense::hover());
    let mut cell = ui.new_child(UiBuilder::new().max_rect(rect).layout(egui::Layout::right_to_left(Align::Center)));
    add(&mut cell);
}

/// List view: an album row (cover with ▶ on hover, title, artist; at the
/// end the badge, the number of tracks and the year).
fn release_row(ui: &mut Ui, r: &ReleaseCard, out: &mut Vec<Command>) -> Option<Route> {
    let s = Theme::get(ui.ctx()).scheme;
    let badge = widgets::card_badge(r);
    let wide = ui.available_width() >= 640.0;
    // An album only some songs of which are the user's: those songs.
    let tracks = r.mine.unwrap_or(r.total_tracks.unwrap_or(r.local_tracks));
    let o = ListItem::new(&r.title)
        .supporting(&r.artist)
        .leading(Leading::Image(r.cover.as_ref().map(|c| c.uri()), Icon::Album))
        .hover_play(true)
        .trailing(|ui| {
            ui.spacing_mut().item_spacing.x = 16.0;
            meta_cell(ui, 80.0, |ui| {
                if let Some(b) = &badge {
                    meta_badge(ui, b);
                }
            });
            if wide {
                meta_cell(ui, 88.0, |ui| {
                    if tracks > 0 {
                        ui.label(TypeRole::BodyMedium.style().rich(i18n::tracks_count(u64::from(tracks)), s.on_surface_variant));
                    }
                });
            }
            meta_cell(ui, 40.0, |ui| {
                if let Some(y) = r.year {
                    ui.label(TypeRole::BodyMedium.style().rich(y.to_string(), s.on_surface_variant));
                }
            });
        })
        .id_salt(("rel-row", r.id))
        .show(ui);
    let menu = widgets::release_menu(&o.response, r, out);
    if o.play_clicked {
        out.push(Command::PlayRelease { id: r.id, start: None, shuffle: false });
        None
    } else if o.response.clicked() {
        Some(Route::Release(r.id))
    } else {
        menu
    }
}

/// List view: a playlist row.
fn playlist_row(ui: &mut Ui, p: &PlaylistCard, pages: &mut PageState, out: &mut Vec<Command>) -> Option<Route> {
    let mut line = i18n::tracks_count(u64::from(p.track_count));
    if let Some(service) = p.service {
        line = format!("{} · {line}", service.display_name());
    }
    let o = ListItem::new(p.display_name())
        .supporting(line)
        .leading(Leading::Image(
            p.cover.as_ref().map(|c| c.uri()),
            if p.pinned { Icon::Favorite } else { Icon::QueueMusic },
        ))
        .hover_play(true)
        .id_salt(("pl-row", p.id))
        .show(ui);
    widgets::playlist_menu_at(&o.response, p, Some(pages), out);
    if o.play_clicked {
        out.push(Command::PlayPlaylist { id: p.id, start: None, shuffle: false });
        None
    } else if o.response.clicked() {
        Some(Route::Playlist(p.id))
    } else {
        None
    }
}

/// List view: an artist row (the avatar as in the grid, ▶ over it).
fn artist_row(ui: &mut Ui, a: &ArtistCard, out: &mut Vec<Command>) -> Option<Route> {
    let mut item = ListItem::new(&a.name).leading(widgets::artist_leading(ui, a)).hover_play(true);
    let caption = widgets::artist_caption(a);
    if !caption.is_empty() {
        item = item.supporting(caption);
    }
    let o = item.id_salt(("ar-row", a.id)).show(ui);
    widgets::artist_menu(&o.response, a, out);
    if o.play_clicked {
        out.push(Command::PlayArtist { id: a.id, shuffle: false });
        None
    } else {
        o.response.clicked().then_some(Route::Artist(a.id))
    }
}

#[derive(Clone, Copy, Debug)]
struct DownloadedDaySpan {
    day_idx: usize,
    base_track: usize,
    top: f32,
    tracks_top: f32,
    bottom: f32,
}

const DOWNLOADED_HEADER_H: f32 = 32.0;

fn downloaded_day_spans(
    days: &[nikgob_view::DownloadedDay],
    header_step: f32,
    row_step: f32,
) -> (Vec<DownloadedDaySpan>, f32) {
    let mut spans = Vec::with_capacity(days.len());
    let mut y = 0.0_f32;
    let mut base_track = 0usize;
    for (day_idx, day) in days.iter().enumerate() {
        let top = y;
        let tracks_top = top + header_step;
        let bottom = tracks_top + day.tracks.len() as f32 * row_step;
        spans.push(DownloadedDaySpan {
            day_idx,
            base_track,
            top,
            tracks_top,
            bottom,
        });
        y = bottom;
        base_track += day.tracks.len();
    }
    (spans, y)
}

/// Visible day range via binary search on cumulative heights.
fn visible_downloaded_days(
    spans: &[DownloadedDaySpan],
    vis_top: f32,
    vis_bottom: f32,
) -> std::ops::Range<usize> {
    let first = spans.partition_point(|sp| sp.bottom < vis_top);
    let last = spans.partition_point(|sp| sp.top <= vis_bottom);
    first.min(last)..last
}

/// «Скачано» (experimental): the tracks with a file under the day their
/// file came, the latest first; a tap plays from there on down. Uses binary
/// search over cumulative day heights and arithmetic track indices so only
/// visible rows are laid out.
fn downloaded(ui: &mut Ui, state: &ViewState, pages: &mut PageState, out: &mut Vec<Command>) -> Option<Route> {
    let s = Theme::get(ui.ctx()).scheme;
    let days = &state.library.downloaded;
    let loaded: usize = days.iter().map(|d| d.tracks.len()).sum();
    if loaded == 0 {
        widgets::empty_state(ui, Icon::DownloadDone, i18n::library().downloaded_empty, "", None);
        return None;
    }
    let total = state.library.downloaded_total.max(loaded);
    count_line(ui, &i18n::tracks_count(total as u64), |_| {});
    let item_gap = ui.spacing().item_spacing.y;
    let row_h = crate::components::list::TWO_LINE;
    let step_key = ui.id().with("downloaded-row-step");
    let mut step = ui.ctx().data(|d| d.get_temp::<f32>(step_key)).unwrap_or(row_h + item_gap);
    let header_step = DOWNLOADED_HEADER_H + item_gap;

    let (spans, total_h) = downloaded_day_spans(days, header_step, step);
    let width = ui.available_width();
    let (area, _) = ui.allocate_exact_size(vec2(width, total_h.max(0.0)), Sense::hover());
    let clip = ui.clip_rect();
    let vis_top = clip.top() - area.top();
    let vis_bottom = clip.bottom() - area.top();
    let day_range = visible_downloaded_days(&spans, vis_top, vis_bottom);

    // Keep open context-menu owners mounted without unvirtualizing the full list.
    let shown_days = widgets::Shown::of(ui.ctx(), ui.id().with("downloaded-days"), day_range);
    let mut nav = None;
    let base_id = ui.id().with("downloaded-virtual");

    for sp_idx in shown_days.indices(spans.len()) {
        let sp = spans[sp_idx];
        let day = &days[sp.day_idx];
        let header_rect = Rect::from_min_size(
            pos2(area.left(), area.top() + sp.top),
            vec2(width, DOWNLOADED_HEADER_H),
        );
        let mut hui = ui.new_child(
            UiBuilder::new()
                .max_rect(header_rect)
                .layout(egui::Layout::left_to_right(Align::Center))
                .id_salt(base_id.with(("day-h", sp.day_idx))),
        );
        hui.label(TypeRole::TitleSmall.style().rich(&day.label, s.on_surface_variant));

        let n_tracks = day.tracks.len();
        let now_tracks = widgets::span_range(
            n_tracks,
            area.top() + sp.tracks_top,
            step,
            (step - item_gap).max(row_h),
            clip.top(),
            clip.bottom(),
        );
        let shown_tracks = widgets::Shown::of(
            ui.ctx(),
            base_id.with(("day-tracks", sp.day_idx)),
            now_tracks,
        );
        for local_i in shown_tracks.indices(n_tracks) {
            let t = &day.tracks[local_i];
            let global_i = sp.base_track + local_i;
            let row_rect = Rect::from_min_size(
                pos2(area.left(), area.top() + sp.tracks_top + local_i as f32 * step),
                vec2(width, (step - item_gap).max(row_h)),
            );
            let mut rui = ui.new_child(
                UiBuilder::new()
                    .max_rect(row_rect)
                    .id_salt(base_id.with(("day-row", global_i))),
            );
            // Each artist and the album are links to their pages.
            let mut line = t.artist.clone();
            let (mut links, mut routes) = crate::screens::artist_links::library_spans(&t.artists, &t.artist);
            if let Some(a) = &t.album {
                let at = crate::screens::artist_links::append_source(&mut line, a);
                if let Some(r) = t.release_id {
                    links.push(at);
                    routes.push(Route::Release(r));
                }
            }
            let o = ListItem::new(&t.title)
                .supporting(line)
                .supporting_links(links)
                .leading(Leading::Image(t.cover.as_ref().map(|c| c.uri()), Icon::MusicNote))
                .hover_play(true)
                .id_salt(("downloaded-row", t.id))
                .show(&mut rui);
            let drawn = o.response.rect.height() + item_gap;
            if (drawn - step).abs() > 0.5 {
                step = drawn;
                ui.ctx().data_mut(|d| d.insert_temp(step_key, step));
            }
            let activated = if crate::is_phone(ui.ctx()) {
                o.response.clicked() || o.play_clicked
            } else {
                o.response.double_clicked() || o.play_clicked
            };
            if let Some(r) = o.link_clicked.and_then(|k| routes.get(k).cloned()) {
                nav = Some(r);
            } else if activated {
                let ids = days.iter().flat_map(|d| d.tracks.iter().map(|t| t.id)).collect();
                out.push(Command::PlayTracks { tracks: ids, start: global_i, context: nikgob_view::QueueOrigin::Downloaded });
            }
            nav = pages.track_context_menu(&o.response, t, state, out).or(nav);
        }
    }
    // The older ones a page at a time.
    if loaded < total {
        ui.add_space(8.0);
        let more = ui
            .vertical_centered(|ui| {
                ui.add(crate::components::Button::new(i18n::library().show_more).style(Style::Tonal).id_salt("downloaded-more"))
                    .clicked()
            })
            .inner;
        if more {
            out.push(Command::LoadMoreDownloaded);
        }
    }
    nav
}

/// "Корзина": deleted tracks with "Восстановить" and "Удалить навсегда";
/// everything goes for good after 30 days.
fn trash(ui: &mut Ui, state: &ViewState, pages: &mut PageState, out: &mut Vec<Command>) -> Option<Route> {
    let items = &state.library.trash;
    let n = items.len();
    count_line(ui, &i18n::library::fmt_in_trash(&i18n::tracks_count(n as u64)), |ui| {
        if n == 0 {
            return;
        }
        if ui
            .add(crate::components::Button::new(i18n::library().empty_trash).icon(Icon::Delete).style(Style::Tonal).id_salt("trash-empty"))
            .clicked()
        {
            pages.confirm_empty_trash = true;
        }
        if ui.add(crate::components::Button::new(i18n::library().restore_all).style(Style::Text).id_salt("trash-restore-all")).clicked() {
            out.push(Command::RestoreTracks(items.iter().map(|i| i.track.id).collect()));
        }
    });
    ui.add_space(8.0);
    if items.is_empty() {
        widgets::empty_state(ui, Icon::Delete, i18n::library().trash_empty, "", None);
        return None;
    }
    widgets::virtual_rows(
        ui,
        "trash-rows",
        n,
        crate::components::list::TWO_LINE,
        |ui, i| {
            let item = &items[i];
            let t = &item.track;
            let mut line = t.artist.clone();
            if let Some(a) = &t.album {
                line = format!("{line} · {a}");
            }
            line = format!(
                "{line} · {}",
                i18n::library::fmt_trash_line(&item.deleted, item.days_left)
            );
            let (mut restore, mut purge) = (false, false);
            let o = ListItem::new(&t.title)
                .supporting(line)
                .leading(Leading::Image(
                    t.cover.as_ref().map(|c| c.uri()),
                    Icon::MusicNote,
                ))
                .trailing(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        purge = ui
                            .add(
                                IconButton::new(Icon::Delete)
                                    .size(Size::S)
                                    .tooltip(i18n::menus().purge_forever)
                                    .id_salt(("trash-purge", i)),
                            )
                            .clicked();
                        restore = ui
                            .add(
                                crate::components::Button::new(i18n::library().restore)
                                    .size(Size::S)
                                    .style(Style::Tonal)
                                    .id_salt(("trash-restore", i)),
                            )
                            .clicked();
                    });
                })
                .id_salt(("trash-row", t.id))
                .show(ui);
            if restore {
                out.push(Command::RestoreTracks(vec![t.id]));
            }
            if purge {
                pages.confirm_purge =
                    Some((super::Doomed::Tracks(vec![t.id]), format!("«{}»", t.title)));
            }
            let picked = Menu::new(("trash-menu", t.id))
                .item(MenuItem::new(i18n::library().restore))
                .divider()
                .item(MenuItem::new(i18n::menus().purge_forever).icon(Icon::Delete))
                .context_menu(&o.response);
            match picked {
                Some(0) => out.push(Command::RestoreTracks(vec![t.id])),
                Some(1) => {
                    pages.confirm_purge =
                        Some((super::Doomed::Tracks(vec![t.id]), format!("«{}»", t.title)))
                }
                _ => {}
            }
        },
    );
    None
}

/// A single-line galley, truncated with an ellipsis at `max_width`.
fn line(
    painter: &egui::Painter,
    text: &str,
    style: crate::TypeStyle,
    color: egui::Color32,
    max_width: f32,
) -> std::sync::Arc<egui::Galley> {
    crate::typography::layout_one_line(painter, text, style, color, Some(max_width.max(1.0)))
}

fn plain(
    painter: &egui::Painter,
    text: &str,
    style: crate::TypeStyle,
    color: egui::Color32,
) -> std::sync::Arc<egui::Galley> {
    crate::typography::layout_one_line(painter, text, style, color, None)
}

/// `c` fully transparent, keeping its hue (colour springs avoid black).
fn clear(c: egui::Color32) -> egui::Color32 {
    let [r, g, b, _] = c.to_srgba_unmultiplied();
    egui::Color32::from_rgba_unmultiplied(r, g, b, 0)
}

const ROW_H: f32 = 56.0;
const HEADER_H: f32 = 48.0;
const SIDE: f32 = 16.0;
const NUM_W: f32 = 32.0;
const DUR_W: f32 = 96.0;
const QUALITY_W: f32 = 120.0;
const MORE_W: f32 = 32.0;
const COL_GAP: f32 = 16.0;
const COVER_W: f32 = 40.0;

/// Column x ranges of the table for a given width.
struct Columns {
    num: (f32, f32),
    title: (f32, f32),
    album: Option<(f32, f32)>,
    quality: Option<(f32, f32)>,
    duration: (f32, f32),
    more: (f32, f32),
}

impl Columns {
    fn new(left: f32, width: f32) -> Self {
        let right = left + width;
        let more = (right - SIDE - MORE_W, right - SIDE);
        let duration = (more.0 - 8.0 - DUR_W, more.0 - 8.0);
        let mut edge = duration.0 - COL_GAP;
        let quality = (width >= 560.0).then(|| {
            let q = (edge - QUALITY_W, edge);
            edge = q.0 - COL_GAP;
            q
        });
        let num = (left + SIDE, left + SIDE + NUM_W);
        let title_left = num.1 + COL_GAP;
        let album = (width >= 720.0).then(|| {
            let w = ((edge - title_left) * 0.36).clamp(120.0, 280.0);
            let a = (edge - w, edge);
            edge = a.0 - COL_GAP;
            a
        });
        Self {
            num,
            title: (title_left, edge),
            album,
            quality,
            duration,
            more,
        }
    }
}

/// Virtualized table: header pinned to the top of the viewport, 56 dp rows
/// laid out only where they intersect it; windows of rows load on demand.
fn tracks(ui: &mut Ui, state: &ViewState, pages: &mut PageState, out: &mut Vec<Command>) -> Option<Route> {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let motion = theme.motion;
    let rt = crate::glass::surface::row(&theme, false);
    let lib = &state.library;
    let mut nav = None;
    // With the filter on, its hits (best first, no windows to load).
    let query = pages.library_filter.trim().to_owned();
    let hits: Option<&[TrackRow]> = (!query.is_empty()).then(|| {
        lib.track_hits
            .as_ref()
            .filter(|(q, _)| *q == query)
            .map_or(&[][..], |(_, rows)| &rows[..])
    });
    let waiting = hits.is_some() && lib.track_hits.as_ref().is_none_or(|(q, _)| *q != query);
    let (total, offset, rows) = match hits {
        Some(rows) => (rows.len(), 0, rows),
        None => (lib.track_count, lib.tracks_offset, &lib.tracks[..]),
    };
    if hits.is_some() && total == 0 {
        if waiting {
            ui.add_space(48.0);
            ui.vertical_centered(|ui| ui.add(LoadingIndicator::new()));
        } else {
            no_results(ui, pages);
        }
        return None;
    }
    let summary = match hits {
        Some(_) => i18n::library::fmt_found(&i18n::tracks_count(total as u64)),
        None => i18n::tracks_count(total as u64),
    };
    count_line(ui, &summary, |_| {});
    if total == 0 {
        widgets::empty_state(ui, Icon::MusicNote, i18n::library().tracks_empty, "", None);
        return None;
    }

    let width = ui.available_width();
    // The page scroll area is outer; reserve the whole height and draw only
    // what intersects the clip rect.
    let (rect, _) = ui.allocate_exact_size(vec2(width, HEADER_H + ROW_H * total as f32), Sense::hover());
    let cols = Columns::new(rect.left(), width);
    let clip = ui.clip_rect();
    let body_top = rect.top() + HEADER_H;
    let first = (((clip.top() - body_top) / ROW_H).floor().max(0.0)) as usize;
    let last = ((((clip.bottom() - body_top) / ROW_H).ceil().max(0.0)) as usize).min(total);

    // Prefetch the track window before reaching its boundary so fast scrolling
    // stays free of skeletons.
    let have = offset..offset + rows.len();
    let need_prev = have.start > 0 && first < have.start + 25;
    let need_next = have.end < total && last + 40 > have.end;
    let need_load = hits.is_none() && first < last && (first < have.start || last > have.end || need_prev || need_next);
    if need_load {
        if pages.track_window != (first, last) {
            pages.track_window = (first, last);
            let req_off = first.saturating_sub(60);
            out.push(Command::LoadTracks { offset: req_off, limit: (last - req_off) + 180, sort: lib.track_sort });
        }
    } else {
        pages.track_window = (0, 0);
    }
    // Warm off-thread cover decodes one screen ahead & just behind the viewport.
    for prefetch_i in last..last.saturating_add(16).min(total) {
        if let Some(t) = prefetch_i.checked_sub(offset).and_then(|j| rows.get(j))
            && let Some(uri) = t.cover.as_ref().map(|c| c.uri())
        {
            crate::covers::prefetch(ui.ctx(), &uri, vec2(COVER_W, COVER_W));
        }
    }
    for prefetch_i in first.saturating_sub(8)..first {
        if let Some(t) = prefetch_i.checked_sub(offset).and_then(|j| rows.get(j))
            && let Some(uri) = t.cover.as_ref().map(|c| c.uri())
        {
            crate::covers::prefetch(ui.ctx(), &uri, vec2(COVER_W, COVER_W));
        }
    }

    let current = state.player.current.as_ref().map(|t| t.id);
    let playing = state.player.status == nikgob_view::Status::Playing;
    for i in first..last.max(first) {
        let y = body_top + i as f32 * ROW_H;
        let row = Rect::from_min_size(pos2(rect.left(), y), vec2(width, ROW_H));
        let id = ui.id().with(("trow", i));
        let resp = ui.interact(row, id, Sense::click());
        // The # cell is its own button on top of the row: the ▶ shown there
        // on hover plays with one click (the row itself still needs two).
        let num_c = pos2((cols.num.0 + cols.num.1) * 0.5, row.center().y);
        let cell = ui.interact(Rect::from_center_size(num_c, vec2(40.0, 40.0)), id.with("num"), Sense::click());
        // The pointer on an artist link is on the row too (last frame's answer).
        let link_hover_key = id.with("link-hover");
        let link_hover = ui.ctx().data(|d| d.get_temp::<bool>(link_hover_key)).unwrap_or(false);
        let hovered = !crate::suppress_hover(ui.ctx()) && (resp.hovered() || cell.hovered() || link_hover);
        let track = i.checked_sub(offset).and_then(|j| rows.get(j));
        let is_cur = track.is_some_and(|t| current == Some(t.id));
        let (fg, variant, layer_color) = if let Some(rt) = rt {
            if is_cur {
                (rt.active_fg, s.on_surface_variant, s.on_surface)
            } else {
                (s.on_surface, s.on_surface_variant, s.on_surface)
            }
        } else if is_cur {
            (s.on_secondary_container, s.on_secondary_container, s.on_secondary_container)
        } else {
            (s.on_surface, s.on_surface_variant, s.on_surface)
        };
        let radii = Radii::all(rt.map_or(shape::LARGE, |r| r.radius));
        let active_bg = rt.map_or(s.secondary_container, |r| r.active_fill);
        let bg = anim::color(
            ui.ctx(),
            id.with("bg"),
            if is_cur { active_bg } else { clear(active_bg) },
            motion.fast_effects,
        );
        paint::container(ui.painter(), row, radii, bg, Stroke::NONE);
        if let Some(rt) = rt {
            let k = anim::fraction(
                ui.ctx(),
                id.with("layer"),
                if hovered { 1.0 } else { 0.0 },
                motion.fast_effects,
            );
            if k > 0.001 {
                paint::container(ui.painter(), row, radii, rt.hover_fill.gamma_multiply(k), Stroke::NONE);
            }
        } else {
            let layer = anim::fraction(
                ui.ctx(),
                id.with("layer"),
                if hovered { state_layer::HOVER } else { 0.0 },
                motion.fast_effects,
            );
            paint::state_layer(ui.painter(), row, radii, layer_color, layer);
        }
        let cy = row.center().y;

        let Some(t) = track else {
            // Not loaded yet: skeleton lines.
            for (w, dy) in [(0.5, -9.0), (0.3, 9.0)] {
                let bar = Rect::from_center_size(
                    pos2(cols.title.0 + (cols.title.1 - cols.title.0) * w * 0.5, cy + dy),
                    vec2((cols.title.1 - cols.title.0) * w, 10.0),
                );
                paint::container(ui.painter(), bar, Radii::all(5.0), s.surface_container_highest, Stroke::NONE);
            }
            continue;
        };

        // #: number, ▶ on hover, equalizer on the playing row.
        let cell_layer = if cell.is_pointer_button_down_on() {
            state_layer::PRESSED
        } else if cell.hovered() {
            state_layer::HOVER
        } else {
            0.0
        };
        paint::state_layer(
            ui.painter(),
            Rect::from_center_size(num_c, vec2(40.0, 40.0)),
            Radii::all(20.0),
            layer_color,
            cell_layer,
        );
        if is_cur {
            Equalizer::new(("tbl-eq", i), fg)
                .playing(playing)
                .paint_at(ui, Rect::from_center_size(num_c, vec2(24.0, 24.0)));
        } else if hovered {
            Icon::PlayArrow.widget(true, variant, 24.0).paint_at(ui, Rect::from_center_size(num_c, vec2(24.0, 24.0)));
        } else {
            let g = plain(ui.painter(), &(i + 1).to_string(), TypeRole::BodyLarge.style(), variant);
            ui.painter().galley(num_c - g.size() * 0.5, g, variant);
        }
        // Обложка, название / исполнитель.
        let thumb = Rect::from_min_size(pos2(cols.title.0, cy - COVER_W * 0.5), vec2(COVER_W, COVER_W));
        crate::components::paint_image(
            ui,
            thumb,
            t.cover.as_ref().map(|c| c.uri()).as_deref(),
            egui::CornerRadius::same(shape::SMALL as u8),
            Icon::MusicNote,
        );
        let tx = cols.title.0 + COVER_W + 12.0;
        let tw = cols.title.1 - tx;
        let g = line(ui.painter(), &t.title, TypeRole::BodyLarge.style(), fg, tw);
        ui.painter().galley(pos2(tx, cy - 22.0), g, fg);
        let artist = if t.clip { format!("{} · {}", t.artist, i18n::pages().clip) } else { t.artist.clone() };
        let g = line(ui.painter(), &artist, TypeRole::BodyMedium.style(), variant, tw);
        // Each artist is a link to its page.
        let (links, routes) = crate::screens::artist_links::library_spans(&t.artists, &artist);
        let (clicked, mut over) =
            crate::components::interact_links(ui, id.with("artists"), &g, pos2(tx, cy + 2.0), &links, variant);
        if let Some(r) = clicked.and_then(|k| routes.get(k).cloned()) {
            nav = Some(r);
        }
        ui.painter().galley(pos2(tx, cy + 2.0), g, variant);
        // Альбом: a link to its page, like the artists.
        if let (Some((x0, x1)), Some(a)) = (cols.album, &t.album) {
            let g = line(ui.painter(), a, TypeRole::BodyMedium.style(), variant, x1 - x0);
            let at = pos2(x0, cy - g.size().y * 0.5);
            if let Some(r) = t.release_id {
                let (clicked, on) = crate::components::interact_links(ui, id.with("album"), &g, at, &[0..a.len()], variant);
                over |= on;
                if clicked.is_some() {
                    nav = Some(Route::Release(r));
                }
            }
            ui.painter().galley(at, g, variant);
        }
        if over != link_hover {
            ui.ctx().data_mut(|d| d.insert_temp(link_hover_key, over));
        }
        // Качество; a track without a file plays from a service: "стрим".
        if let Some((x0, x1)) = cols.quality {
            let stream = match (t.is_downloaded(), t.source) {
                (false, Some(nikgob_view::SourceKind::Spotify)) => Some(format!("{} · Spotify", i18n::pages().stream)),
                (false, Some(nikgob_view::SourceKind::Youtube)) => Some(format!("{} · YouTube", i18n::pages().stream)),
                _ => None,
            };
            if let Some(m) = stream.as_deref() {
                let (fill, bfg, stroke) = crate::glass::surface::badge_pill(&theme, false)
                    .unwrap_or((s.secondary_container, s.on_secondary_container, Stroke::NONE));
                let g = line(ui.painter(), m, TypeRole::LabelSmall.style(), bfg, (x1 - x0 - 12.0).max(8.0));
                let r = Rect::from_min_size(pos2(x0, cy - 10.0), vec2((g.size().x + 12.0).min(x1 - x0), 20.0));
                paint::container(ui.painter(), r, Radii::all(shape::SMALL), fill, stroke);
                ui.painter().with_clip_rect(r).galley(pos2(r.left() + 6.0, cy - g.size().y * 0.5), g, bfg);
            } else if t.temporary {
                // A copy saved from YouTube Music until a real file is
                // found: its own colour, and on hover what it is.
                let m = format!("{} · YouTube", i18n::pages().temporary);
                let (fill, bfg, stroke) = crate::glass::surface::badge_pill(&theme, true)
                    .unwrap_or((s.tertiary_container, s.on_tertiary_container, Stroke::NONE));
                let g = line(ui.painter(), &m, TypeRole::LabelSmall.style(), bfg, (x1 - x0 - 12.0).max(8.0));
                let r = Rect::from_min_size(pos2(x0, cy - 10.0), vec2((g.size().x + 12.0).min(x1 - x0), 20.0));
                paint::container(ui.painter(), r, Radii::all(shape::SMALL), fill, stroke);
                ui.painter().with_clip_rect(r).galley(pos2(r.left() + 6.0, cy - g.size().y * 0.5), g, bfg);
                ui.interact(r, id.with(("temp", i)), Sense::hover()).on_hover_text(i18n::pages().temporary_tip);
            } else if let Some(q) = &t.quality {
                let g = line(ui.painter(), q, TypeRole::BodyMedium.style(), variant, x1 - x0);
                ui.painter().galley(pos2(x0, cy - g.size().y * 0.5), g, variant);
            }
        }
        // Длительность, по правому краю.
        if let Some(d) = t.duration {
            let g = plain(ui.painter(), &common::fmt_time(d), TypeRole::BodyMedium.style(), variant);
            ui.painter().galley(pos2(cols.duration.1 - g.size().x, cy - g.size().y * 0.5), g, variant);
        }
        // ⋮.
        let slot = Rect::from_center_size(pos2((cols.more.0 + cols.more.1) * 0.5, cy), vec2(MORE_W, MORE_W));
        let mut mui = ui.new_child(UiBuilder::new().max_rect(slot).id_salt(("tbl-more", i)));
        let more = mui.add(IconButton::new(Icon::MoreVert).size(Size::Xs).tooltip(i18n::common().more).id_salt(("tbl-more-btn", i)));
        nav = pages.track_menu_attach(&more, t, state, out).or(nav);

        // A second tap of a double click on ▶ must not pause what the first started.
        if resp.double_clicked() || (cell.clicked() && !cell.double_clicked()) {
            out.push(if is_cur {
                Command::TogglePlay
            } else {
                Command::PlayTracks {
                    tracks: rows.iter().map(|t| t.id).collect(),
                    start: i - offset,
                    context: nikgob_view::QueueOrigin::Library,
                }
            });
        }
        nav = pages.track_context_menu(&resp, t, state, out).or(nav);
    }

    // Header, pinned at the top of the viewport (below floating top chrome) once scrolled past.
    let top = rect.top().max(clip.top() + pages.top_inset);
    let scrolled = top > rect.top() + 0.5;
    let header = Rect::from_min_size(pos2(rect.left(), top), vec2(width, HEADER_H));
    let (header_fill, divider_stroke) = if let Some(bar) = crate::glass::surface::app_bar(&theme, scrolled) {
        let div = crate::glass::surface::divider(&theme, false).unwrap_or(bar.bottom_stroke);
        (bar.fill, div)
    } else {
        (s.surface, Stroke::new(1.0, s.outline_variant))
    };
    if header_fill.a() > 0 {
        ui.painter().rect_filled(header, 0.0, header_fill);
    }
    ui.interact(header, ui.id().with("tbl-header"), Sense::click());
    ui.painter().line_segment(
        [pos2(header.left(), header.bottom() - 0.5), pos2(header.right(), header.bottom() - 0.5)],
        divider_stroke,
    );
    let cy = header.center().y;
    let mut sort = None;
    let title_x = cols.title.0 + COVER_W + 12.0;
    // (label, x range, sort it triggers)
    let mut cells: Vec<(&str, (f32, f32), Option<TrackSort>, bool)> = vec![
        ("#", cols.num, Some(TrackSort::Added), false),
        (i18n::sound_facts().tag_title, (title_x, title_x + 76.0), Some(TrackSort::Title), false),
        (i18n::sound_facts().tag_artist, (title_x + 92.0, title_x + 92.0 + 92.0), Some(TrackSort::Artist), false),
    ];
    if let Some(a) = cols.album {
        cells.push((i18n::sound_facts().tag_album, a, Some(TrackSort::Album), false));
    }
    if let Some(q) = cols.quality {
        cells.push((i18n::library().quality_col, q, None, false));
    }
    cells.push((i18n::sound_facts().duration, cols.duration, Some(TrackSort::Duration), true));
    for (label, (x0, x1), by, right) in cells {
        let by = by.filter(|_| hits.is_none());
        let active = by.is_some() && by == Some(lib.track_sort);
        let color = if active { s.on_surface } else { s.on_surface_variant };
        let g = line(ui.painter(), label, TypeRole::LabelLarge.style(), color, x1 - x0);
        let w = g.size().x;
        let x = if right { x1 - w } else { x0 };
        let text = Rect::from_min_size(pos2(x, cy - g.size().y * 0.5), g.size());
        if let Some(by) = by {
            let hit = text.expand2(vec2(8.0, 12.0));
            let r = ui.interact(hit, ui.id().with(("tbl-sort", label)), Sense::click());
            let k = anim::fraction(
                ui.ctx(),
                ui.id().with(("tbl-sort-layer", label)),
                if r.hovered() { state_layer::HOVER } else { 0.0 },
                motion.fast_effects,
            );
            paint::state_layer(ui.painter(), hit, Radii::all(shape::SMALL), s.on_surface, k);
            let r = r.on_hover_cursor(egui::CursorIcon::PointingHand);
            if r.clicked() && !active {
                sort = Some(by);
            }
        }
        ui.painter().galley(text.min, g, color);
        if active {
            let ix = if right { text.left() - 12.0 } else { text.right() + 12.0 };
            Icon::ExpandMore
                .widget(false, color, 16.0)
                .paint_at(ui, Rect::from_center_size(pos2(ix, cy), vec2(16.0, 16.0)));
        }
    }
    if let Some(sort) = sort {
        // Reload the visible window in the new order.
        pages.track_window = (first, last);
        let offset = first.saturating_sub(50);
        out.push(Command::LoadTracks { offset, limit: last.saturating_sub(offset) + 150, sort });
    }
    nav
}

#[cfg(test)]
mod perf_tests {
    use super::*;
    use nikgob_view::{ArtistLinks, DownloadedDay, ReleaseId, TrackId};

    fn sample_release(artist: &str, title: &str) -> ReleaseCard {
        ReleaseCard {
            id: ReleaseId::new(),
            title: title.into(),
            artist: artist.into(),
            artists: ArtistLinks::default(),
            year: Some(2024),
            release_type: ReleaseType::Album,
            cover: None,
            local_tracks: 1,
            total_tracks: Some(1),
            liked: false,
            added_at: 1_700_000_000_000,
            better: false,
            mine: None,
            mine_local: 1,
            whole: false,
        }
    }

    fn sample_track(title: &str) -> TrackRow {
        TrackRow {
            id: TrackId::new(),
            title: title.into(),
            artist: "Artist".into(),
            album: None,
            release_id: None,
            artists: ArtistLinks::default(),
            disc_no: 1,
            track_no: 1,
            duration: None,
            quality: None,
            source: None,
            has_local: true,
            recording_local: false,
            liked: false,
            cover: None,
            clip: false,
            in_library: true,
            temporary: false,
        }
    }

    #[test]
    fn albums_cache_reuses_grouping_across_revision_bumps_and_invalidates_on_change() {
        let ctx = egui::Context::default();
        let mut state = ViewState::default();
        state.revision = 1;
        state.library.releases = vec![
            sample_release("Alpha", "One"),
            sample_release("Beta", "Two"),
            sample_release("Gamma", "Three"),
        ];
        let pages = PageState::default();
        let words = shelf::words(&pages.library_filter);

        let c1 = cached_albums(&ctx, &state, &pages, &words, 4, false, 1_700_000_000_000);
        // Same revision: O(1) Arc hit.
        let c2 = cached_albums(&ctx, &state, &pages, &words, 4, false, 1_700_000_000_000);
        assert!(Arc::ptr_eq(&c1, &c2));

        // Playback tick bumps revision without mutating library: reuses grouped indices.
        state.revision = 2;
        let c3 = cached_albums(&ctx, &state, &pages, &words, 4, false, 1_700_000_000_000);
        assert_eq!(c3.shown_indices, c1.shown_indices);
        assert_eq!(c3.groups, c1.groups);
        assert_eq!(c3.last_revision, 2);

        // Actual release addition invalidates cache.
        state.revision = 3;
        state.library.releases.push(sample_release("Delta", "Four"));
        let c4 = cached_albums(&ctx, &state, &pages, &words, 4, false, 1_700_000_000_000);
        assert_eq!(c4.shown_indices.len(), 4);
    }

    #[test]
    fn albums_cache_invalidates_on_cyrillic_and_same_length_retag() {
        let ctx = egui::Context::default();
        let mut state = ViewState::default();
        state.revision = 1;
        state.library.release_sort = ReleaseSort::Artist;
        state.library.releases = vec![
            sample_release("Ария", "Album 10"),
            sample_release("Кино", "(A) Live"),
        ];
        let pages = PageState::default();
        let words = shelf::words("брия");

        let c1 = cached_albums(&ctx, &state, &pages, &words, 4, false, 1_700_000_000_000);
        assert!(c1.shown_indices.is_empty());

        // Retagging Cyrillic first letter (same byte length, same leading UTF-8
        // byte 0xD0, same last byte) and middle digits must invalidate hash.
        state.revision = 2;
        state.library.releases[0].artist = "Брия".into();
        state.library.releases[0].title = "Album 20".into();
        let c2 = cached_albums(&ctx, &state, &pages, &words, 4, false, 1_700_000_000_000);
        assert_eq!(c2.shown_indices.as_slice(), &[0]);
        assert_eq!(c2.groups.first().map(|g| g.label.as_str()), Some("Б"));
    }

    #[test]
    fn downloaded_binary_search_finds_exact_visible_days() {
        let days = vec![
            DownloadedDay { label: "Day 1".into(), tracks: vec![sample_track("A"), sample_track("B")] },
            DownloadedDay { label: "Day 2".into(), tracks: vec![sample_track("C"); 10] },
            DownloadedDay { label: "Day 3".into(), tracks: vec![sample_track("D"); 5] },
        ];
        let (spans, total_h) = downloaded_day_spans(&days, 36.0, 76.0);
        assert_eq!(spans.len(), 3);
        assert_eq!(spans[1].base_track, 2);
        assert_eq!(spans[2].base_track, 12);
        assert!(total_h > spans[2].top);

        // Viewport inside Day 2 only.
        let mid_top = spans[1].tracks_top + 100.0;
        let mid_bot = spans[1].tracks_top + 400.0;
        assert_eq!(visible_downloaded_days(&spans, mid_top, mid_bot), 1..2);

        // Viewport spanning Day 2 bottom into Day 3 top.
        assert_eq!(
            visible_downloaded_days(&spans, spans[1].bottom - 10.0, spans[2].top + 50.0),
            1..3
        );
    }
}
