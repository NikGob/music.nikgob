//! The phone app's interface: one column under the thumb, the three
//! destinations in the navigation bar (Главная, Библиотека, Настройки),
//! each with a stack of its own, and Поиск one tap away in the search bar
//! at the top of Главная and Библиотека (Metrolist's); our Главная as the
//! desktop draws it, laid out for the phone's width. The bar leaves on the
//! album, playlist and artist pages, where the mini player stands at the
//! bottom instead. The same code runs in the PC's
//! phone-size window (`nikgob-phone`) and, later, inside the Android shell:
//! the host hands it a [`MobileEnv`] (the system's insets, its back
//! gesture, the levels of what plays) and the runtime's state, and sends
//! the commands it returns. Nothing reacts to hover; whatever a pointer
//! could reach is reached by a tap, a long press or a swipe.

#![forbid(unsafe_code)]

#[cfg(feature = "host")]
pub mod app;
pub mod bridge;
mod detail;
pub mod fonts;
mod gesture;
mod home;
#[cfg(feature = "host")]
pub mod host;
mod library;
mod menu;
mod nav;
mod output;
mod parts;
mod player;
mod queue;
mod rows;
mod search;
mod settings;
mod text;
#[cfg(feature = "host")]
pub mod web_images;
mod worlds;

use egui::{Context, Pos2, Rect, Ui, UiBuilder, pos2, vec2};
use nikgob_md3e::components::{NavBar, NavBarItem, anim};
use nikgob_md3e::screens::phone::{self, PhonePages};
use nikgob_md3e::{Icon, Theme};
use nikgob_view::{Command, LIKED_PLAYLIST, LibraryTab, Route, Status, TrackRow, ViewState};

pub use nav::Tab;
use nav::{Nav, Opened};
use parts::PageOut;

/// The parts of the screen the system draws over, in dp: the status bar
/// (and a camera's cut-out) at the top, the gesture area at the bottom, and
/// the on-screen keyboard while it is up.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SafeInsets {
    pub top: f32,
    pub bottom: f32,
    pub ime_bottom: f32,
}

/// What the interface asks the mobile OS shell to mirror after drawing a frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameOut {
    /// True only when the system back button/gesture was pressed at the root
    /// Главная page with every sheet and player closed (Android should move
    /// the task to the background rather than terminating playback).
    pub back_unhandled: bool,
    /// True while a back gesture can close an overlay, pop a page or return to
    /// Главная (used by Android 14+ predictive back).
    pub can_go_back: bool,
    /// True while an editable field has focus and the soft keyboard should show.
    pub wants_keyboard: bool,
    /// True while the active surface is light (status & nav bar icons should be dark).
    pub light_status_bar: bool,
    /// True while the full player is showing synced lyrics during active playback.
    pub keep_screen_on: bool,
}

/// What the host tells the interface each frame.
#[derive(Clone, Debug, Default)]
pub struct MobileEnv {
    pub insets: SafeInsets,
    /// The system's back: Android's back gesture; Esc or the mouse's back
    /// button on the PC.
    pub back_pressed: bool,
    /// The bass level of what plays (0..1).
    pub bass: f32,
    /// The spectrum bands of what plays (0..1 each), low to high.
    pub bands: Vec<f32>,
    /// The system asks for less motion.
    pub reduced_motion: bool,
}

/// Where a page is drawn: its rect (the whole width, from the top of the
/// screen), the status bar's height over it, and whether its scroll goes
/// back to the top (its destination tapped again).
#[derive(Clone, Copy, Debug)]
pub(crate) struct PageFrame {
    pub rect: Rect,
    pub top: f32,
    pub reset: bool,
}

/// A vertical list that a finger (or a mouse on the PC) drags, with no
/// scroll bar: a phone shows none.
pub(crate) fn scroll(id: impl std::hash::Hash + std::fmt::Debug, reset: bool) -> egui::ScrollArea {
    use egui::containers::scroll_area::{ScrollBarVisibility, ScrollSource};
    let mut area = egui::ScrollArea::vertical()
        .id_salt(id)
        .auto_shrink([false, false])
        .scroll_source(ScrollSource::ALL)
        .scroll_bar_visibility(ScrollBarVisibility::AlwaysHidden);
    if reset {
        area = area.vertical_scroll_offset(0.0);
    }
    area
}

/// The navigation bar's height above the gesture area.
pub const NAV_H: f32 = nikgob_md3e::components::nav_bar::HEIGHT;

/// The room the navigation bar keeps at the bottom of the page on screen:
/// its whole height while it is shown, only the gesture inset while it is
/// not (the album, playlist and artist pages hide it, and the mini player
/// stands on what is left, 7 dp above the inset). One value, so the
/// page's bottom, the sheets and the player's open and close geometry
/// never disagree.
pub(crate) fn bar_room(inset: f32, shown: f32) -> f32 {
    NAV_H * shown + inset
}

/// The phone's interface and what it keeps between frames.
pub struct MobileUi {
    shell: PhonePages,
    nav: Nav,
    started: bool,
    /// The destination tapped again: its first page scrolls to the top.
    reset_scroll: bool,
    library: library::Library,
    search: search::Search,
    player: player::Player,
    queue: queue::QueueSheet,
    menu: menu::TrackMenu,
    output: output::OutputSheet,
    settings: settings::Settings,
    worlds: worlds::Worlds,
    /// Поиск over a destination: which one, and how deep its stack was
    /// when it opened (pages opened from it stack over it, and back comes
    /// to it again).
    searching: Option<(Tab, usize)>,
}

impl Default for MobileUi {
    fn default() -> Self {
        Self::new()
    }
}

impl MobileUi {
    pub fn new() -> Self {
        Self {
            shell: PhonePages::new(),
            nav: Nav::default(),
            started: false,
            reset_scroll: false,
            library: library::Library::default(),
            search: search::Search::default(),
            player: player::Player::default(),
            queue: queue::QueueSheet::default(),
            menu: menu::TrackMenu::default(),
            output: output::OutputSheet::default(),
            settings: settings::Settings::default(),
            worlds: worlds::Worlds::default(),
            searching: None,
        }
    }

    /// The destination shown.
    pub fn tab(&self) -> Tab {
        self.nav.tab()
    }

    /// Поиск is the page on screen.
    fn search_shown(&self) -> bool {
        self.searching.is_some_and(|(t, d)| t == self.nav.tab() && d == self.nav.depth())
    }

    /// Opens Поиск over the page on screen, with the keyboard.
    fn open_search(&mut self, now: f64) {
        if !self.search_shown() {
            self.searching = Some((self.nav.tab(), self.nav.depth()));
            self.nav.moved(1.0, now);
        }
        self.search.focus = true;
    }

    fn close_search(&mut self, now: f64) {
        if self.searching.take().is_some() {
            self.nav.moved(-1.0, now);
        }
    }

    /// Cancels any active touch gesture (e.g. when Android sends the activity
    /// into Recents / background mid-swipe) so no sheet stays stuck mid-air.
    pub fn cancel_gestures(&mut self, ctx: &Context, state: &ViewState) {
        self.player.cancel_drag(anim::now(ctx), state);
    }

    /// True while a back gesture can close a sheet, collapse the player, pop a
    /// page or return from another tab to Главная.
    pub fn can_go_back(&self) -> bool {
        self.menu.is_open()
            || self.output.is_open()
            || self.queue.is_open()
            || self.player.is_open()
            || self.search_shown()
            || self.nav.depth() > 0
            || self.nav.tab() != Tab::Home
    }

    /// One step back on the page: Поиск closes, else the stack pops.
    /// Returns true if something handled the back action.
    fn page_back(&mut self, now: f64) -> bool {
        if self.search_shown() {
            self.close_search(now);
            true
        } else {
            self.nav.back(now)
        }
    }

    /// Consumes a back gesture through the full mobile overlay and navigation
    /// hierarchy. Returns true when handled inside the app, false when already
    /// at root Главная (the OS should background the activity).
    fn handle_back(&mut self, ctx: Option<&Context>, now: f64, state: &ViewState, out: &mut Vec<Command>) -> bool {
        if self.menu.is_open() {
            self.menu.close();
            true
        } else if self.output.is_open() {
            self.output.close();
            true
        } else if self.queue.is_open() {
            if let Some(c) = ctx {
                self.queue.close(c);
            }
            true
        } else if self.player.is_open() {
            self.player.close(now, state);
            true
        } else if self.page_back(now) {
            true
        } else if self.nav.tab() != Tab::Home {
            self.select(Tab::Home, now, out);
            true
        } else {
            false
        }
    }

    /// A step of a screenshot run (`NIKGOB_SHOT_STEPS` of nikgob-phone):
    /// the verbs that need the interface itself. Returns the frames to wait
    /// after it, or `None` for a verb it does not know.
    ///
    /// `tab:home|library|settings|search`, `search:text` (Поиск with that
    /// text), `chip:playlists|albums|artists|tracks`, `np` (`np:n` shoots n
    /// frames in), `close` (the player back to its capsule), `lyrics`,
    /// `queue`, `album[:Title]`, `artist[:Name]`, `playlist[:Name]`,
    /// `liked`, `menu` (the track menu of the first row of the page on
    /// screen, or of what plays; `menu:playlists` on its list of
    /// playlists), `output` («Где играть»), `liblist[:0]` (Библиотека's
    /// cards as a list, or back to the grid), `all_settings` (the desktop's
    /// whole settings from Настройки).
    pub fn shot_step(&mut self, ctx: &Context, verb: &str, arg: &str, state: &ViewState, out: &mut Vec<Command>) -> Option<u32> {
        let now = anim::now(ctx);
        let wait = match verb {
            "tab" => {
                self.player.close(now, state);
                match arg {
                    "search" => self.open_search(now),
                    "library" => self.select(Tab::Library, now, out),
                    "settings" => self.select(Tab::Settings, now, out),
                    _ => self.select(Tab::Home, now, out),
                }
                30
            }
            "search" => {
                self.player.close(now, state);
                self.open_search(now);
                self.search.set_query(arg, now);
                40
            }
            "chip" => {
                let tab = match arg {
                    "playlists" => LibraryTab::Playlists,
                    "albums" => LibraryTab::Albums,
                    "artists" => LibraryTab::Artists,
                    "tracks" => LibraryTab::Tracks,
                    _ => LibraryTab::All,
                };
                self.go(Route::Library(tab), now, out);
                if tab == LibraryTab::Tracks {
                    out.push(Command::LoadTracks { offset: 0, limit: 200, sort: state.library.track_sort });
                }
                30
            }
            "np" => {
                if state.player.current.is_some() {
                    self.player.open(now, state);
                }
                arg.parse().unwrap_or(60)
            }
            "close" => {
                self.player.close(now, state);
                40
            }
            "lyrics" => {
                if state.player.current.is_some() {
                    self.player.open(now, state);
                    self.player.lyrics = true;
                }
                60
            }
            "queue" => {
                if state.player.current.is_some() {
                    self.player.open(now, state);
                }
                self.queue.open(ctx);
                60
            }
            "album" => {
                let r = state.library.releases.iter().find(|r| arg.is_empty() || r.title == arg);
                if let Some(r) = r {
                    self.go(Route::Release(r.id), now, out);
                }
                30
            }
            "artist" => {
                let a = state.library.artists.iter().find(|a| a.name == arg).or(state.library.artists.first());
                if let Some(a) = a {
                    self.go(Route::Artist(a.id), now, out);
                }
                30
            }
            "playlist" => {
                let p = state.library.playlists.iter().find(|p| !p.pinned && (arg.is_empty() || p.name == arg));
                if let Some(p) = p {
                    self.go(Route::Playlist(p.id), now, out);
                }
                30
            }
            "liked" => {
                self.go(Route::Playlist(LIKED_PLAYLIST), now, out);
                30
            }
            "menu" => {
                if let Some((t, here)) = self.first_row(state) {
                    self.menu.open(t, here);
                    if arg == "playlists" {
                        self.menu.open_picker();
                    }
                }
                40
            }
            "liblist" => {
                self.library.set_list(arg != "0");
                10
            }
            "all_settings" => {
                self.player.close(now, state);
                self.select(Tab::Settings, now, out);
                self.go(Route::Settings, now, out);
                40
            }
            "output" => {
                self.output.open();
                40
            }
            _ => return None,
        };
        Some(wait)
    }

    /// The first track row of the page on screen and that page (what plays
    /// when the page shows none).
    fn first_row(&self, state: &ViewState) -> Option<(TrackRow, Route)> {
        let top = self.nav.top().cloned();
        let page = match &top {
            Some(Route::Release(_)) => state.release.as_ref().and_then(|r| r.tracks.first()),
            Some(Route::Playlist(_)) => state.playlist.as_ref().and_then(|p| p.tracks.first()),
            Some(Route::Artist(_)) => state.artist.as_ref().and_then(|a| a.top_tracks.first()),
            _ => None,
        };
        let here = top.clone().unwrap_or(Route::Home);
        page.or(state.library.tracks.first())
            .map(|t| (t.clone(), here))
            .or_else(|| state.player.current.clone().map(|t| (t, state.player.context_page.clone().unwrap_or(Route::Home))))
    }

    /// Draws one frame over the whole of `ui` (the phone's screen) and
    /// pushes what the user asked for to `out`.
    pub fn frame(&mut self, ui: &mut Ui, env: &MobileEnv, state: &ViewState, out: &mut Vec<Command>) {
        let _ = self.frame_out(ui, env, state, out);
    }

    /// Draws one frame over the whole of `ui` and returns what the mobile OS
    /// shell should mirror (IME, status-bar tint, wake lock, predictive back).
    pub fn frame_out(&mut self, ui: &mut Ui, env: &MobileEnv, state: &ViewState, out: &mut Vec<Command>) -> FrameOut {
        let ctx = ui.ctx().clone();
        let now = anim::now(&ctx);
        self.shell.set_system_reduced_motion(env.reduced_motion);
        self.shell.set_levels(env.bass);
        self.shell.begin(&ctx, state, out);
        if !std::mem::replace(&mut self.started, true) {
            out.push(Command::LoadHome);
            out.push(Command::LoadLibrary);
        }
        let theme = Theme::get(&ctx);
        let s = theme.scheme;
        let full = ui.max_rect();
        ui.painter().rect_filled(full, 0.0, s.surface);
        let ins = env.insets;
        let keyboard = ins.ime_bottom > 0.0;
        let has_track = state.player.current.is_some();
        if self.player.animating(now) {
            ctx.request_repaint();
        }
        // The player's spring: 0 the capsule over the bar … 1 the screen.
        // The bar slides away under the growing player, and it leaves on
        // the album, playlist and artist pages with the page's transition
        // (the same spring the page moves on). Everything that keeps room
        // at the bottom of the page reads one value — the room the bar
        // leaves behind — so the page, the sheets and the player's own
        // geometry stay on it and nothing jumps while it comes and goes.
        let k = self.player.expand(now).clamp(0.0, 1.0);
        // Laid out from the page on the stack. The edge swipe reads this
        // rect; a back it completes pops, and this is laid out again, so
        // the page drawn is the one arrived at — not one frame of it in
        // the room of the page left.
        let layout = |hides_bar: bool| {
            let shown = anim::fraction(&ctx, egui::Id::new("phone-nav-room"), if hides_bar { 0.0 } else { 1.0 }, theme.motion.default_spatial);
            let bar_h = NAV_H + ins.bottom;
            let room = bar_room(ins.bottom, shown);
            let bar_top = full.bottom() - bar_h * shown + bar_h * k;
            let mini_bottom = full.bottom() - room - player::MINI_GAP + bar_h * k;
            let mini_space = if has_track { player::MINI_H + player::MINI_GAP } else { 0.0 };
            let content_bottom = if keyboard { full.bottom() - ins.ime_bottom } else { full.bottom() - room - mini_space };
            let content = Rect::from_min_max(full.min, pos2(full.right(), content_bottom));
            let mini = Rect::from_min_size(
                pos2(full.left() + player::MINI_MARGIN, mini_bottom - player::MINI_H),
                vec2(full.width() - 2.0 * player::MINI_MARGIN, player::MINI_H),
            );
            (bar_h, bar_top, content_bottom, content, mini)
        };
        let hides_bar = matches!(self.nav.top(), Some(Route::Release(_) | Route::Playlist(_) | Route::Artist(_)));
        let (bar_h, mut bar_top, mut content_bottom, mut content, mut mini) = layout(hides_bar);

        // Under a player open all the way nothing else is laid out.
        if k < 0.999 {
            // The back swipe from the left edge, while there is a page to
            // go back to. It reads the page still showing.
            let can_back = self.nav.depth() > 0 || self.search_shown();
            let edge = gesture::edge_back(&ctx, content, egui::Id::new("phone-edge"), can_back && !self.player.is_open());
            if edge.back {
                self.page_back(now);
                let hides_bar = matches!(self.nav.top(), Some(Route::Release(_) | Route::Playlist(_) | Route::Artist(_)));
                (_, bar_top, content_bottom, content, mini) = layout(hides_bar);
            }
            let reset = std::mem::take(&mut self.reset_scroll);
            let (dx, alpha) = self.transition(&ctx, now, content.width());
            let page_rect = content.translate(vec2(dx + edge.offset, 0.0));
            let frame = PageFrame { rect: page_rect, top: ins.top, reset };
            let salt = ("phone-page", self.nav.tab().index(), self.nav.depth(), self.search_shown());
            let mut pui = ui.new_child(UiBuilder::new().max_rect(page_rect).id_salt(salt));
            pui.set_clip_rect(content);
            if alpha < 1.0 {
                pui.multiply_opacity(alpha);
            }
            let po = self.page(&mut pui, frame, state, out);
            if po.back {
                self.page_back(now);
            }
            if po.search {
                self.open_search(now);
            }
            if let Some((t, here)) = po.menu {
                self.menu.open(t, here);
            }
            if let Some(r) = po.nav {
                self.go(r, now, out);
            }
            if !keyboard {
                let items: Vec<NavBarItem<'_>> =
                    Tab::ALL.iter().map(|t| NavBarItem { icon: t.icon(), label: t.label(), badge: None }).collect();
                let bar = Rect::from_min_size(pos2(full.left(), bar_top), vec2(full.width(), bar_h));
                if let Some(i) = NavBar::new("phone-nav", &items).selected(Some(self.nav.tab().index())).bottom_inset(ins.bottom).show(ui, bar) {
                    self.select(Tab::ALL[i], now, out);
                }
                if has_track {
                    let gesture_floor = full.bottom() - ins.bottom.max(16.0);
                    self.player.mini(ui, mini, mini.top() - full.top(), gesture_floor, state, out);
                }
            }
        }
        if self.shell.take_open_now_playing() && has_track {
            self.player.open(now, state);
        }
        let po = self.player.full(ui, full, mini, env, state, out);
        self.player.settle_if_idle(&ctx, now, state);
        let here = state.player.context_page.clone().unwrap_or(Route::Home);
        if po.queue {
            self.queue.open(&ctx);
        }
        if po.menu
            && let Some(t) = state.player.current.clone()
        {
            self.menu.open(t, here.clone());
        }
        if po.sound
            && let Some(t) = state.player.current.clone()
        {
            self.shell.apply(&ctx, phone::TrackAct::Equalizer, &t, &here, state, out);
        }
        if po.output {
            self.output.open();
        }
        if let Some(r) = po.nav {
            self.go(r, now, out);
        }

        // The sheets, the pages' dialogs and the snackbars over everything.
        if self.queue.is_open()
            && let Some((t, here)) = self.queue.show(&ctx, state, out)
        {
            self.menu.open(t, here);
        }
        if let Some(r) = self.menu.show(&ctx, &mut self.shell, state, out) {
            self.queue.close(&ctx);
            self.player.close(now, state);
            self.go(r, now, out);
        }
        if self.output.show(&ctx, state, out) {
            self.player.close(now, state);
            self.go(Route::Devices, now, out);
        }
        let snack = full.bottom() - content_bottom + 8.0;
        if let Some(r) = self.shell.overlays(&ctx, state, full, snack, out) {
            self.player.close(now, state);
            self.go(r, now, out);
        }
        if let Some(r) = self.shell.take_nav() {
            self.player.close(now, state);
            self.go(r, now, out);
        }
        let back = self.shell.take_go_back() || env.back_pressed;
        let back_unhandled = if back {
            !self.handle_back(Some(&ctx), now, state, out)
        } else {
            false
        };
        FrameOut {
            back_unhandled,
            can_go_back: self.can_go_back(),
            wants_keyboard: ctx.egui_wants_keyboard_input(),
            light_status_bar: !Theme::get(&ctx).dark,
            keep_screen_on: self.player.is_open() && self.player.lyrics && state.player.status == Status::Playing,
        }
    }

    /// The page on screen's offset and opacity while it comes in: from the
    /// side it was pushed from (or back from), or fading through on another
    /// destination; the default spatial spring.
    fn transition(&self, ctx: &egui::Context, now: f64, width: f32) -> (f32, f32) {
        let Some(c) = self.nav.change() else { return (0.0, 1.0) };
        let t = (now - c.at) as f32;
        if t >= 1.0 {
            return (0.0, 1.0);
        }
        ctx.request_repaint();
        let theme = Theme::get(ctx);
        let (x, _) = theme.motion.default_spatial.solve(1.0, 0.0, t);
        let (e, _) = theme.motion.default_effects.solve(1.0, 0.0, t);
        let shift = if theme.reduced_motion { 0.0 } else { c.dir * (width * 0.12).min(48.0) * x };
        (shift, (1.0 - e).clamp(0.0, 1.0))
    }

    /// The page of the destination's top.
    fn page(&mut self, ui: &mut Ui, frame: PageFrame, state: &ViewState, out: &mut Vec<Command>) -> PageOut {
        if self.search_shown() {
            return self.search.show(ui, frame, state, out);
        }
        let top = self.nav.top().cloned();
        match (self.nav.tab(), top) {
            (Tab::Home, None) => home::show(ui, frame, &mut self.shell, &mut self.worlds, state, out),
            (Tab::Library, None) => self.library.show(ui, frame, state, out),
            (Tab::Settings, None) => self.settings.show(ui, frame, state, out),
            (_, Some(Route::Release(id))) => detail::album(ui, frame, id, state, out),
            (_, Some(Route::Playlist(id))) => detail::playlist(ui, frame, id, state, out),
            (_, Some(Route::Artist(id))) => detail::artist(ui, frame, id, state, out),
            (_, Some(route)) => PageOut::nav(self.desktop_page(ui, frame, &route, state, true, out)),
        }
    }

    /// A page the phone has no layout of its own for, as the desktop draws
    /// it, under a bar with ← when it is one of the stack's.
    fn desktop_page(&mut self, ui: &mut Ui, frame: PageFrame, route: &Route, state: &ViewState, back: bool, out: &mut Vec<Command>) -> Option<Route> {
        let mut top = frame.rect.top() + frame.top;
        if back {
            let bar = Rect::from_min_size(pos2(frame.rect.left() + 4.0, top + 4.0), vec2(48.0, 48.0));
            if crate::parts::put(ui, bar, nikgob_md3e::components::IconButton::new(Icon::ArrowBack).id_salt("phone-page-back")).clicked() {
                self.nav.back(anim::now(ui.ctx()));
                return None;
            }
            top += 56.0;
        }
        let rect = Rect::from_min_max(Pos2::new(frame.rect.left() + 16.0, top), frame.rect.max);
        let mut cui = ui.new_child(UiBuilder::new().max_rect(rect).id_salt(("desktop-page", format!("{route:?}"))));
        self.shell.page(&mut cui, route, state, 16.0, out)
    }

    /// Opens `route` where it belongs and asks for what it shows.
    fn go(&mut self, route: Route, now: f64, out: &mut Vec<Command>) {
        if let Some(c) = nav::load_for(&route) {
            out.push(c);
        }
        match self.nav.open(route, now) {
            Opened::Library(chip) => {
                self.searching = None;
                self.library.set_tab(chip);
            }
            Opened::Tab(_) => self.searching = None,
            Opened::Pushed | Opened::Same => {}
        }
    }

    /// A tap on a destination of the bar.
    fn select(&mut self, tab: Tab, now: f64, out: &mut Vec<Command>) {
        // Another destination, or this one's first page: Поиск closes.
        self.searching = None;
        if self.nav.select(tab, now) {
            self.reset_scroll = true;
        }
        match tab {
            Tab::Home => out.push(Command::LoadHome),
            Tab::Library => out.push(Command::LoadLibrary),
            Tab::Settings => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nikgob_view::{ArtistLinks, ReleaseId, TrackId};

    fn dummy_track() -> TrackRow {
        TrackRow {
            id: TrackId::new(),
            title: "Test".into(),
            artist: "Artist".into(),
            album: None,
            release_id: None,
            artists: ArtistLinks::default(),
            disc_no: 1,
            track_no: 1,
            duration: None,
            quality: None,
            source: None,
            has_local: false,
            liked: false,
            cover: None,
            clip: false,
            in_library: true,
            temporary: false,
        }
    }

    #[test]
    fn the_bar_keeps_its_height_while_shown_and_the_inset_while_hidden() {
        assert_eq!(bar_room(16.0, 1.0), NAV_H + 16.0);
        assert_eq!(bar_room(16.0, 0.0), 16.0, "a page without the bar keeps its gesture inset");
        assert_eq!(bar_room(0.0, 1.0), NAV_H);
        // Half-way there the room is half the bar's height above the inset.
        assert_eq!(bar_room(16.0, 0.5), NAV_H * 0.5 + 16.0);
    }

    #[test]
    fn back_unwinds_overlays_pages_and_tabs_before_leaving_app() {
        let mut ui = MobileUi::new();
        let state = ViewState::default();
        let mut out = Vec::new();

        // At root Главная: nothing to unwind -> unhandled (background app).
        assert!(!ui.can_go_back());
        assert!(!ui.handle_back(None, 0.0, &state, &mut out));

        // Open Library tab -> push album -> open search -> open player -> open output -> open menu.
        ui.select(Tab::Library, 0.1, &mut out);
        ui.go(Route::Release(ReleaseId::new()), 0.2, &mut out);
        ui.open_search(0.3);
        ui.player.open(0.4, &state);
        ui.output.open();
        ui.menu.open(dummy_track(), Route::Home);
        assert!(ui.can_go_back());

        // 1. Menu closes first.
        assert!(ui.handle_back(None, 0.5, &state, &mut out));
        assert!(!ui.menu.is_open() && ui.output.is_open());

        // 2. Output sheet closes next.
        assert!(ui.handle_back(None, 0.6, &state, &mut out));
        assert!(!ui.output.is_open() && ui.player.is_open());

        // 3. Player collapses to capsule.
        assert!(ui.handle_back(None, 0.7, &state, &mut out));
        assert!(!ui.player.is_open() && ui.search_shown());

        // 4. Search closes.
        assert!(ui.handle_back(None, 0.8, &state, &mut out));
        assert!(!ui.search_shown() && ui.nav.depth() == 1);

        // 5. Album pops off Library stack.
        assert!(ui.handle_back(None, 0.9, &state, &mut out));
        assert_eq!(ui.nav.depth(), 0);
        assert_eq!(ui.tab(), Tab::Library);

        // 6. Back from Library root returns to Home tab.
        assert!(ui.handle_back(None, 1.0, &state, &mut out));
        assert_eq!(ui.tab(), Tab::Home);
        assert!(!ui.can_go_back());

        // 7. Back at Home root returns false -> OS moves task to back.
        assert!(!ui.handle_back(None, 1.1, &state, &mut out));
    }
}
