//! Поиск, opened by the search bar of Главная or Библиотека over the page:
//! its own bar at the top with ← (it takes the keyboard as it opens), then
//! the one answer of the library and the services together: the best
//! match, the songs, the albums, the artists and the playlists. A song
//! plays the answer's songs from it. While the services are asked the
//! library's own hits stand as the answer (they come at once), and an
//! answer with nothing in it says so.

use egui::{Id, Rect, Sense, Stroke, Ui, UiBuilder, pos2, vec2};
use nikgob_core::i18n::{Locale, common_in, mobile_in};
use nikgob_md3e::components::paint::{self, Radii};
use nikgob_md3e::components::{Button, Card, IconButton, SearchBar, Size, Style, anim};
use nikgob_md3e::{Icon, Theme, TypeRole};
use nikgob_shapes::{MaterialShape, paint::fill_shape};
use nikgob_view::{
    Command, PrefPatch, QueueOrigin, Route, SearchAlbum, SearchAnswer, SearchArtist, SearchPlaylist, SearchSources,
    SearchTrack, SearchView, StreamPage, TopResult, ViewState,
};

use crate::parts::{self, PageOut, Picture};
use crate::rows::{self, Look};
use crate::{PageFrame, text};

/// The text rests this long before it is looked for.
const DEBOUNCE: f64 = 0.32;
/// Idle time after the last edit before automatically saving a completed query.
const HISTORY_IDLE: f64 = 1.6;
/// Maximum recent searches kept in preferences.
const HISTORY_MAX: usize = 15;

/// Keep pairing secrets local even when a paste is too damaged to decode.
/// Music links follow the desktop search bar in md3e/src/screens/shell.rs.
pub(crate) fn looks_like_open_url(raw: &str) -> bool {
    if nikgob_core::mesh_ticket::looks_like_mesh_ticket_or_pair_url(raw) {
        return true;
    }
    let clean = raw.trim_matches(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>'));
    let mut lower = clean.to_ascii_lowercase();
    // As on desktop, only recognize an open wrapper if its destination is
    // supported. Decode at most two layers and leave the actual paste intact.
    for _ in 0..2 {
        let Some((route, query)) = lower.strip_prefix("nikgob://").and_then(|s| s.split_once('?')) else {
            break;
        };
        if !matches!(route.trim_end_matches('/'), "open" | "") {
            break;
        }
        let Some(target) = open_link_target(query) else {
            return false;
        };
        lower = target;
    }

    let mut after_daemon = false;
    for word in lower.split_whitespace() {
        let token = word.trim_matches(['"', '\'', '<', '>', '(', ')']);
        if token.starts_with("nkm1") || token.starts_with("nkj1") || (after_daemon && token == "pair") {
            return true;
        }
        after_daemon = matches!(token.rsplit(['/', '\\']).next(), Some("nikgobd" | "nikgobd.exe"));
    }

    let has_space = lower.contains(char::is_whitespace);
    if let Some(rest) = lower.strip_prefix("nikgob://") {
        let route = rest.split(['/', '?', '#']).next().unwrap_or_default();
        return route == "pair" || (!has_space && matches!(
            route,
            "track" | "album" | "release" | "artist" | "playlist" | "tv" | "tv-pair" | "auth"
        ));
    }
    if let Some(uri) = lower.strip_prefix("spotify:") {
        return !has_space && !uri.starts_with("//");
    }
    let http = lower.strip_prefix("https://").or_else(|| lower.strip_prefix("http://"));
    let rest = http.unwrap_or_else(|| lower.strip_prefix("//").unwrap_or(&lower));
    let Some((authority, path)) = rest.split(['?', '#']).next().and_then(|s| s.split_once('/')) else {
        return false;
    };
    if authority.contains(['@', '\\']) {
        return false;
    }
    let host = match authority.split_once(':') {
        Some((host, port)) if port.parse::<u16>().is_ok_and(|n| n > 0) => host,
        Some(_) => return false,
        None => authority,
    };
    let path = path.trim_matches('/');
    let first = path.split('/').next().unwrap_or_default();
    if matches!(host, "music.nikgob.com" | "music-api.nikgob.com") && first == "pair" {
        return true;
    }
    if http.is_none() || has_space || path.is_empty() {
        return false;
    }
    match host {
        "open.spotify.com" | "play.spotify.com" | "music.youtube.com" | "youtu.be"
        | "deezer.com" | "www.deezer.com" | "soundcloud.com" | "www.soundcloud.com" | "m.soundcloud.com" => true,
        "youtube.com" | "www.youtube.com" | "m.youtube.com" => {
            matches!(first, "watch" | "playlist" | "channel" | "browse" | "shorts")
        }
        "music.nikgob.com" | "music-api.nikgob.com" => {
            matches!(path, "tv" | "pl")
                || (!matches!(first, "api" | "_app" | "static" | "assets")
                    && path.split('/').filter(|s| !s.is_empty()).count() == 2)
        }
        _ => false,
    }
}

fn open_link_target(query: &str) -> Option<String> {
    let value = query.split('#').next()?.split('&').find_map(|part| part.strip_prefix("url=").filter(|url| !url.is_empty()))?;
    let mut parts = value.split('%');
    let mut bytes = parts.next()?.as_bytes().to_vec();
    for part in parts {
        let (hex, rest) = part.split_at_checked(2)?;
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        bytes.push(u8::from_str_radix(hex, 16).ok()?);
        bytes.extend_from_slice(rest.as_bytes());
    }
    let mut target = String::from_utf8(bytes).ok()?;
    target.make_ascii_lowercase();
    Some(target)
}

fn keep_in_history(query: &str) -> bool {
    !query.contains("://") && !looks_like_open_url(query)
}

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
    /// Already asked the runtime for unified (`SearchSources::all()`) search
    /// and waiting for `state.search.sources` to catch up.
    sources_sent: bool,
}

/// Inserts `query` at the front of `current` (case-insensitive dedup, capped at
/// [`HISTORY_MAX`]). Returns `Some(next)` only when the list changes.
pub fn push_history(current: &[String], query: &str) -> Option<Vec<String>> {
    let q = query.trim();
    if q.chars().count() < 2 || !keep_in_history(q) {
        return None;
    }
    let ql = q.to_lowercase();
    if current.first().is_some_and(|first| first == q) {
        return None;
    }
    let mut next: Vec<String> = Vec::with_capacity((current.len() + 1).min(HISTORY_MAX));
    next.push(q.to_owned());
    for item in current {
        if item.trim().to_lowercase() != ql && keep_in_history(item) {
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
    next.retain(|item| keep_in_history(item));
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

fn open_link_card(ui: &mut Ui, loc: Locale) -> bool {
    let label = match loc {
        Locale::Ru => "Открыть ссылку",
        Locale::En => "Open link",
    };
    let s = Theme::get(ui.ctx()).scheme;
    let area = ui.available_rect_before_wrap().shrink2(vec2(16.0, 0.0));
    let mut row = ui.new_child(UiBuilder::new().max_rect(area));
    Card::filled()
        .id_salt("phone-search-open-link")
        .clickable(true)
        .label(label)
        .min_height(56.0)
        .show(&mut row, |ui| {
            let (line, _) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::hover());
            Icon::Link.widget(false, s.primary, 24.0).paint_at(ui, Rect::from_min_size(line.min, vec2(24.0, 24.0)));
            let style = TypeRole::TitleMedium.emphasized();
            let at = pos2(line.left() + 36.0, line.center().y - style.line_height * 0.5);
            text::paint_line(ui, at, label, style, s.on_surface, line.width() - 36.0);
        })
        .response
        .clicked()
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

    /// Returns true for links, which need an explicit open action even after idle.
    fn debounce(&mut self, now: f64, submitted: bool, out: &mut Vec<Command>) -> bool {
        let q = self.query.trim();
        if looks_like_open_url(q) {
            self.edited = None;
            self.history_pending = None;
            return true;
        }
        if submitted || self.edited.is_some_and(|t| now - t >= DEBOUNCE) {
            self.edited = None;
            if q != self.sent {
                q.clone_into(&mut self.sent);
                if !q.is_empty() {
                    out.push(Command::Search(q.to_owned()));
                }
            }
        }
        false
    }

    fn open_link(&mut self, bar: &egui::Response, out: &mut Vec<Command>) {
        out.push(Command::OpenUrl(self.query.trim().to_owned()));
        self.query.clear();
        self.sent.clear();
        self.edited = None;
        self.history_pending = None;
        bar.surrender_focus();
        bar.ctx.request_repaint();
    }

    fn ensure_sources(&mut self, state: &ViewState, out: &mut Vec<Command>) {
        let wanted = SearchSources::all();
        if state.search.sources == wanted {
            self.sources_sent = false;
        } else if !self.sources_sent {
            self.sources_sent = true;
            out.push(Command::SetSearchSources(wanted));
        }
    }

    pub fn show(&mut self, ui: &mut Ui, frame: PageFrame, state: &ViewState, out: &mut Vec<Command>) -> PageOut {
        let mut page = PageOut::default();
        self.ensure_sources(state, out);
        let ctx = ui.ctx().clone();
        let now = anim::now(&ctx);
        let loc = state.prefs.resolved_locale();
        let m = mobile_in(loc);
        let rect = frame.rect;
        let show_back = !state.prefs.mobile_search_in_bar;
        let bar = Rect::from_min_size(pos2(rect.left() + 16.0, rect.top() + frame.top + 8.0), vec2(rect.width() - 32.0, 56.0));
        let mut bui = ui.new_child(UiBuilder::new().max_rect(bar).id_salt("phone-search-bar"));
        let o = SearchBar::new("phone-search")
            .placeholder(common_in(loc).search)
            .back(show_back)
            .shortcut(false)
            .width(bar.width())
            .show(&mut bui, &mut self.query);
        crate::fonts::ensure_cjk_for_text(&ctx, &self.query);
        if o.back_clicked {
            page.back = true;
        }
        if std::mem::take(&mut self.focus) {
            o.response.request_focus();
        }
        let body = Rect::from_min_max(pos2(rect.left(), bar.bottom() + 8.0), rect.max);
        let mut cui = ui.new_child(UiBuilder::new().max_rect(body).id_salt("phone-search-body"));
        cui.set_clip_rect(body.intersect(ui.clip_rect()));
        let changed = o.response.changed() || o.cleared;
        if changed {
            self.edited = Some(now);
        }
        if self.debounce(now, o.submitted, out) {
            if o.submitted || open_link_card(&mut cui, loc) {
                self.open_link(&o.response, out);
            }
            return page;
        }
        let q = self.query.trim();
        if changed {
            self.history_pending = (q.chars().count() >= 2 && !q.contains("://")).then(|| (q.to_owned(), now));
        }
        let mut record_history = false;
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

        if q.is_empty() {
            if let Some(picked) = self.show_history(&mut cui, frame, &state.prefs.search_history, loc, out) {
                self.query = picked;
                self.sent.clear();
                self.history_pending = None;
                if self.debounce(now, true, out) {
                    self.open_link(&o.response, out);
                    return page;
                }
                o.response.surrender_focus();
                if let Some(next) = push_history(&state.prefs.search_history, &self.query) {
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
        let offline = state.network_offline || state.prefs.offline_mode;
        let waiting = is_waiting(view, from, &self.sent, q, offline);
        let a = self.early.as_ref().map_or(&view.answer, |(_, early)| early);
        let mut interacted_result = false;
        let mut offline_action = None;
        let allow_web_prefetch = state.prefs.allow_bg_enrichment();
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
                    if !offline && let Some(note) = &a.note {
                        paint_note(ui, note);
                    }
                } else if offline {
                    offline_action = offline_empty_state(ui, loc, state.prefs.offline_mode, state.network_offline);
                    ui.add_space(24.0 + frame.bottom_pad);
                } else if let Some(note) = &a.note {
                    paint_note(ui, note);
                } else {
                    parts::nothing(ui, loc);
                }
                return;
            }
            if offline {
                offline_results_banner(ui, loc, state.prefs.offline_mode);
            }
            let picks = || a.tracks.iter().map(SearchTrack::pick).collect();
            if let Some(top) = &a.top {
                parts::section_head(ui, m.section_top_result);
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
                parts::section_head(ui, m.chip_tracks);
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
                        if crate::detail::stream_track_row(
                            ui,
                            r,
                            Id::new(("search-stream", i)),
                            t,
                            false,
                            i,
                            None,
                            state,
                            || Command::PlaySearch { tracks: picks(), start: i, context: QueueOrigin::Search { service: None } },
                            out,
                            &mut page,
                        ) {
                            interacted_result = true;
                        }
                    }
                });
                rows::prefetch_covers(ui, area, rows::ROW_H, a.tracks.len(), |i| match &a.tracks[i] {
                    SearchTrack::Library(t) => t
                        .cover
                        .as_ref()
                        .filter(|c| allow_web_prefetch || c.web_url().is_none())
                        .map(|c| c.uri()),
                    SearchTrack::Stream(t) => allow_web_prefetch.then(|| t.cover_url.clone()).flatten(),
                });
            }
            if !a.albums.is_empty() {
                parts::section_head(ui, m.chip_albums);
                parts::grid2_prefetch(
                    ui,
                    "search-al",
                    a.albums.len().min(9),
                    |ctx, i, sz| {
                        let (uri, _, _) = album_face(&a.albums[i]);
                        if let Some(u) = uri
                            && (allow_web_prefetch || (!u.starts_with("https://") && !u.starts_with("http://")))
                        {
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
                parts::section_head(ui, m.chip_artists);
                parts::grid2_prefetch(
                    ui,
                    "search-ar",
                    a.artists.len().min(9),
                    |ctx, i, sz| {
                        let (uri, _) = artist_face(&a.artists[i]);
                        if let Some(u) = uri
                            && (allow_web_prefetch || (!u.starts_with("https://") && !u.starts_with("http://")))
                        {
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
                parts::section_head(ui, m.chip_playlists);
                for (i, p) in a.playlists.iter().enumerate() {
                    match p {
                        SearchPlaylist::Library(c) => {
                            if parts::playlist_media_row(ui, Id::new(("search-pl", i)), c, &text::tracks_in(loc, u64::from(c.track_count))).clicked() {
                                page.nav = Some(Route::Playlist(c.id));
                                interacted_result = true;
                            }
                        }
                        SearchPlaylist::Stream(c) => {
                            let owner = c.owner.clone().unwrap_or_default();
                            if parts::media_row(ui, Id::new(("search-pl", i)), c.cover_url.as_deref(), &c.name, &owner, Picture::Square).clicked() {
                                page.nav = Some(Route::Stream(StreamPage::Playlist(c.remote.clone())));
                                interacted_result = true;
                            }
                        }
                    }
                }
            }
            if !offline && let Some(note) = &a.note {
                paint_note(ui, note);
            }
            if !offline && let Some(e) = &a.error {
                parts::error(ui, e);
            }
            ui.add_space(24.0 + frame.bottom_pad);
        });
        if let Some(act) = offline_action {
            self.early = None;
            q.clone_into(&mut self.sent);
            if act == OfflineAction::GoOnline {
                out.push(Command::SetPref(PrefPatch::OfflineMode(false)));
            }
            out.push(Command::Search(q.to_owned()));
        }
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
    fn show_history(&mut self, ui: &mut Ui, frame: PageFrame, history: &[String], loc: Locale, out: &mut Vec<Command>) -> Option<String> {
        let theme = Theme::get(ui.ctx());
        let s = theme.scheme;
        let m = mobile_in(loc);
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OfflineAction {
    Retry,
    GoOnline,
}

fn offline_empty_copy(loc: Locale, offline_mode: bool) -> &'static str {
    match (loc, offline_mode) {
        (Locale::Ru, true) => "Включён автономный режим.\nПоиск только по библиотеке.",
        (Locale::Ru, false) => "Нет подключения к сети.\nПоиск только по библиотеке.",
        (Locale::En, true) => "Offline mode is on.\nOnly your library was searched.",
        (Locale::En, false) => "No connection.\nOnly your library was searched.",
    }
}

fn offline_banner_copy(loc: Locale, offline_mode: bool) -> &'static str {
    match (loc, offline_mode) {
        (Locale::Ru, true) => "Офлайн · только библиотека",
        (Locale::Ru, false) => "Нет сети · только библиотека",
        (Locale::En, true) => "Offline · library only",
        (Locale::En, false) => "No connection · library only",
    }
}

fn offline_empty_state(ui: &mut Ui, loc: Locale, offline_mode: bool, network_offline: bool) -> Option<OfflineAction> {
    let s = Theme::get(ui.ctx()).scheme;
    let width = ui.available_width();
    let max_w = (width - 48.0).max(64.0);
    let title_g = text::centred(ui, mobile_in(loc).nothing_found, TypeRole::TitleMedium.emphasized(), s.on_surface, max_w, 2);
    let body_g = text::centred(ui, offline_empty_copy(loc, offline_mode), TypeRole::BodyMedium.style(), s.on_surface_variant, max_w, 4);
    let top_h = 28.0 + 64.0 + 16.0 + title_g.size().y + 6.0 + body_g.size().y + 18.0;
    let (area, _) = ui.allocate_exact_size(vec2(width, top_h), Sense::hover());
    let badge = Rect::from_center_size(pos2(area.center().x, area.top() + 28.0 + 32.0), vec2(64.0, 64.0));
    let cubics = MaterialShape::Cookie9Sided.polygon().cubics().to_vec();
    fill_shape(ui.painter(), &cubics, badge, 0.0, s.secondary_container);
    Icon::Search
        .widget(false, s.on_secondary_container, 28.0)
        .paint_at(ui, Rect::from_center_size(badge.center(), vec2(28.0, 28.0)));
    let title_y = badge.bottom() + 16.0;
    ui.painter().galley(pos2(area.center().x, title_y), title_g.clone(), s.on_surface);
    ui.painter().galley(pos2(area.center().x, title_y + title_g.size().y + 6.0), body_g, s.on_surface_variant);

    let mut action = None;
    ui.vertical_centered(|ui| {
        if ui
            .add(
                Button::new(common_in(loc).retry)
                    .icon(Icon::Refresh)
                    .style(Style::Tonal)
                    .size(Size::S)
                    .id_salt("phone-search-offline-retry"),
            )
            .clicked()
        {
            action = Some(OfflineAction::Retry);
        }
        if offline_mode && !network_offline {
            ui.add_space(8.0);
            let go_online = match loc {
                Locale::Ru => "Выйти из автономного режима",
                Locale::En => "Go online",
            };
            if ui
                .add(Button::new(go_online).style(Style::Text).size(Size::S).id_salt("phone-search-go-online"))
                .clicked()
            {
                action = Some(OfflineAction::GoOnline);
            }
        }
    });
    action
}

fn offline_results_banner(ui: &mut Ui, loc: Locale, offline_mode: bool) {
    const ICON: f32 = 18.0;
    const GAP: f32 = 8.0;
    let s = Theme::get(ui.ctx()).scheme;
    ui.add_space(4.0);
    let width = ui.available_width();
    let ink = s.on_secondary_container;
    let max_w = (width - 2.0 * (16.0 + 14.0) - ICON - GAP).max(1.0);
    let style = TypeRole::LabelLarge.style();
    let label = text::centred(ui, offline_banner_copy(loc, offline_mode), style, ink, max_w, 2);
    let height = (label.size().y + 16.0).max(36.0);
    let (slot, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    let pill = slot.shrink2(vec2(16.0, 0.0));
    paint::container(ui.painter(), pill, Radii::all(18.0), s.secondary_container, Stroke::NONE);
    let icon_center = pill.center() - vec2((GAP + label.size().x) * 0.5, 0.0);
    let icon = Rect::from_center_size(icon_center, vec2(ICON, ICON));
    Icon::LibraryMusic.widget(false, ink, ICON).paint_at(ui, icon);
    let shift = nikgob_md3e::typography::para_shift(ui.ctx(), &style.text_format(ink));
    let at = pill.center() + vec2((ICON + GAP) * 0.5, shift - label.size().y * 0.5);
    ui.painter().galley(at, label, ink);
    ui.add_space(6.0);
}

fn paint_note(ui: &mut Ui, note: &str) {
    let s = Theme::get(ui.ctx()).scheme;
    let width = ui.available_width();
    let g = text::centred(ui, note, TypeRole::BodySmall.style(), s.on_surface_variant, (width - 48.0).max(64.0), 3);
    let (r, _) = ui.allocate_exact_size(vec2(width, g.size().y + 16.0), Sense::hover());
    ui.painter().galley(pos2(r.center().x, r.top() + 8.0), g, s.on_surface_variant);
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
    use crate::pair::fixtures::{invite_ticket, join_ticket};
    use egui::{Event, Key, Modifiers, PointerButton, Pos2};
    use nikgob_core::mesh_ticket;
    use nikgob_view::LangPref;

    #[test]
    fn music_links_match_desktop_search() {
        for link in [
            "nikgob://track/123",
            "nikgob://tv-pair?code=482917",
            "nikgob://open?url=https%3A%2F%2Fyoutu.be%2Fabc",
            "nikgob://open?url=nikgob%3A%2F%2Fopen%3Furl%3Dhttps%253A%252F%252Fyoutu.be%252Fabc",
            "nikgob://?url=spotify%3Aalbum%3Aabc",
            "spotify:track:4cOdK2wGLETKBW3PvgPWqT",
            "  \"HTTPS://OPEN.SPOTIFY.COM:443/track/abc\"  ",
            "http://play.spotify.com/album/abc",
            "https://music.youtube.com/watch?v=abc",
            "https://m.youtube.com/watch?v=abc",
            "https://www.youtube.com/playlist?list=PL123",
            "https://youtube.com/channel/UC123",
            "https://youtube.com/browse/MPREb_123",
            "https://youtube.com/shorts/abc",
            "<http://youtu.be/abc>",
            "https://deezer.com/track/123",
            "https://www.deezer.com/en/album/123",
            "https://soundcloud.com/artist/song",
            "https://m.soundcloud.com/artist/song",
            "https://www.soundcloud.com/artist/sets/album",
            "https://music.nikgob.com/t/BB10fQ7S",
            "https://music.nikgob.com/a/TGMg25eJ",
            "https://music-api.nikgob.com/p/pl123456",
            "https://music.nikgob.com/artist/title",
            "https://music.nikgob.com/tv?code=482917",
            "https://music.nikgob.com/pl#abc",
        ] {
            assert!(looks_like_open_url(link), "{link}");
            assert_eq!(push_history(&[], link), None);
        }
        for query in [
            "", "кино группа крови", "spotify", "spotify: my mix", "nikgobd pair-code",
            "https://example.com/music", "https://youtube.com/", "https://youtube.com/results?search_query=kino",
            "https://open.spotify.com?next=/track/abc", "https://music.nikgob.com/api/card",
            "https://music.nikgob.com/static/logo", "https://music.nikgob.com/one/two/three",
            "https://music.nikgob.com:443@evil.example/pair#nkm1broken",
            "https://music.nikgob.com\\@evil.example/pair#nkm1broken",
            "https://music.nikgob.com:evil.example/pair#nkm1broken",
            "nikgob://pair.evil.example#nkm1broken", "nikgob://user:pass@track/123",
            "nikgob://open?url=https%3A%2F%2Fuser%40open.spotify.com%2Ftrack%2F123",
            "nikgob://open?url=https%3A%2F%2Fevil.example%2Ftrack%2F123",
            "nikgob://open?url=https%3A%2F%2Fyoutu.be%2Fabc%zz",
            "spotify://example.org", "https://open.spotify.com:0/track/abc",
            "https://music.nikgob.com?x=/pair#nkm1broken", "music.nikgob.com/pairing",
        ] {
            assert!(!looks_like_open_url(query), "{query}");
        }
    }

    #[test]
    fn mesh_pastes_never_reach_search_or_history() {
        let mut inputs = Vec::new();
        for ticket in [invite_ticket(), join_ticket()] {
            assert_eq!(mesh_ticket::extract_ticket(&ticket).as_deref(), Some(ticket.as_str()));
            inputs.extend([
                mesh_ticket::linux_command(&ticket),
                mesh_ticket::pair_url(&ticket),
                mesh_ticket::pair_deep_link(&ticket),
                format!("Invitation received\n<{ticket}>"),
                format!("music.nikgob.com/pair#{ticket}"),
                ticket,
            ]);
        }
        inputs.extend([
            "nkm1!".to_owned(),
            "  'NKJ1invalid-0'  ".to_owned(),
            "nikgobd  pair broken".to_owned(),
            "/usr/local/bin/nikgobd PAIR\n<damaged>".to_owned(),
            "MUSIC.NIKGOB.COM/pair?t=damaged".to_owned(),
            "//music.nikgob.com/pair#broken".to_owned(),
        ]);
        for query in inputs {
            assert!(looks_like_open_url(&query));
            assert_eq!(push_history(&[], &query), None);
            let mut search = Search { query, edited: Some(0.0), ..Default::default() };
            let mut out = Vec::new();
            search.debounce(HISTORY_IDLE, false, &mut out);
            search.debounce(HISTORY_IDLE, true, &mut out);
            assert!(out.is_empty());
        }
    }

    struct SearchUi {
        ctx: egui::Context,
        state: ViewState,
        search: Search,
        time: f64,
        out: Vec<Command>,
    }

    impl SearchUi {
        fn new(language: LangPref) -> Self {
            let ctx = egui::Context::default();
            let mut fonts = egui::FontDefinitions::default();
            nikgob_md3e::typography::install_fonts(&mut fonts);
            ctx.set_fonts(fonts);
            nikgob_md3e::icons::install(&ctx);
            Theme::default().install(&ctx);
            nikgob_md3e::set_phone(&ctx, true);
            let mut state = ViewState::default();
            state.prefs.language = language;
            state.search.sources = SearchSources::all();
            let search = Search { focus: true, ..Default::default() };
            Self { ctx, state, search, time: 0.0, out: vec![] }
        }

        fn step(&mut self, events: Vec<Event>) -> Vec<egui::epaint::ClippedShape> {
            self.time += 0.1;
            let rect = Rect::from_min_size(Pos2::ZERO, vec2(320.0, 720.0));
            let frame = PageFrame { rect, top: 0.0, bottom_pad: 0.0, reset: false };
            let input = egui::RawInput { screen_rect: Some(rect), time: Some(self.time), events, ..Default::default() };
            let mut done = self.ctx.run_ui(input, |root| {
                egui::CentralPanel::default().frame(egui::Frame::NONE).show(root, |ui| {
                    self.search.show(ui, frame, &self.state, &mut self.out);
                });
            });
            done.textures_delta.clear();
            done.shapes
        }

        fn tap(&mut self, label: &str) {
            let shapes = self.step(vec![]);
            let mut labels = shapes.iter().filter_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == label => Some(t),
                _ => None,
            });
            let text = labels.next().expect("visible action");
            assert!(labels.next().is_none() && !text.galley.elided);
            let bounds = text.galley.rect.translate(text.pos.to_vec2());
            assert!(bounds.left() >= 16.0 && bounds.right() <= 304.0 && bounds.top() >= 72.0);
            let pos = bounds.center();
            self.step(vec![Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                self.step(vec![Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE }]);
            }
        }

        fn expect_opened(&mut self, raw: &str) {
            assert!(self.search.query.is_empty() && self.search.sent.is_empty());
            assert!(self.search.edited.is_none() && self.search.history_pending.is_none());
            assert!(!self.ctx.memory(|m| m.has_focus(Id::new("phone-search").with("edit"))));
            self.time += HISTORY_IDLE;
            self.step(vec![]);
            assert_eq!(self.out, [Command::OpenUrl(raw.trim().to_owned())]);
        }
    }

    #[test]
    fn enter_opens_music_and_mesh_only_once_even_after_idle() {
        for raw in ["https://open.spotify.com/track/AbC", "spotify:album:AbC", &invite_ticket(), &join_ticket()] {
            let mut phone = SearchUi::new(LangPref::En);
            phone.search.sent = "previous".into();
            phone.step(vec![]);
            phone.step(vec![Event::Paste(format!("  {raw}  "))]);
            phone.time += HISTORY_IDLE;
            phone.step(vec![]);
            assert!(phone.out.is_empty() && phone.search.history_pending.is_none());
            phone.step(vec![Event::Key {
                key: Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE,
            }]);
            phone.expect_opened(raw);
        }
    }

    #[test]
    fn one_link_card_opens_from_either_locale() {
        for (language, label, raw) in [
            (LangPref::Ru, "Открыть ссылку", mesh_ticket::pair_url(&invite_ticket())),
            (LangPref::En, "Open link", "https://youtu.be/AbC".to_owned()),
        ] {
            let mut phone = SearchUi::new(language);
            phone.step(vec![]);
            phone.step(vec![Event::Paste(format!(" {raw} "))]);
            phone.tap(label);
            phone.expect_opened(&raw);
        }
    }

    #[test]
    fn old_history_links_open_without_searching_or_resaving() {
        for raw in ["spotify:track:AbC", "nkj1broken!"] {
            let mut phone = SearchUi::new(LangPref::En);
            phone.state.prefs.search_history = vec![raw.into()];
            phone.step(vec![]);
            phone.tap(raw);
            phone.expect_opened(raw);
        }
    }

    #[test]
    fn plain_text_still_searches_then_saves_after_idle() {
        let mut phone = SearchUi::new(LangPref::Ru);
        phone.step(vec![]);
        phone.step(vec![Event::Text("  Кино  ".into())]);
        assert!(phone.out.is_empty());
        phone.time += DEBOUNCE;
        phone.step(vec![]);
        assert_eq!(phone.out, [Command::Search("Кино".into())]);
        phone.time += HISTORY_IDLE;
        phone.step(vec![]);
        assert_eq!(phone.out, [Command::Search("Кино".into()), Command::SetPref(PrefPatch::SearchHistory(vec!["Кино".into()]))]);
    }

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

    #[test]
    fn ensure_sources_enables_mixed_search_once_and_recovers_if_reset() {
        let mut search = Search::default();
        let mut state = ViewState::default();
        assert!(!state.search.sources.mixed, "default SearchSources starts unmixed");

        let mut out = Vec::new();
        search.ensure_sources(&state, &mut out);
        assert_eq!(out, vec![Command::SetSearchSources(SearchSources::all())]);

        // Second frame while runtime has not applied it yet: no duplicate command.
        out.clear();
        search.ensure_sources(&state, &mut out);
        assert!(out.is_empty());

        // Runtime catches up: steady state emits nothing.
        state.search.sources = SearchSources::all();
        search.ensure_sources(&state, &mut out);
        assert!(out.is_empty());

        // If sources are ever changed away from all(), mobile re-enables mixed search.
        state.search.sources = SearchSources::default();
        search.ensure_sources(&state, &mut out);
        assert_eq!(out, vec![Command::SetSearchSources(SearchSources::all())]);
    }

    #[test]
    fn offline_copy_fits_a_360_dp_phone() {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        nikgob_md3e::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        nikgob_md3e::icons::install(&ctx);
        Theme::new(nikgob_md3e::ColorScheme::baseline(false), false).install(&ctx);
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(360.0, 800.0));
        for loc in [Locale::Ru, Locale::En] {
            for mode in [true, false] {
                let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |root| {
                    egui::CentralPanel::default().frame(egui::Frame::NONE).show(root, |ui| {
                        offline_results_banner(ui, loc, mode);
                        let _ = offline_empty_state(ui, loc, mode, !mode);
                    });
                });
                frame.textures_delta.clear();
                for (copy, rows) in [(offline_banner_copy(loc, mode), 1), (offline_empty_copy(loc, mode), 2)] {
                    let text = frame.shapes.iter().find_map(|s| match &s.shape {
                        egui::Shape::Text(t) if t.galley.text() == copy => Some(t),
                        _ => None,
                    }).expect("offline message");
                    assert!(!text.galley.elided, "{copy}");
                    assert_eq!(text.galley.rows.len(), rows, "{copy}");
                    let bounds = text.galley.rect.translate(text.pos.to_vec2());
                    assert!(bounds.left() >= 24.0 && bounds.right() <= screen.right() - 24.0, "{bounds:?}");
                }
            }
        }
    }

    #[test]
    fn offline_empty_search_explains_local_only_and_retries() {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        nikgob_md3e::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        nikgob_md3e::icons::install(&ctx);
        Theme::default().install(&ctx);

        let mut search = Search::default();
        search.query = "boards of canada".into();
        search.sent = "boards of canada".into();
        let mut state = ViewState::default();
        state.prefs.language = nikgob_view::LangPref::En;
        state.network_offline = true;
        state.search.sources = SearchSources::all();
        state.search.query = "boards of canada".into();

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
                        search.show(ui, frame, &state, &mut out);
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
        assert!(texts.iter().any(|x| x == "No connection.\nOnly your library was searched."), "{texts:?}");
        let retry_pos = shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(txt) if txt.galley.text() == "Retry" => {
                    Some(txt.galley.rect.translate(txt.pos.to_vec2()).center())
                }
                _ => None,
            })
            .expect("Retry button in offline empty search");

        let click = |pos: egui::Pos2, pressed: bool| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        step(vec![egui::Event::PointerMoved(retry_pos)]);
        step(vec![click(retry_pos, true)]);
        step(vec![click(retry_pos, false)]);
        assert!(
            out.contains(&Command::Search("boards of canada".into())),
            "Retry button should re-run search: {out:?}"
        );
    }

    #[test]
    fn offline_search_with_local_hits_shows_local_only_banner() {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        nikgob_md3e::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        nikgob_md3e::icons::install(&ctx);
        Theme::default().install(&ctx);

        let mut search = Search::default();
        search.query = "kino".into();
        search.sent = "kino".into();
        let mut state = ViewState::default();
        state.prefs.language = nikgob_view::LangPref::Ru;
        state.prefs.offline_mode = true;
        state.search.sources = SearchSources::all();
        state.search.query = "kino".into();
        state.search.tracks.push(nikgob_view::TrackRow {
            id: nikgob_view::TrackId::new(),
            title: "Группа крови".into(),
            artist: "Кино".into(),
            album: None,
            release_id: None,
            artists: Default::default(),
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
        });

        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(360.0, 852.0));
        let frame = PageFrame { rect: screen, top: 0.0, bottom_pad: 0.0, reset: false };
        let mut out = Vec::new();
        let mut done = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), time: Some(0.1), ..Default::default() },
            |root| {
                egui::CentralPanel::default().frame(egui::Frame::NONE).show(root, |ui| {
                    search.show(ui, frame, &state, &mut out);
                });
            },
        );
        done.textures_delta.clear();
        let banner = done.shapes.iter().find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.text() == "Офлайн · только библиотека" => Some(t),
            _ => None,
        }).expect("local-only banner");
        assert!(!banner.galley.elided);
        assert_eq!(banner.galley.rows.len(), 1);
        assert!(banner.pos.x + banner.galley.rect.right() <= screen.right() - 29.0);
    }
}
