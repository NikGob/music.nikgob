//! Поиск, opened by the search bar of Главная or Библиотека over the page:
//! its own bar at the top with ← (it takes the keyboard as it opens), then
//! the one answer of the library and the services together: the best
//! match, the songs, the albums, the artists and the playlists. A song
//! plays the answer's songs from it. While the services are asked the
//! library's own hits stand as the answer (they come at once), and an
//! answer with nothing in it says so.

use egui::{Id, Rect, Sense, Stroke, Ui, UiBuilder, pos2, vec2};
use nikgob_core::i18n::{common, mobile};
use nikgob_md3e::components::paint::{self, Radii};
use nikgob_md3e::components::{IconButton, SearchBar, Size, anim};
use nikgob_md3e::{Icon, Theme, TypeRole};
use nikgob_shapes::{MaterialShape, paint::fill_shape};
use nikgob_view::{
    Command, PrefPatch, QueueOrigin, Route, SearchAlbum, SearchAnswer, SearchArtist, SearchPlaylist, SearchTrack, SearchView, StreamPage,
    TopResult, ViewState,
};

use crate::parts::{self, PageOut, Picture};
use crate::rows::{self, Look};
use crate::{PageFrame, text};

/// The text rests this long before it is looked for.
const DEBOUNCE: f64 = 0.18;
/// Idle time after the last edit before automatically saving a completed query.
const HISTORY_IDLE: f64 = 1.6;
/// Maximum recent searches kept in preferences.
const HISTORY_MAX: usize = 15;

#[derive(Default)]
pub struct Search {
    query: String,
    sent: String,
    edited: Option<f64>,
    /// Query waiting to be persisted into recent history once idle.
    history_pending: Option<(String, f64)>,
    /// The bar takes the keyboard on the next frame.
    pub focus: bool,
    /// The library's hits as an answer while the merged one is on its way,
    /// and the state's revision they were made at.
    early: Option<(u64, SearchAnswer)>,
}

/// Inserts `query` at the front of `current` (case-insensitive dedup, capped at
/// [`HISTORY_MAX`]). Returns `Some(next)` only when the list changes.
pub fn push_history(current: &[String], query: &str) -> Option<Vec<String>> {
    let q = query.trim();
    if q.chars().count() < 2 {
        return None;
    }
    let ql = q.to_lowercase();
    if current.first().is_some_and(|first| first == q) {
        return None;
    }
    let mut next: Vec<String> = Vec::with_capacity((current.len() + 1).min(HISTORY_MAX));
    next.push(q.to_owned());
    for item in current {
        if item.trim().to_lowercase() != ql {
            next.push(item.clone());
            if next.len() >= HISTORY_MAX {
                break;
            }
        }
    }
    (next != current).then_some(next)
}

/// Removes the entry at `index` from `current`.
pub fn remove_history(current: &[String], index: usize) -> Option<Vec<String>> {
    if index >= current.len() {
        return None;
    }
    let mut next = current.to_vec();
    next.remove(index);
    Some(next)
}

/// The library's own hits for its query as an answer (the merged answer
/// replaces it when it comes).
fn library_answer(v: &SearchView) -> SearchAnswer {
    SearchAnswer {
        query: v.query.clone(),
        tracks: v.tracks.iter().cloned().map(SearchTrack::Library).collect(),
        albums: v.releases.iter().cloned().map(SearchAlbum::Library).collect(),
        artists: v.artists.iter().cloned().map(SearchArtist::Library).collect(),
        playlists: v.playlists.iter().cloned().map(SearchPlaylist::Library).collect(),
        searching: true,
        ..Default::default()
    }
}

/// What answers `q`: the merged answer once it is for `q`, the library's
/// hits while only they are, else the previous answer (none: nothing).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    Merged,
    Library,
    Previous,
}

fn source(v: &SearchView, q: &str) -> Source {
    if v.answer.query.trim() == q {
        Source::Merged
    } else if v.query.trim() == q {
        Source::Library
    } else {
        Source::Previous
    }
}

/// Whether the UI should still wait on in-flight search work before showing
/// «Ничего не нашлось». Offline search is strictly local-only, so once the
/// library hits for `q` arrive it never waits on streaming services.
fn is_waiting(view: &SearchView, from: Source, sent: &str, q: &str, offline: bool) -> bool {
    if offline {
        sent != q || !matches!(from, Source::Library | Source::Merged)
    } else {
        from != Source::Merged || view.answer.searching || view.searching || sent != q
    }
}

/// Where an album of the answer opens.
fn album_route(a: &SearchAlbum) -> Route {
    match a {
        SearchAlbum::Library(r) => Route::Release(r.id),
        SearchAlbum::Stream(c) => c.release.map_or_else(|| Route::Stream(StreamPage::Album(c.remote.clone())), Route::Release),
    }
}

/// Where an artist of the answer opens.
fn artist_route(a: &SearchArtist) -> Route {
    match a {
        SearchArtist::Library(c) => Route::Artist(c.id),
        SearchArtist::Stream(c) => c.artist.map_or_else(|| Route::Stream(StreamPage::Artist(c.remote.clone())), Route::Artist),
    }
}

fn history_radii(i: usize, n: usize) -> Radii {
    let top = if i == 0 { 20.0 } else { 4.0 };
    let bottom = if i + 1 >= n { 20.0 } else { 4.0 };
    Radii([top, top, bottom, bottom])
}

impl Search {
    /// Puts `q` in the bar, looked for on the next frame (screenshot runs).
    pub fn set_query(&mut self, q: &str, now: f64) {
        self.query = q.to_owned();
        self.edited = if q.is_empty() { None } else { Some(now - DEBOUNCE) };
        if q.is_empty() {
            self.sent.clear();
            self.history_pending = None;
        }
    }

    fn debounce(&mut self, now: f64, submitted: bool, out: &mut Vec<Command>) {
        if submitted || self.edited.is_some_and(|t| now - t >= DEBOUNCE) {
            self.edited = None;
            let q = self.query.trim();
            if q != self.sent {
                q.clone_into(&mut self.sent);
                if !q.is_empty() {
                    out.push(Command::Search(q.to_owned()));
                }
            }
        }
    }

    pub fn show(&mut self, ui: &mut Ui, frame: PageFrame, state: &ViewState, out: &mut Vec<Command>) -> PageOut {
        let mut page = PageOut::default();
        let ctx = ui.ctx().clone();
        let now = anim::now(&ctx);
        let rect = frame.rect;
        let show_back = !state.prefs.mobile_search_in_bar;
        let bar = Rect::from_min_size(pos2(rect.left() + 16.0, rect.top() + frame.top + 8.0), vec2(rect.width() - 32.0, 56.0));
        let mut bui = ui.new_child(UiBuilder::new().max_rect(bar).id_salt("phone-search-bar"));
        let o = SearchBar::new("phone-search")
            .placeholder(common().search)
            .back(show_back)
            .shortcut(false)
            .width(bar.width())
            .show(&mut bui, &mut self.query);
        if o.back_clicked {
            page.back = true;
        }
        if std::mem::take(&mut self.focus) {
            o.response.request_focus();
        }
        if o.response.changed() || o.cleared {
            self.edited = Some(now);
            let trimmed = self.query.trim();
            if trimmed.chars().count() >= 2 {
                self.history_pending = Some((trimmed.to_owned(), now));
            } else {
                self.history_pending = None;
            }
        }
        let mut record_history = false;
        self.debounce(now, o.submitted, out);
        let q = self.query.trim();
        if self.edited.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(60));
        }
        if o.submitted && !q.is_empty() {
            record_history = true;
            self.history_pending = None;
        } else if let Some((pending, at)) = &self.history_pending {
            if now - *at >= HISTORY_IDLE && pending == q {
                record_history = true;
                self.history_pending = None;
            } else {
                ctx.request_repaint_after(std::time::Duration::from_millis(120));
            }
        }

        let body = Rect::from_min_max(pos2(rect.left(), bar.bottom() + 8.0), rect.max);
        let mut cui = ui.new_child(UiBuilder::new().max_rect(body).id_salt("phone-search-body"));
        cui.set_clip_rect(body.intersect(ui.clip_rect()));
        if q.is_empty() {
            if let Some(picked) = self.show_history(&mut cui, frame, &state.prefs.search_history, out) {
                self.query = picked.clone();
                self.sent = picked.clone();
                self.edited = None;
                self.history_pending = None;
                o.response.surrender_focus();
                out.push(Command::Search(picked.clone()));
                if let Some(next) = push_history(&state.prefs.search_history, &picked) {
                    out.push(Command::SetPref(PrefPatch::SearchHistory(next)));
                }
            }
            return page;
        }
        let view = &state.search;
        let from = source(view, q);
        if from != Source::Library {
            self.early = None;
        } else if self.early.as_ref().is_none_or(|(rev, _)| *rev != state.revision) {
            self.early = Some((state.revision, library_answer(view)));
        }
        let offline = state.network_offline;
        let waiting = is_waiting(view, from, &self.sent, q, offline);
        let a = self.early.as_ref().map_or(&view.answer, |(_, early)| early);
        let mut interacted_result = false;
        crate::scroll(&cui, "phone-search-scroll", frame.reset).show(&mut cui, |ui| {
            // A scroll started by the finger puts the keyboard away.
            if ui.input(|i| i.pointer.is_decidedly_dragging()) {
                o.response.surrender_focus();
            }
            if a.is_empty() {
                if let Some(e) = a.error.as_ref().filter(|_| !waiting && !offline) {
                    parts::error(ui, e);
                } else if waiting {
                    parts::loading(ui);
                } else {
                    parts::nothing(ui);
                }
                return;
            }
            let picks = || a.tracks.iter().map(SearchTrack::pick).collect();
            if let Some(top) = &a.top {
                parts::section_head(ui, mobile().section_top_result);
                match top {
                    TopResult::Track(t) => {
                        let (uri, sub) = track_face(t);
                        if parts::media_row(ui, Id::new("search-top"), uri.as_deref(), t.title(), &sub, Picture::Square).clicked() {
                            out.push(Command::PlaySearch { tracks: vec![t.pick()], start: 0, context: QueueOrigin::Search { service: None } });
                            interacted_result = true;
                        }
                    }
                    TopResult::Album(al) => {
                        let (uri, title, sub) = album_face(al);
                        if parts::media_row(ui, Id::new("search-top"), uri.as_deref(), &title, &sub, Picture::Square).clicked() {
                            page.nav = Some(album_route(al));
                            interacted_result = true;
                        }
                    }
                    TopResult::Artist(ar) => {
                        let (uri, name) = artist_face(ar);
                        if parts::media_row(ui, Id::new("search-top"), uri.as_deref(), &name, "", Picture::Round).clicked() {
                            page.nav = Some(artist_route(ar));
                            interacted_result = true;
                        }
                    }
                }
            }
            if !a.tracks.is_empty() {
                parts::section_head(ui, mobile().chip_tracks);
                let here = Route::Home;
                let has_mesh_peer = rows::has_mesh_peer(state);
                let area = rows::list(ui, "search-tracks", a.tracks.len(), rows::ROW_H, |ui, i, r| match &a.tracks[i] {
                    SearchTrack::Library(t) => {
                        let look = Look::list_with_peer(t, state, has_mesh_peer);
                        let o = rows::track(ui, r, Id::new(("search-track", i)), t, look, state);
                        if o.tap {
                            out.push(Command::PlaySearch { tracks: picks(), start: i, context: QueueOrigin::Search { service: None } });
                            interacted_result = true;
                        }
                        if o.play_next {
                            out.push(Command::PlayNext(vec![t.id]));
                            interacted_result = true;
                        }
                        if o.menu {
                            page.menu = Some((t.clone(), here.clone()));
                        }
                    }
                    SearchTrack::Stream(t) => {
                        let sub = match t.duration {
                            Some(d) => format!("{} • {}", t.artist, text::duration(d)),
                            None => t.artist.clone(),
                        };
                        if rows::simple(ui, r, Id::new(("search-stream", i)), t.cover_url.as_deref(), &t.title, &sub) {
                            out.push(Command::PlaySearch { tracks: picks(), start: i, context: QueueOrigin::Search { service: None } });
                            interacted_result = true;
                        }
                    }
                });
                rows::prefetch_covers(ui, area, rows::ROW_H, a.tracks.len(), |i| match &a.tracks[i] {
                    SearchTrack::Library(t) => t.cover.as_ref().map(|c| c.uri()),
                    SearchTrack::Stream(t) => t.cover_url.clone(),
                });
            }
            if !a.albums.is_empty() {
                parts::section_head(ui, mobile().chip_albums);
                parts::grid2_prefetch(
                    ui,
                    "search-al",
                    a.albums.len().min(9),
                    |ctx, i, sz| {
                        let (uri, _, _) = album_face(&a.albums[i]);
                        if let Some(u) = uri {
                            nikgob_md3e::covers::prefetch(ctx, &u, sz);
                        }
                    },
                    |ui, i, r| {
                        let al = &a.albums[i];
                        let (uri, title, sub) = album_face(al);
                        if parts::grid_card(ui, r, Id::new(("search-album", i)), uri.as_deref(), &title, &sub, Picture::Square).clicked() {
                            page.nav = Some(album_route(al));
                            interacted_result = true;
                        }
                    },
                );
            }
            if !a.artists.is_empty() {
                parts::section_head(ui, mobile().chip_artists);
                parts::grid2_prefetch(
                    ui,
                    "search-ar",
                    a.artists.len().min(9),
                    |ctx, i, sz| {
                        let (uri, _) = artist_face(&a.artists[i]);
                        if let Some(u) = uri {
                            nikgob_md3e::covers::prefetch(ctx, &u, sz);
                        }
                    },
                    |ui, i, r| {
                        let ar = &a.artists[i];
                        let (uri, name) = artist_face(ar);
                        if parts::grid_card(ui, r, Id::new(("search-artist", i)), uri.as_deref(), &name, "", Picture::Round).clicked() {
                            page.nav = Some(artist_route(ar));
                            interacted_result = true;
                        }
                    },
                );
            }
            if !a.playlists.is_empty() {
                parts::section_head(ui, mobile().chip_playlists);
                for (i, p) in a.playlists.iter().enumerate() {
                    match p {
                        SearchPlaylist::Library(c) => {
                            if parts::playlist_media_row(ui, Id::new(("search-pl", i)), c, &text::tracks(u64::from(c.track_count))).clicked() {
                                page.nav = Some(Route::Playlist(c.id));
                                interacted_result = true;
                            }
                        }
                        SearchPlaylist::Stream(c) => {
                            let owner = c.owner.clone().unwrap_or_default();
                            if parts::media_row(ui, Id::new(("search-pl", i)), None, &c.name, &owner, Picture::Square).clicked() {
                                page.nav = Some(Route::Stream(StreamPage::Playlist(c.remote.clone())));
                                interacted_result = true;
                            }
                        }
                    }
                }
            }
            if !offline && let Some(e) = &a.error {
                parts::error(ui, e);
            }
            ui.add_space(24.0 + frame.bottom_pad);
        });
        if (record_history || interacted_result)
            && let Some(next) = push_history(&state.prefs.search_history, q)
        {
            out.push(Command::SetPref(PrefPatch::SearchHistory(next)));
            self.history_pending = None;
        }
        page
    }

    /// Empty Search landing screen: recent searches (with tap-to-run, per-row
    /// remove, and Clear all) or an inviting MD3E prompt when history is empty.
    fn show_history(&mut self, ui: &mut Ui, frame: PageFrame, history: &[String], out: &mut Vec<Command>) -> Option<String> {
        let theme = Theme::get(ui.ctx());
        let s = theme.scheme;
        let m = mobile();
        if history.is_empty() {
            let (area, _) = ui.allocate_exact_size(vec2(ui.available_width(), 240.0), Sense::hover());
            let badge = Rect::from_center_size(pos2(area.center().x, area.top() + 86.0), vec2(76.0, 76.0));
            let cubics = MaterialShape::Cookie9Sided.polygon().cubics().to_vec();
            fill_shape(ui.painter(), &cubics, badge, 0.0, s.secondary_container);
            Icon::Search
                .widget(false, s.on_secondary_container, 32.0)
                .paint_at(ui, Rect::from_center_size(badge.center(), vec2(32.0, 32.0)));
            let g = text::centred(ui, m.search_empty_hint, TypeRole::BodyLarge.style(), s.on_surface_variant, area.width() - 64.0, 3);
            ui.painter().galley(pos2(area.center().x, badge.bottom() + 18.0), g, s.on_surface_variant);
            return None;
        }

        let mut picked: Option<String> = None;
        let mut remove_idx: Option<usize> = None;
        let mut clear_all = false;
        crate::scroll(ui, "phone-search-history", frame.reset).show(ui, |ui| {
            ui.add_space(4.0);
            let width = ui.available_width();
            let (head, _) = ui.allocate_exact_size(vec2(width, 40.0), Sense::hover());
            let hstyle = TypeRole::TitleSmall.emphasized();
            let cstyle = TypeRole::LabelLarge.emphasized();
            let clear_g = text::line(ui, m.clear_history, cstyle, s.primary, 120.0);
            let clear_w = (clear_g.size().x + 20.0).max(48.0);
            let clear_rect = Rect::from_min_size(pos2(head.right() - 16.0 - clear_w, head.center().y - 18.0), vec2(clear_w, 36.0));
            let clear_hit = Rect::from_center_size(clear_rect.center(), vec2(clear_w, 48.0));
            let clear_resp = ui.interact(clear_hit, Id::new("search-history-clear"), Sense::click());
            let clear_layer = anim::fraction(
                ui.ctx(),
                Id::new("search-history-clear-l"),
                if clear_resp.is_pointer_button_down_on() { 0.10 } else { 0.0 },
                theme.motion.fast_effects,
            );
            paint::state_layer(ui.painter(), clear_rect, Radii::all(18.0), s.primary, clear_layer);
            ui.painter().galley(
                pos2(clear_rect.center().x - clear_g.size().x * 0.5, clear_rect.center().y - clear_g.size().y * 0.5),
                clear_g,
                s.primary,
            );
            if clear_resp.clicked() {
                clear_all = true;
            }
            text::paint_line(
                ui,
                pos2(head.left() + 24.0, head.center().y - hstyle.line_height * 0.5),
                m.recent_searches,
                hstyle,
                s.primary,
                (clear_rect.left() - (head.left() + 24.0) - 8.0).max(48.0),
            );

            let n = history.len();
            const ITEM_H: f32 = 52.0;
            const ITEM_GAP: f32 = 3.0;
            for (i, item) in history.iter().enumerate() {
                let (slot, _) = ui.allocate_exact_size(vec2(width, ITEM_H + ITEM_GAP), Sense::hover());
                let card = Rect::from_min_size(pos2(slot.left() + 16.0, slot.top()), vec2((slot.width() - 32.0).max(64.0), ITEM_H));
                let radii = history_radii(i, n);
                let del_rect = Rect::from_min_size(pos2(card.right() - 48.0, card.center().y - 24.0), vec2(48.0, 48.0));
                let tap_rect = Rect::from_min_max(card.min, pos2(del_rect.left(), card.bottom()));
                let id = Id::new(("search-hist-row", i));
                let resp = ui.interact(tap_rect, id, Sense::click());
                paint::container(ui.painter(), card, radii, s.surface_container, Stroke::NONE);
                let layer = anim::fraction(
                    ui.ctx(),
                    id.with("l"),
                    if resp.is_pointer_button_down_on() { 0.10 } else { 0.0 },
                    theme.motion.fast_effects,
                );
                paint::state_layer(ui.painter(), card, radii, s.on_surface, layer);
                Icon::Search
                    .widget(false, s.on_surface_variant, 20.0)
                    .paint_at(ui, Rect::from_center_size(pos2(card.left() + 26.0, card.center().y), vec2(20.0, 20.0)));
                let style = TypeRole::BodyLarge.style();
                text::paint_line(
                    ui,
                    pos2(card.left() + 52.0, card.center().y - style.line_height * 0.5),
                    item.as_str(),
                    style,
                    s.on_surface,
                    (del_rect.left() - (card.left() + 52.0) - 4.0).max(24.0),
                );
                if crate::parts::put(ui, del_rect, IconButton::new(Icon::Close).size(Size::Xs).id_salt(("search-hist-del", i))).clicked() {
                    remove_idx = Some(i);
                } else if resp.clicked() {
                    picked = Some(item.clone());
                }
            }
            ui.add_space(24.0 + frame.bottom_pad);
        });
        if clear_all {
            out.push(Command::SetPref(PrefPatch::SearchHistory(Vec::new())));
        } else if let Some(idx) = remove_idx
            && let Some(next) = remove_history(history, idx)
        {
            out.push(Command::SetPref(PrefPatch::SearchHistory(next)));
        }
        picked
    }
}

/// A song's picture and its line under the title.
fn track_face(t: &SearchTrack) -> (Option<String>, String) {
    match t {
        SearchTrack::Library(r) => (r.cover.as_ref().map(|c| c.uri()), r.artist.clone()),
        SearchTrack::Stream(r) => (r.cover_url.clone(), r.artist.clone()),
    }
}

fn album_face(a: &SearchAlbum) -> (Option<String>, String, String) {
    match a {
        SearchAlbum::Library(r) => (r.cover.as_ref().map(|c| c.uri()), r.title.clone(), r.artist.clone()),
        SearchAlbum::Stream(c) => (c.cover_url.clone(), c.title.clone(), c.artist.clone()),
    }
}

fn artist_face(a: &SearchArtist) -> (Option<String>, String) {
    match a {
        SearchArtist::Library(c) => (c.image.as_ref().map(|i| i.uri()), c.name.clone()),
        SearchArtist::Stream(c) => (c.image_url.clone(), c.name.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn returning_to_the_sent_query_stops_debouncing() {
        let mut search = Search { query: " music ".into(), sent: "music".into(), edited: Some(0.0), ..Default::default() };
        let mut out = Vec::new();
        search.debounce(DEBOUNCE, false, &mut out);
        assert!(search.edited.is_none());
        search.edited = Some(1.0);
        search.debounce(1.0, true, &mut out);
        assert!(search.edited.is_none());
        assert!(out.is_empty());
    }

    #[test]
    fn the_library_answers_until_the_merged_answer_comes() {
        let mut v = SearchView { query: "radiohead".into(), ..Default::default() };
        assert_eq!(source(&v, "radiohead"), Source::Library);
        v.answer.query = "radiohead".into();
        assert_eq!(source(&v, "radiohead"), Source::Merged);
        assert_eq!(source(&v, "radio"), Source::Previous);
    }

    #[test]
    fn the_library_answer_is_marked_as_still_searching() {
        let v = SearchView { query: "x".into(), ..Default::default() };
        let a = library_answer(&v);
        assert!(a.searching);
        assert_eq!(a.query, "x");
        assert!(a.is_empty());
    }

    #[test]
    fn search_history_deduplicates_moves_to_front_and_caps() {
        let h = push_history(&[], "  Кино  ").unwrap();
        assert_eq!(h, vec!["Кино"]);
        assert_eq!(push_history(&h, "a"), None, "1-char queries skipped");
        assert_eq!(push_history(&h, "Кино"), None, "duplicate at front is a no-op");
        let h = push_history(&h, "Radiohead").unwrap();
        assert_eq!(h, vec!["Radiohead", "Кино"]);
        let h = push_history(&h, "кино").unwrap();
        assert_eq!(h, vec!["кино", "Radiohead"]);
        let removed = remove_history(&h, 1).unwrap();
        assert_eq!(removed, vec!["кино"]);
        // Capping at HISTORY_MAX.
        let mut big = Vec::new();
        for i in 0..25 {
            big = push_history(&big, &format!("query {i}")).unwrap();
        }
        assert_eq!(big.len(), HISTORY_MAX);
        assert_eq!(big[0], "query 24");
    }

    #[test]
    fn offline_search_stops_waiting_as_soon_as_local_results_arrive() {
        let mut v = SearchView { query: "radiohead".into(), searching: true, ..Default::default() };
        v.answer.searching = true;
        assert!(is_waiting(&v, Source::Library, "radiohead", "radiohead", false));
        assert!(!is_waiting(&v, Source::Library, "radiohead", "radiohead", true));
        assert!(is_waiting(&v, Source::Previous, "radiohead", "radiohead", true));
        assert!(is_waiting(&v, Source::Library, "radio", "radiohead", true));
    }
}
