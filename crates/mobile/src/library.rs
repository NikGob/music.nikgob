//! Библиотека (Metrolist's library): the search bar at the top, the chips
//! of what to show in a row under it — «Плейлисты», «Альбомы»,
//! «Исполнители», «Треки» — and with none of them the playlists over the
//! latest albums. A chip tapped again, or ✕ before the chips, goes back to
//! all of it. Under a chip, a row of its tools: the sort (a sheet) or a new
//! playlist on the left, grid or list on the right. Albums, playlists and
//! artists stand in two columns, 12 dp from the edge; the tracks are one
//! long list loaded as it scrolls.

use egui::{Context, Id, Rect, Sense, Stroke, Ui, UiBuilder, pos2, vec2};
use nikgob_core::i18n::{Locale, common_in, mobile_in, nav_in};
use nikgob_md3e::components::paint::{self, Radii};
use nikgob_md3e::components::{BottomSheet, Button, ConnectedGroup, FilterChip, IconButton, Size, Style, TextInputDialog, TextInputResult, anim};
use nikgob_md3e::{Icon, Theme, TypeRole};
use nikgob_view::{Command, LIKED_PLAYLIST, LibraryTab, PlaylistCard, PrefPatch, ReleaseSort, Route, TrackSort, ViewState};

use crate::parts::{self, PageOut, Picture};
use crate::rows::{self, Look};
use crate::{PageFrame, text};

const TRACK_SORTS: [TrackSort; 5] = [TrackSort::Artist, TrackSort::Title, TrackSort::Album, TrackSort::Added, TrackSort::Duration];
const RELEASE_SORTS: [ReleaseSort; 4] = [ReleaseSort::Artist, ReleaseSort::Title, ReleaseSort::Year, ReleaseSort::Added];

/// Visible library playlists with «Любимые» (`LIKED_PLAYLIST`) always pinned first.
fn visible_playlists(state: &ViewState) -> Vec<&PlaylistCard> {
    let mut playlists: Vec<&PlaylistCard> = state
        .library
        .playlists
        .iter()
        .filter(|p| p.id == LIKED_PLAYLIST || !p.pinned || p.track_count > 0)
        .collect();
    playlists.sort_by_key(|p| p.id != LIKED_PLAYLIST);
    playlists
}

fn allow_web_prefetch(state: &ViewState) -> bool {
    state.prefs.allow_bg_enrichment() && !state.network_metered
}

fn prefetch_playlist_thumb(ctx: &Context, p: &PlaylistCard, size: egui::Vec2, allow_web: bool) {
    if allow_web {
        parts::prefetch_playlist_thumb(ctx, p, size);
        return;
    }
    if p.id == LIKED_PLAYLIST {
        return;
    }
    if p.covers.len() >= 2 {
        let half = size * 0.5;
        for c in p.covers.iter().take(4).filter(|c| c.web_url().is_none()) {
            nikgob_md3e::covers::prefetch(ctx, &c.uri(), half);
        }
    } else if let Some(c) = p.cover.as_ref().filter(|c| c.web_url().is_none()) {
        nikgob_md3e::covers::prefetch(ctx, &c.uri(), size);
    }
}

/// The sort a track list offers, in `loc`.
fn track_sort_label_in(loc: Locale, s: TrackSort) -> &'static str {
    let m = mobile_in(loc);
    match s {
        TrackSort::Artist => m.sort_by_artist,
        TrackSort::Title => m.sort_by_title,
        TrackSort::Album => m.sort_by_album,
        TrackSort::Added => m.sort_recently_added,
        TrackSort::Duration => m.sort_by_duration,
    }
}

/// The sort an album list offers, in `loc`.
fn release_sort_label_in(loc: Locale, s: ReleaseSort) -> &'static str {
    let m = mobile_in(loc);
    match s {
        ReleaseSort::Artist => m.sort_by_artist,
        ReleaseSort::Title => m.sort_by_title,
        ReleaseSort::Year => m.sort_by_year,
        ReleaseSort::Added => m.sort_recently_added,
    }
}

/// The chips, in their order.
const CHIP_TABS: [LibraryTab; 4] = [LibraryTab::Playlists, LibraryTab::Albums, LibraryTab::Artists, LibraryTab::Tracks];

/// A chip's label in `loc`.
const fn chip_label_in(loc: Locale, tab: LibraryTab) -> &'static str {
    let m = mobile_in(loc);
    match tab {
        LibraryTab::Playlists => m.chip_playlists,
        LibraryTab::Albums => m.chip_albums,
        LibraryTab::Artists => m.chip_artists,
        LibraryTab::Tracks => m.chip_tracks,
        _ => "",
    }
}

#[derive(Default)]
pub struct Library {
    pub chip: Option<LibraryTab>,
    list: bool,
    sorting: bool,
    naming: bool,
    name: String,
    /// The window of tracks last asked for.
    asked: Option<(usize, usize)>,
}

impl Library {
    /// Cards in a list instead of a grid (screenshot runs).
    pub fn set_list(&mut self, on: bool) {
        self.list = on;
    }

    /// A route asked for this chip (`All`: none).
    pub fn set_tab(&mut self, tab: LibraryTab) {
        self.chip = CHIP_TABS.contains(&tab).then_some(tab);
    }

    /// True while the sort sheet or the new-playlist dialog is open.
    pub fn has_overlay(&self) -> bool {
        self.sorting || self.naming
    }

    /// Closes the topmost open library overlay (dialog or sort sheet).
    pub fn close_overlay(&mut self) -> bool {
        if self.naming {
            self.naming = false;
            return true;
        }
        if self.sorting {
            self.sorting = false;
            return true;
        }
        false
    }

    /// Closes every open library overlay (used when navigating away from Library).
    pub fn close_all_overlays(&mut self) {
        self.naming = false;
        self.sorting = false;
    }

    #[cfg(test)]
    pub(crate) fn open_sort(&mut self) {
        self.sorting = true;
    }

    #[cfg(test)]
    pub(crate) fn open_new_playlist(&mut self) {
        self.naming = true;
    }

    pub fn show(&mut self, ui: &mut Ui, frame: PageFrame, state: &ViewState, out: &mut Vec<Command>) -> PageOut {
        let mut page = PageOut::default();
        let ctx = ui.ctx().clone();
        let theme = Theme::get(&ctx);
        let s = theme.scheme;
        let lib = &state.library;
        let rect = frame.rect;
        // Title header when search is in the bottom bar; otherwise the search
        // bar stands cleanly at the top above the filter chips.
        let loc = state.prefs.resolved_locale();
        let chips_top = if !state.prefs.mobile_search_in_bar {
            let bar = parts::search_rect(rect, frame.top);
            if parts::search_bar(ui, bar, Id::new("phone-lib-search"), loc) {
                page.search = true;
            }
            if let Some(r) = parts::header_shortcuts(ui, rect.right() - 16.0, bar.center().y, "phone-lib-top") {
                page.nav = Some(r);
            }
            bar.bottom() + 4.0
        } else {
            let head = Rect::from_min_size(pos2(rect.left(), rect.top() + frame.top), vec2(rect.width(), 52.0));
            let style = TypeRole::TitleLarge.emphasized();
            let max_w = (head.width() - 32.0 - parts::HEADER_SHORTCUTS_W - 8.0).max(48.0);
            text::paint_line(ui, pos2(head.left() + 16.0, head.center().y - style.line_height * 0.5), nav_in(loc).library, style, s.on_surface, max_w);
            if let Some(r) = parts::header_shortcuts(ui, head.right() - 16.0, head.center().y, "phone-lib-top") {
                page.nav = Some(r);
            }
            head.bottom()
        };
        // The chips.
        let chips = Rect::from_min_size(pos2(rect.left(), chips_top), vec2(rect.width(), 48.0));
        self.chips(ui, chips, state, out);
        // The chip's tools.
        let mut top = chips.bottom() + 4.0;
        if self.chip.is_some() {
            let row = Rect::from_min_size(pos2(rect.left() + 16.0, chips.bottom()), vec2(rect.width() - 32.0, 48.0));
            self.tools(ui, row, state);
            top = row.bottom() + 4.0;
        }
        let body = Rect::from_min_max(pos2(rect.left(), top), rect.max);
        let mut bui = ui.new_child(egui::UiBuilder::new().max_rect(body).id_salt(("lib-body", self.chip.map(|c| c as u8))));
        bui.set_clip_rect(body.intersect(ui.clip_rect()));
        let here = Route::Library(self.chip.unwrap_or(LibraryTab::All));
        let drag = !nikgob_md3e::is_horizontal_drag(&ctx);
        let scroll_id = ("lib-scroll", self.chip.map(|c| c as u8), state.prefs.library_only_downloaded);
        crate::scroll_drag(&bui, scroll_id, frame.reset, drag).show(&mut bui, |ui| {
            if !lib.loaded {
                parts::loading(ui);
                return;
            }
            match self.chip {
                None => self.overview(ui, state, &mut page),
                Some(LibraryTab::Playlists) => self.playlists(ui, state, &mut page),
                Some(LibraryTab::Albums) => self.albums(ui, &lib.releases, allow_web_prefetch(state), loc, &mut page),
                Some(LibraryTab::Artists) => self.artists(ui, state, &mut page),
                Some(LibraryTab::Tracks) => self.tracks(ui, state, &here, out, &mut page),
                Some(_) => parts::nothing(ui, loc),
            }
            ui.add_space(24.0 + frame.bottom_pad);
        });
        self.sheets(&ctx, state, out);
        page
    }

    /// The sort or a new playlist on the left, grid or list on the right.
    fn tools(&mut self, ui: &mut Ui, row: Rect, state: &ViewState) {
        let lib = &state.library;
        let loc = state.prefs.resolved_locale();
        let m = mobile_in(loc);
        let mut left = ui.new_child(UiBuilder::new().max_rect(row).layout(egui::Layout::left_to_right(egui::Align::Center)).id_salt("lib-tools"));
        match self.chip {
            Some(LibraryTab::Albums) => {
                if left.add(Button::new(release_sort_label_in(loc, lib.release_sort)).icon(Icon::Sort).style(Style::Tonal).size(Size::S).id_salt("lib-sort")).clicked() {
                    self.sorting = true;
                }
            }
            Some(LibraryTab::Tracks) => {
                if left.add(Button::new(track_sort_label_in(loc, lib.track_sort)).icon(Icon::Sort).style(Style::Tonal).size(Size::S).id_salt("lib-sort")).clicked() {
                    self.sorting = true;
                }
            }
            Some(LibraryTab::Playlists) => {
                if left.add(Button::new(m.new_playlist).icon(Icon::Add).style(Style::Tonal).size(Size::S).id_salt("lib-new-playlist")).clicked() {
                    self.name.clear();
                    self.naming = true;
                }
            }
            _ => {}
        }
        if !matches!(self.chip, Some(LibraryTab::Tracks)) {
            // Two icon buttons of the connected group, 40 dp each.
            let w = 2.0 * 40.0 + 2.0 + 8.0;
            let r = Rect::from_min_max(pos2(row.right() - w, row.top()), row.max);
            let mut rui = ui.new_child(UiBuilder::new().max_rect(r).layout(egui::Layout::right_to_left(egui::Align::Center)).id_salt("lib-layouts"));
            let picked = ConnectedGroup::new("lib-layout", &[m.layout_grid, m.layout_list]).icons(&[Icon::GridView, Icon::ViewList]).size(Size::S).show(&mut rui, usize::from(self.list));
            if let Some(i) = picked {
                self.list = i == 1;
            }
        }
    }

    fn chips(&mut self, ui: &mut Ui, rect: Rect, state: &ViewState, out: &mut Vec<Command>) {
        let loc = state.prefs.resolved_locale();
        let mut cui = ui.new_child(egui::UiBuilder::new().max_rect(rect).id_salt("lib-chips"));
        cui.set_clip_rect(rect.intersect(ui.clip_rect()));
        nikgob_md3e::horizontal_scroll(&cui, "lib-chips-scroll")
            .show(&mut cui, |ui| {
                ui.allocate_ui_with_layout(vec2(ui.available_width(), rect.height()), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.add_space(16.0);
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if self.chip.is_some() && ui.add(IconButton::new(Icon::Close).size(nikgob_md3e::components::Size::Xs).id_salt("lib-chip-clear")).clicked() {
                        self.chip = None;
                    }
                    for tab in CHIP_TABS {
                        let label = chip_label_in(loc, tab);
                        let on = self.chip == Some(tab);
                        if ui.add(FilterChip::new(label, on).id_salt(("lib-chip", tab as u8))).clicked() {
                            self.chip = if on { None } else { Some(tab) };
                            self.asked = None;
                            if self.chip == Some(LibraryTab::Tracks) {
                                out.push(Command::LoadTracks { offset: 0, limit: 200, sort: state.library.track_sort });
                            }
                        }
                    }
                    let dl_only = state.prefs.library_only_downloaded;
                    if ui
                        .add(
                            FilterChip::new(mobile_in(loc).downloaded_only_chip, dl_only)
                                .icon(Icon::DownloadDone)
                                .id_salt("lib-chip-downloaded"),
                        )
                        .clicked()
                    {
                        self.asked = None;
                        out.push(Command::SetPref(PrefPatch::LibraryOnlyDownloaded(!dl_only)));
                    }
                    ui.add_space(16.0);
                });
            });
    }

    fn overview(&mut self, ui: &mut Ui, state: &ViewState, page: &mut PageOut) {
        let loc = state.prefs.resolved_locale();
        let m = mobile_in(loc);
        let allow_web = allow_web_prefetch(state);
        let pls = visible_playlists(state);
        if !pls.is_empty() {
            parts::section_head(ui, m.chip_playlists);
            parts::grid2_prefetch(
                ui,
                "lib-ov-pl",
                pls.len(),
                |ctx, i, sz| prefetch_playlist_thumb(ctx, pls[i], sz, allow_web),
                |ui, i, r| {
                    let p = pls[i];
                    if parts::playlist_grid_card(ui, r, Id::new(("lib-ov-pl-card", p.id)), p, &text::tracks_in(loc, u64::from(p.track_count))).clicked() {
                        page.nav = Some(Route::Playlist(p.id));
                    }
                },
            );
        }
        let albums = if state.library.releases.is_empty() { &state.library.recently_added } else { &state.library.releases };
        if !albums.is_empty() {
            parts::section_head(ui, m.chip_albums);
            self.album_cards(ui, albums, allow_web, page, false);
        } else if pls.is_empty() {
            parts::nothing(ui, loc);
        }
    }

    fn playlist_items(ui: &mut Ui, pls: &[&PlaylistCard], allow_web: bool, loc: Locale, page: &mut PageOut) {
        let area = rows::list(ui, "lib-pl-list", pls.len(), rows::ROW_H, |ui, i, _r| {
            let p = pls[i];
            if parts::playlist_media_row(ui, Id::new(("lib-pl", p.id)), p, &text::tracks_in(loc, u64::from(p.track_count))).clicked() {
                page.nav = Some(Route::Playlist(p.id));
            }
        });
        rows::prefetch_covers(ui, area, rows::ROW_H, pls.len(), |i| {
            let p = pls[i];
            (p.id != LIKED_PLAYLIST)
                .then(|| {
                    p.cover
                        .as_ref()
                        .or_else(|| p.covers.first())
                        .filter(|c| allow_web || c.web_url().is_none())
                        .map(|c| c.uri())
                })
                .flatten()
        });
    }

    fn playlists(&mut self, ui: &mut Ui, state: &ViewState, page: &mut PageOut) {
        let loc = state.prefs.resolved_locale();
        let allow_web = allow_web_prefetch(state);
        let pls = visible_playlists(state);
        if pls.is_empty() {
            parts::nothing(ui, loc);
            return;
        }
        if self.list {
            Self::playlist_items(ui, &pls, allow_web, loc, page);
            return;
        }
        parts::grid2_prefetch(
            ui,
            "lib-pl",
            pls.len(),
            |ctx, i, sz| prefetch_playlist_thumb(ctx, pls[i], sz, allow_web),
            |ui, i, r| {
                let p = pls[i];
                if parts::playlist_grid_card(ui, r, Id::new(("lib-pl-card", p.id)), p, &text::tracks_in(loc, u64::from(p.track_count))).clicked() {
                    page.nav = Some(Route::Playlist(p.id));
                }
            },
        );
    }

    fn albums(&mut self, ui: &mut Ui, releases: &[nikgob_view::ReleaseCard], allow_web: bool, loc: Locale, page: &mut PageOut) {
        if releases.is_empty() {
            parts::nothing(ui, loc);
        } else {
            self.album_cards(ui, releases, allow_web, page, self.list);
        }
    }

    fn album_cards(&mut self, ui: &mut Ui, releases: &[nikgob_view::ReleaseCard], allow_web: bool, page: &mut PageOut, list: bool) {
        let sub = |r: &nikgob_view::ReleaseCard| match r.year {
            Some(y) => format!("{} • {y}", r.artist),
            None => r.artist.clone(),
        };
        if list {
            let area = rows::list(ui, "lib-al-list", releases.len(), rows::ROW_H, |ui, i, _r| {
                let r = &releases[i];
                let uri = r.cover.as_ref().map(|c| c.uri());
                if parts::media_row(ui, Id::new(("lib-al", r.id)), uri.as_deref(), &r.title, &sub(r), Picture::Square).clicked() {
                    page.nav = Some(Route::Release(r.id));
                }
            });
            rows::prefetch_covers(ui, area, rows::ROW_H, releases.len(), |i| {
                releases[i]
                    .cover
                    .as_ref()
                    .filter(|c| allow_web || c.web_url().is_none())
                    .map(|c| c.uri())
            });
            return;
        }
        parts::grid2_prefetch(
            ui,
            "lib-al",
            releases.len(),
            |ctx, i, sz| {
                if let Some(c) = releases[i].cover.as_ref().filter(|c| allow_web || c.web_url().is_none()) {
                    nikgob_md3e::covers::prefetch(ctx, &c.uri(), sz);
                }
            },
            |ui, i, rect| {
                let r = &releases[i];
                let uri = r.cover.as_ref().map(|c| c.uri());
                if parts::grid_card(ui, rect, Id::new(("lib-al-card", r.id)), uri.as_deref(), &r.title, &sub(r), Picture::Square).clicked() {
                    page.nav = Some(Route::Release(r.id));
                }
            },
        );
    }

    fn artists(&mut self, ui: &mut Ui, state: &ViewState, page: &mut PageOut) {
        let loc = state.prefs.resolved_locale();
        let allow_web = allow_web_prefetch(state);
        let artists = &state.library.artists;
        if artists.is_empty() {
            parts::nothing(ui, loc);
            return;
        }
        let sub = |a: &nikgob_view::ArtistCard| if a.track_count > 0 { text::tracks_in(loc, u64::from(a.track_count)) } else { String::new() };
        if self.list {
            let area = rows::list(ui, "lib-ar-list", artists.len(), rows::ROW_H, |ui, i, _r| {
                let a = &artists[i];
                let uri = a.image.as_ref().map(|c| c.uri());
                if parts::media_row(ui, Id::new(("lib-ar", a.id)), uri.as_deref(), &a.name, &sub(a), Picture::Round).clicked() {
                    page.nav = Some(Route::Artist(a.id));
                }
            });
            rows::prefetch_covers(ui, area, rows::ROW_H, artists.len(), |i| {
                artists[i]
                    .image
                    .as_ref()
                    .filter(|c| allow_web || c.web_url().is_none())
                    .map(|c| c.uri())
            });
            return;
        }
        parts::grid3_prefetch(
            ui,
            "lib-ar",
            artists.len(),
            |ctx, i, sz| {
                if let Some(c) = artists[i].image.as_ref().filter(|c| allow_web || c.web_url().is_none()) {
                    nikgob_md3e::covers::prefetch(ctx, &c.uri(), sz);
                }
            },
            |ui, i, r| {
                let a = &artists[i];
                let uri = a.image.as_ref().map(|c| c.uri());
                if parts::grid_card(ui, r, Id::new(("lib-ar-card", a.id)), uri.as_deref(), &a.name, &sub(a), Picture::Round).clicked() {
                    page.nav = Some(Route::Artist(a.id));
                }
            },
        );
    }

    /// Every track, loaded a window at a time around what is in sight.
    fn tracks(&mut self, ui: &mut Ui, state: &ViewState, here: &Route, out: &mut Vec<Command>, page: &mut PageOut) {
        let lib = &state.library;
        let n = lib.track_count;
        if n == 0 {
            parts::nothing(ui, state.prefs.resolved_locale());
            return;
        }
        let top = ui.cursor().top();
        let sight = rows::in_sight(ui.clip_rect(), top, rows::ROW_H, n);
        let loaded = lib.tracks_offset..lib.tracks_offset + lib.tracks.len();
        let covered = sight.is_empty() || (loaded.start <= sight.start && sight.end <= loaded.end);
        if !covered {
            let offset = sight.start.saturating_sub(60);
            let limit = sight.len() + 180;
            if self.asked != Some((offset, limit)) {
                self.asked = Some((offset, limit));
                out.push(Command::LoadTracks { offset, limit, sort: lib.track_sort });
            }
        }
        let has_mesh_peer = rows::has_mesh_peer(state);
        let area = rows::list(ui, "lib-tracks", n, rows::ROW_H, |ui, i, r| {
            let Some(t) = i.checked_sub(lib.tracks_offset).and_then(|k| lib.tracks.get(k)) else {
                // Not loaded yet: the row's place, quiet.
                let s = Theme::get(ui.ctx()).scheme;
                let c = rows::thumb_rect(r);
                ui.painter().rect_filled(c, rows::THUMB_R, s.surface_container_high);
                return;
            };
            let look = Look::list_with_peer(t, state, has_mesh_peer);
            let o = rows::track(ui, r, Id::new(("lib-track", t.id)), t, look, state);
            if o.tap {
                out.push(if look.playing {
                    Command::TogglePlay
                } else {
                    Command::PlayLibraryTracks {
                        start: Some(t.id),
                        sort: lib.track_sort,
                        filter: None,
                        shuffle: false,
                    }
                });
            }
            if o.play_next {
                out.push(Command::PlayNext(vec![t.id]));
            }
            if o.menu {
                page.menu = Some((t.clone(), here.clone()));
            }
        });
        let allow_web = allow_web_prefetch(state);
        rows::prefetch_covers(ui, area, rows::ROW_H, n, |i| {
            i.checked_sub(lib.tracks_offset)
                .and_then(|k| lib.tracks.get(k))
                .and_then(|t| t.cover.as_ref().filter(|c| allow_web || c.web_url().is_none()).map(|c| c.uri()))
        });
    }

    /// The sort sheet and the new playlist's name.
    fn sheets(&mut self, ctx: &Context, state: &ViewState, out: &mut Vec<Command>) {
        let loc = state.prefs.resolved_locale();
        if self.naming {
            let mut open = true;
            let m = mobile_in(loc);
            let c = common_in(loc);
            let r = TextInputDialog::new("lib-new-playlist", m.new_playlist, m.name_placeholder)
                .icon(Icon::PlaylistAdd)
                .buttons(m.create, c.cancel)
                .validate(|t| t.trim().is_empty().then(|| m.enter_name.to_owned()))
                .show(ctx, &mut open, &mut self.name);
            if matches!(r, Some(TextInputResult::Confirmed)) {
                out.push(Command::CreatePlaylist(self.name.trim().to_owned()));
            }
            if r.is_some() || !open {
                self.naming = false;
            }
        }
        let tracks = self.chip == Some(LibraryTab::Tracks);
        let options: Vec<(&str, bool, Command)> = if tracks {
            TRACK_SORTS
                .into_iter()
                .map(|s| (track_sort_label_in(loc, s), state.library.track_sort == s, Command::LoadTracks { offset: 0, limit: 200, sort: s }))
                .collect()
        } else {
            RELEASE_SORTS.into_iter().map(|s| (release_sort_label_in(loc, s), state.library.release_sort == s, Command::SortReleases(s))).collect()
        };
        let screen = ctx.content_rect();
        let mut picked = None;
        BottomSheet::new("lib-sort-sheet")
            .height(36.0 + options.len() as f32 * 56.0 + 16.0)
            .max_width(screen.width())
            .padding(16.0, 16.0)
            .show(ctx, &mut self.sorting, |ui| {
                let theme = Theme::get(ui.ctx());
                let s = theme.scheme;
                ui.spacing_mut().item_spacing.y = 0.0;
                for (i, (label, on, _)) in options.iter().enumerate() {
                    let (slot, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 56.0), Sense::click());
                    let r = slot.shrink2(vec2(0.0, 1.5));
                    let radii = Radii::all(18.0);
                    let (fill, ink) = if *on { (s.secondary_container, s.on_secondary_container) } else { (s.surface_container_high, s.on_surface) };
                    paint::container(ui.painter(), r, radii, fill, Stroke::NONE);
                    let pressed = resp.is_pointer_button_down_on() && nikgob_md3e::drag_axis(ctx) == nikgob_md3e::DragAxis::Undecided;
                    let layer = anim::fraction(ctx, resp.id.with("press"), if pressed { 0.10 } else { 0.0 }, theme.motion.fast_effects);
                    paint::state_layer(ui.painter(), r, radii, ink, layer);
                    let style = if *on { TypeRole::BodyLarge.emphasized() } else { TypeRole::BodyLarge.style() };
                    text::paint_line(ui, pos2(r.left() + 16.0, r.center().y - style.line_height * 0.5), *label, style, ink, r.width() - 64.0);
                    if *on {
                        let check = Rect::from_center_size(pos2(r.right() - 24.0, r.center().y), vec2(22.0, 22.0));
                        Icon::Check.widget(true, ink, 22.0).paint_at(ui, check);
                    }
                    if resp.clicked() {
                        picked = Some(i);
                    }
                }
            });
        if let Some(i) = picked
            && let Some((_, _, c)) = options.into_iter().nth(i)
        {
            out.push(c);
            self.asked = None;
            self.sorting = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playlist_views_keep_liked_and_user_lists_and_skip_empty_pins() {
        let mut state = ViewState::default();
        let card = |id, pinned, track_count| PlaylistCard {
            id,
            name: String::new(),
            cover: None,
            covers: Vec::new(),
            track_count,
            pinned,
            cover_mode: Default::default(),
            service: None,
        };
        let user = nikgob_view::PlaylistId::new();
        let populated = nikgob_view::PlaylistId::new();
        state.library.playlists = vec![
            card(LIKED_PLAYLIST, true, 0),
            card(nikgob_view::PlaylistId::new(), true, 0),
            card(user, false, 0),
            card(populated, true, 1),
        ];
        let ids: Vec<_> = visible_playlists(&state).into_iter().map(|p| p.id).collect();
        assert_eq!(ids, [LIKED_PLAYLIST, user, populated]);
    }

    #[test]
    fn liked_playlist_is_always_pinned_first_even_when_others_precede_it() {
        let mut state = ViewState::default();
        let card = |id, pinned, track_count| PlaylistCard {
            id,
            name: String::new(),
            cover: None,
            covers: Vec::new(),
            track_count,
            pinned,
            cover_mode: Default::default(),
            service: None,
        };
        let first_user = nikgob_view::PlaylistId::new();
        let populated_pin = nikgob_view::PlaylistId::new();
        let empty_pin = nikgob_view::PlaylistId::new();
        let later_user = nikgob_view::PlaylistId::new();
        state.library.playlists = vec![
            card(first_user, false, 12),
            card(populated_pin, true, 4),
            card(empty_pin, true, 0),
            card(LIKED_PLAYLIST, true, 0),
            card(later_user, false, 3),
        ];
        let ids: Vec<_> = visible_playlists(&state).into_iter().map(|p| p.id).collect();
        assert_eq!(ids, [LIKED_PLAYLIST, first_user, populated_pin, later_user]);
    }
}
