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
mod history;
mod home;
#[cfg(feature = "host")]
pub mod host;
mod library;
mod menu;
mod nav;
mod onboarding;
mod output;
mod parts;
mod player;
mod queue;
mod rows;
mod search;
mod settings;
mod sheets;
mod text;
mod tv_pair;
mod update_banner;
#[cfg(feature = "host")]
pub mod web_images;
mod worlds;

use egui::{Context, Pos2, Rect, Ui, UiBuilder, pos2, vec2};
use nikgob_md3e::components::{NavBar, NavBarItem, anim};
use nikgob_md3e::screens::phone::PhonePages;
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
#[derive(Clone, Debug, Default, PartialEq, Eq)]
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
    /// External HTTP(S) URL requested by mobile UI (opened via Custom Tabs / browser).
    pub open_url: Option<String>,
    /// Plain text to copy directly to the OS clipboard.
    pub copy_text: Option<String>,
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
    /// True when running inside a narrow desktop mouse window (keeps hover
    /// states alive while using the compact mobile layout).
    pub desktop_mouse: bool,
}

/// Where a page is drawn: its rect (the whole width, from the top of the
/// screen), the status bar's height over it, extra bottom scroll padding to
/// clear the floating mini-player capsule, and whether its scroll resets.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PageFrame {
    pub rect: Rect,
    pub top: f32,
    pub bottom_pad: f32,
    pub reset: bool,
}

/// A vertical list that a finger (or a mouse on the PC) drags, with no
/// scroll bar: a phone shows none. Uses first-frame axis locking so horizontal
/// swipes never cause vertical drift.
pub(crate) fn scroll(ui: &Ui, id: impl std::hash::Hash + std::fmt::Debug, reset: bool) -> egui::ScrollArea {
    scroll_drag(ui, id, reset, true)
}

/// Like [`scroll`], allowing callers to pause touch dragging while an inner
/// horizontal shelf, sheet drag, or reorder owns the gesture.
pub(crate) fn scroll_drag(ui: &Ui, id: impl std::hash::Hash + std::fmt::Debug, reset: bool, drag: bool) -> egui::ScrollArea {
    nikgob_md3e::vertical_scroll(ui, id, reset, drag)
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

/// Minimum hold time (seconds) once the full-screen startup splash is shown.
const SPLASH_MIN_S: f64 = 0.35;
/// Crossfade-out duration (seconds) revealing Home + NavBar once loaded.
const SPLASH_FADE_S: f64 = 0.26;

/// The phone's interface and what it keeps between frames.
pub struct MobileUi {
    shell: PhonePages,
    nav: Nav,
    prev_tab: Tab,
    opened_route: u64,
    started: bool,
    /// The destination tapped again: its first page scrolls to the top.
    reset_scroll: bool,
    splash_active: bool,
    splash_started: Option<f64>,
    splash_done_at: Option<f64>,
    /// True while a vertical drag on Now Playing is pulling the Queue sheet up.
    queue_external_drag: bool,
    library: library::Library,
    search: search::Search,
    player: player::Player,
    queue: queue::QueueSheet,
    menu: menu::TrackMenu,
    output: output::OutputSheet,
    sleep: sheets::SleepSheet,
    lyrics_sheet: sheets::LyricsSheet,
    tv_pair: tv_pair::TvPairSheet,
    settings: settings::Settings,
    onboarding: onboarding::Onboarding,
    worlds: worlds::Worlds,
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
            prev_tab: Tab::Home,
            opened_route: 0,
            started: false,
            reset_scroll: false,
            splash_active: false,
            splash_started: None,
            splash_done_at: None,
            queue_external_drag: false,
            library: library::Library::default(),
            search: search::Search::default(),
            player: player::Player::default(),
            queue: queue::QueueSheet::default(),
            menu: menu::TrackMenu::default(),
            output: output::OutputSheet::default(),
            sleep: sheets::SleepSheet::default(),
            lyrics_sheet: sheets::LyricsSheet::default(),
            tv_pair: tv_pair::TvPairSheet::default(),
            settings: settings::Settings::default(),
            onboarding: onboarding::Onboarding::default(),
            worlds: worlds::Worlds::default(),
        }
    }

    /// The destination shown.
    pub fn tab(&self) -> Tab {
        self.nav.tab()
    }

    /// Поиск is the page on screen.
    #[cfg(test)]
    fn search_shown(&self) -> bool {
        self.nav.tab() == Tab::Search && self.nav.depth() == 0
    }

    /// Opens the Search destination and focuses the search bar.
    fn open_search(&mut self, now: f64) {
        if self.nav.tab() != Tab::Search {
            self.prev_tab = self.nav.tab();
        }
        self.nav.select(Tab::Search, now);
        self.search.focus = true;
    }

    /// Cancels any active touch gesture (e.g. when Android sends the activity
    /// into Recents / background mid-swipe) so no sheet stays stuck mid-air.
    pub fn cancel_gestures(&mut self, ctx: &Context, state: &ViewState) {
        self.player.cancel_drag(anim::now(ctx), state);
        self.queue_external_drag = false;
        self.queue.cancel_drag(ctx);
        self.menu.cancel_drag(ctx);
        self.lyrics_sheet.cancel_drag(ctx);
        self.sleep.cancel_drag();
        nikgob_md3e::components::sheet::cancel_sheet_drags(ctx);
    }

    /// True while a back gesture can close a sheet, collapse the player, pop a
    /// page or return from another tab to Главная.
    pub fn can_go_back(&self) -> bool {
        self.settings.has_dialog()
            || self.tv_pair.is_open()
            || self.library.has_overlay()
            || self.lyrics_sheet.is_open()
            || self.sleep.is_open()
            || self.menu.is_open()
            || self.output.is_open()
            || self.queue.is_open()
            || self.player.is_open()
            || self.nav.depth() > 0
            || (self.nav.tab() == Tab::Settings && self.settings.is_subpage())
            || self.nav.tab() != Tab::Home
    }

    /// One step back on the current destination's stack (or Settings sub-screen,
    /// or Search opened from a top search bar).
    fn page_back(&mut self, now: f64) -> bool {
        if self.nav.back(now) {
            return true;
        }
        if self.nav.tab() == Tab::Settings && self.settings.close_sub() {
            self.nav.moved(-1.0, now);
            return true;
        }
        if self.nav.tab() == Tab::Search && self.prev_tab != Tab::Search && self.prev_tab != Tab::Home {
            let to = self.prev_tab;
            self.nav.select(to, now);
            self.nav.moved(-1.0, now);
            return true;
        }
        false
    }

    /// Consumes a back gesture through the full mobile overlay and navigation
    /// hierarchy. Returns true when handled inside the app, false when already
    /// at root Главная (the OS should background the activity).
    fn handle_back(&mut self, ctx: Option<&Context>, now: f64, state: &ViewState, out: &mut Vec<Command>) -> bool {
        // Any open phone action-sheet menu (settings pickers, detail ⋮ menus,
        // playlist picker, artist chooser, passport menus) closes first.
        if let Some(ctx) = ctx
            && nikgob_md3e::components::sheet::request_close_top_menu(ctx)
        {
            return true;
        }
        // The shell's modal overlays (the sound panel, track info, pickers,
        // dialogs, confirmations, mesh sheets, name question) sit over pages.
        if let Some(ctx) = ctx
            && self.shell.close_overlay(ctx, out)
        {
            return true;
        }
        if self.settings.has_dialog() {
            self.settings.close_dialog();
            true
        } else if self.tv_pair.is_open() {
            self.tv_pair.close(out);
            true
        } else if self.library.has_overlay() {
            self.library.close_overlay();
            true
        } else if self.lyrics_sheet.is_open() {
            self.lyrics_sheet.close();
            true
        } else if self.sleep.is_open() {
            self.sleep.close();
            true
        } else if self.menu.is_open() {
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
        } else if let Some(ctx) = ctx
            && nikgob_md3e::components::sheet::request_close_top_overlay(ctx)
        {
            true
        } else if self.player.is_open() {
            if self.player.lyrics_fullscreen {
                self.player.lyrics_fullscreen = false;
            } else {
                self.player.close(now, state);
            }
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
    /// text), `settings[:player|lyrics|sound|library|storage|services|mesh|system]`,
    /// `chip:playlists|albums|artists|tracks`, `np` (`np:n` shoots n
    /// frames in), `close` (the player back to its capsule), `lyrics`,
    /// `lyrics_fs`, `sleep`, `lyrics_menu`, `downloads`,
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
                    "settings" => {
                        self.select(Tab::Settings, now, out);
                        self.settings.close_sub();
                    }
                    _ => self.select(Tab::Home, now, out),
                }
                30
            }
            "settings" => {
                self.player.close(now, state);
                self.select(Tab::Settings, now, out);
                match settings::SubPage::from_shot_arg(arg) {
                    Some(sub) => self.settings.open_sub(sub),
                    None => {
                        self.settings.close_sub();
                    }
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
                    self.player.lyrics_fullscreen = false;
                }
                60
            }
            "lyrics_fs" => {
                if state.player.current.is_some() {
                    self.player.open(now, state);
                    self.player.lyrics = true;
                    self.player.lyrics_fullscreen = true;
                }
                60
            }
            "sleep" => {
                if state.player.current.is_some() {
                    self.player.open(now, state);
                }
                self.sleep.open();
                45
            }
            "lyrics_menu" => {
                if state.player.current.is_some() {
                    self.player.open(now, state);
                    self.player.lyrics = true;
                }
                self.lyrics_sheet.open();
                45
            }
            "downloads" => {
                self.player.close(now, state);
                self.go(Route::Downloads(nikgob_view::DownloadsTab::Active), now, out);
                30
            }
            "history" => {
                self.player.close(now, state);
                self.go(Route::History, now, out);
                30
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
                // Desktop settings are disabled on mobile; open native mobile Settings root.
                self.player.close(now, state);
                self.select(Tab::Settings, now, out);
                self.settings.close_sub();
                30
            }
            "onboarding" => {
                self.player.close(now, state);
                self.onboarding.shot_jump(arg, now);
                30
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
        let full = ui.max_rect();
        if full.width() < 16.0 || full.height() < 16.0 {
            return FrameOut::default();
        }
        let ctx = ui.ctx().clone();
        let now = anim::now(&ctx);
        nikgob_md3e::set_touch_mode(&ctx, !env.desktop_mouse);
        nikgob_md3e::update_drag_axis(&ctx, 6.0);
        nikgob_md3e::set_ime_bottom(&ctx, env.insets.ime_bottom);
        nikgob_md3e::components::sheet::set_bottom_inset(&ctx, env.insets.bottom);
        self.shell.set_system_reduced_motion(env.reduced_motion);
        self.shell.set_levels(env.bass);
        self.shell.begin(&ctx, state, out);
        if !std::mem::replace(&mut self.started, true) {
            out.push(Command::LoadHome);
            out.push(Command::LoadLibrary);
        }
        if let Some((seq, route)) = &state.open_route
            && *seq != self.opened_route
        {
            self.opened_route = *seq;
            self.player.close(now, state);
            self.go(route.clone(), now, out);
            ctx.request_repaint();
        }
        let theme = Theme::get(&ctx);
        let s = theme.scheme;
        ui.painter().rect_filled(full, 0.0, s.surface);
        if self.splash_started.is_none() {
            self.splash_started = Some(now);
            self.splash_active = state.home.loading;
        }
        let splash_alpha = if self.splash_active {
            let started = self.splash_started.unwrap_or(now);
            if !state.home.loading && (now - started) >= SPLASH_MIN_S && self.splash_done_at.is_none() {
                self.splash_done_at = Some(now);
            }
            if let Some(done_at) = self.splash_done_at {
                if theme.reduced_motion {
                    self.splash_active = false;
                    0.0
                } else {
                    let t = ((now - done_at) / SPLASH_FADE_S).clamp(0.0, 1.0) as f32;
                    if t >= 1.0 {
                        self.splash_active = false;
                        0.0
                    } else {
                        ctx.request_repaint();
                        let eased = t * t * (3.0 - 2.0 * t);
                        (1.0 - eased).clamp(0.0, 1.0)
                    }
                }
            } else {
                ctx.request_repaint();
                1.0
            }
        } else {
            0.0
        };
        let splash_blocking = splash_alpha > 0.1;

        // First-run mobile onboarding owns the full screen (no bottom nav,
        // mini-player, or desktop name_dialog overlay leaking over it).
        if self.onboarding.is_active(state) {
            let mut back_unhandled = false;
            if env.back_pressed && !splash_blocking {
                if !self.onboarding.handle_back(now) {
                    back_unhandled = true;
                }
            }
            let po = self.onboarding.show(ui, full, env.insets, state, out);
            if splash_alpha > 0.001 {
                paint_splash(&ctx, full, s.surface, splash_alpha, splash_blocking);
            }
            return FrameOut {
                back_unhandled,
                can_go_back: self.onboarding.can_go_back(),
                wants_keyboard: ctx.egui_wants_keyboard_input(),
                light_status_bar: !Theme::get(&ctx).dark,
                keep_screen_on: false,
                open_url: po.open_url,
                copy_text: po.copy_text,
            };
        }

        // Handle OS back immediately before layout so closing the player or a
        // sheet begins on this very frame (no 1-frame mini-player lag).
        let mut back_unhandled = false;
        if env.back_pressed {
            back_unhandled = !self.handle_back(Some(&ctx), now, state, out);
        }
        let ins = env.insets;
        let keyboard = ins.ime_bottom > 0.0;
        let has_track = state.player.current.is_some();
        if self.player.animating(now) {
            ctx.request_repaint();
        }
        let k = self.player.expand(now).clamp(0.0, 1.0);
        // Content extends all the way down to the top of the bottom nav bar
        // (or gesture inset on detail pages) so scrolling items visibly glide
        // behind the rounded corners of the floating mini-player capsule while
        // `bottom_pad` gives scroll areas room to clear it at the end.
        let layout = |hides_bar: bool| {
            let shown = anim::fraction(&ctx, egui::Id::new("phone-nav-room"), if hides_bar { 0.0 } else { 1.0 }, theme.motion.default_spatial);
            let bar_h = NAV_H + ins.bottom;
            let room = bar_room(ins.bottom, shown);
            let bar_top = full.bottom() - bar_h * shown + bar_h * k;
            let mini_rest_bottom = full.bottom() - room - player::MINI_GAP;
            let mini_bottom = mini_rest_bottom + bar_h * k;
            let mini_space = if has_track && !keyboard { player::MINI_H + player::MINI_GAP + 8.0 } else { 0.0 };
            let content_bottom = if keyboard { full.bottom() - ins.ime_bottom } else { full.bottom() - room };
            let content = Rect::from_min_max(full.min, pos2(full.right(), content_bottom.max(full.top() + 1.0)));
            let mini = Rect::from_min_size(
                pos2(full.left() + player::MINI_MARGIN, mini_bottom - player::MINI_H),
                vec2((full.width() - 2.0 * player::MINI_MARGIN).max(1.0), player::MINI_H),
            );
            let mini_rest = Rect::from_min_size(
                pos2(full.left() + player::MINI_MARGIN, mini_rest_bottom - player::MINI_H),
                vec2((full.width() - 2.0 * player::MINI_MARGIN).max(1.0), player::MINI_H),
            );
            (bar_h, bar_top, content_bottom, mini_space, content, mini, mini_rest)
        };
        let is_detail = |r: Option<&Route>| {
            matches!(r, Some(Route::Release(_) | Route::Playlist(_) | Route::Artist(_) | Route::Stream(_) | Route::Mix { .. }))
        };
        let search_in_bar = state.prefs.mobile_search_in_bar;
        let hides_bar = is_detail(self.nav.top()) || (!search_in_bar && self.nav.tab() == Tab::Search);
        let (bar_h, mut bar_top, mut content_bottom, mut mini_space, mut content, mut mini, mut mini_rest) = layout(hides_bar);
        // Another device plays while nothing plays here: the capsule over the
        // mini player (or the navigation bar) that picks its music up, while
        // nothing covers that place.
        let handoff_wanted = !keyboard
            && k < 0.01
            && !self.player.is_open()
            && !self.player.mini_drag_active()
            && !self.queue.is_open()
            && !self.menu.is_open()
            && !self.output.is_open()
            && !self.sleep.is_open()
            && !self.lyrics_sheet.is_open()
            && !self.tv_pair.is_open()
            && !self.settings.has_dialog()
            && !self.library.has_overlay()
            && !self.shell.has_overlay(&ctx)
            && !nikgob_md3e::components::sheet::any_overlay_visible(&ctx)
            && !splash_blocking;
        let handoff = output::Handoff::frame(&ctx, nikgob_md3e::screens::handoff_visible(&ctx, state), handoff_wanted);
        let handoff_room = handoff.room();
        let (handoff_left, handoff_right) = (full.left() + player::MINI_MARGIN, full.right() - player::MINI_MARGIN);
        let handoff_floor = |bar_top: f32, mini: Rect| if has_track { mini.top() } else { bar_top.min(full.bottom() - ins.bottom) };

        // Under a player open all the way nothing else is laid out.
        // While a full-player swipe-down is active, keep the underlying page
        // visible as it reveals, but block touch drags and accidental clicks
        // from leaking into the page, nav bar, or mini-player behind it.
        let player_blocking = self.player.full_drag_active() || k > 0.25;
        let mut page_open_url = None;
        let mut page_copy_text = None;
        // Under a player open all the way nothing else is laid out — unless a
        // drag that began on the mini player is still holding it there: that
        // drag keeps being tracked (and finishes on release) even at k = 1.
        if k < 0.999 || self.player.mini_drag_active() {
            // The back swipe from the left edge, while there is a page to
            // go back to. It reads the page still showing.
            let can_back = self.nav.depth() > 0
                || (self.nav.tab() == Tab::Settings && self.settings.is_subpage())
                || (!search_in_bar && self.nav.tab() == Tab::Search);
            let pointer_in_mini_pre = has_track
                && !keyboard
                && k < 0.25
                && ctx.input(|i| i.pointer.press_origin().or(i.pointer.interact_pos()).is_some_and(|p| mini.contains(p)));
            let mini_blocking_pre = self.player.mini_drag_active() || pointer_in_mini_pre;
            let overlay_open_pre = (self.queue.is_open() && !self.queue_external_drag)
                || self.menu.is_open()
                || self.output.is_open()
                || self.sleep.is_open()
                || self.lyrics_sheet.is_open()
                || self.tv_pair.is_open()
                || self.settings.has_dialog()
                || self.library.has_overlay()
                || self.shell.has_overlay(&ctx)
                || nikgob_md3e::components::sheet::any_overlay_visible(&ctx)
                || splash_blocking;
            let edge = gesture::edge_back(
                &ctx,
                content,
                egui::Id::new("phone-edge"),
                can_back && !self.player.is_open() && !player_blocking && !mini_blocking_pre && !overlay_open_pre,
            );
            if edge.back {
                if !self.page_back(now) && self.nav.tab() == Tab::Search {
                    self.select(Tab::Home, now, out);
                }
                let hides_bar = is_detail(self.nav.top()) || (!search_in_bar && self.nav.tab() == Tab::Search);
                (_, bar_top, content_bottom, mini_space, content, mini, mini_rest) = layout(hides_bar);
            }
            let bar_rect = Rect::from_min_size(pos2(full.left(), bar_top), vec2(full.width(), bar_h));
            nikgob_md3e::clear_occluded_rects(&ctx);
            if !keyboard && k < 0.25 {
                if has_track {
                    nikgob_md3e::add_occluded_rect(&ctx, mini);
                }
                nikgob_md3e::add_occluded_rect(&ctx, bar_rect);
                if let Some(r) = handoff.rect(handoff_left, handoff_right, handoff_floor(bar_top, mini)) {
                    nikgob_md3e::add_occluded_rect(&ctx, r);
                }
            }
            let pointer_in_mini = has_track
                && !keyboard
                && k < 0.25
                && ctx.input(|i| i.pointer.press_origin().or(i.pointer.interact_pos()).is_some_and(|p| mini.contains(p)));
            let mini_blocking = self.player.mini_drag_active() || pointer_in_mini;
            if mini_blocking {
                nikgob_md3e::set_control_drag(&ctx);
            }
            let page_blocking = player_blocking || mini_blocking || splash_blocking;
            let reset = std::mem::take(&mut self.reset_scroll);
            let (dx, alpha) = self.transition(&ctx, now, content.width());
            let page_rect = content.translate(vec2(dx + edge.offset, 0.0));
            let frame = PageFrame { rect: page_rect, top: ins.top, bottom_pad: mini_space + handoff_room, reset };
            let salt = ("phone-page", self.nav.tab().index(), self.nav.depth());
            let mut pui = ui.new_child(UiBuilder::new().max_rect(page_rect).id_salt(salt));
            pui.set_clip_rect(content);
            if alpha < 1.0 {
                pui.multiply_opacity(alpha);
            }
            nikgob_md3e::set_scroll_blocked(&ctx, page_blocking);
            let po = self.page(&mut pui, frame, state, out);
            nikgob_md3e::set_scroll_blocked(&ctx, false);
            if !page_blocking {
                if po.back && !self.page_back(now) && self.nav.tab() == Tab::Search {
                    self.select(Tab::Home, now, out);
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
                if po.open_url.is_some() {
                    page_open_url = po.open_url;
                }
                if po.copy_text.is_some() {
                    page_copy_text = po.copy_text;
                }
            }
        }
        if self.shell.take_open_now_playing() && has_track {
            self.player.open(now, state);
        }
        let overlay_open = (self.queue.is_open() && !self.queue_external_drag)
            || self.menu.is_open()
            || self.output.is_open()
            || self.sleep.is_open()
            || self.lyrics_sheet.is_open()
            || self.tv_pair.is_open()
            || self.settings.has_dialog()
            || self.library.has_overlay()
            || self.shell.has_overlay(&ctx)
            || nikgob_md3e::components::sheet::any_overlay_open(&ctx)
            || splash_blocking;
        let po = self.player.full(ui, full, mini_rest, env, overlay_open, state, out);
        // Paint the sliding bottom navigation bar and fading mini-player over
        // the descending full-player transition so the nav bar rises cleanly
        // over the bottom edge while the player dissolves into the mini capsule.
        if (k < 0.999 || self.player.mini_drag_active()) && !keyboard {
            let bar_rect = Rect::from_min_size(pos2(full.left(), bar_top), vec2(full.width(), bar_h));
            let tabs: &[Tab] = if search_in_bar { &Tab::ALL } else { &Tab::WITHOUT_SEARCH };
            let items: Vec<NavBarItem<'_>> =
                tabs.iter().map(|t| NavBarItem { icon: t.icon(), label: t.label(), badge: None }).collect();
            let selected = tabs.iter().position(|&t| t == self.nav.tab());
            if let Some(i) = NavBar::new("phone-nav", &items).selected(selected).bottom_inset(ins.bottom).show(ui, bar_rect)
                && !player_blocking
                && !self.player.mini_drag_active()
                && !splash_blocking
            {
                self.select(tabs[i], now, out);
            }
            if has_track && !splash_blocking {
                let gesture_floor = full.bottom() - ins.bottom.max(16.0);
                self.player.mini(ui, mini, mini.top() - full.top(), gesture_floor, state, out);
            }
            if !splash_blocking {
                handoff.show(ui, handoff_left, handoff_right, handoff_floor(bar_top, mini), out);
            }
        }
        self.player.settle_if_idle(&ctx, now, state);
        match po.queue_drag {
            Some(player::QueueDrag::Move(dy)) => {
                self.queue_external_drag = true;
                self.queue.external_drag_move(dy);
            }
            Some(player::QueueDrag::End(dy, vy)) => {
                self.queue_external_drag = false;
                self.queue.external_drag_end(dy, vy);
            }
            None => {
                self.queue_external_drag = false;
            }
        }
        let here = state.player.context_page.clone().unwrap_or(Route::Home);
        if po.queue {
            self.queue.open(&ctx);
        }
        if po.sleep {
            self.sleep.open();
        }
        if po.lyrics_menu {
            self.lyrics_sheet.open();
        }
        if po.menu
            && let Some(t) = state.player.current.clone()
        {
            self.menu.open_from_player(t, here.clone());
        }
        if po.output {
            self.output.open();
        }
        if let Some(r) = po.nav {
            self.go(r, now, out);
        }

        // The sheets, the pages' dialogs and the snackbars over everything.
        if let Some((t, here)) = self.queue.show(&ctx, state, out) {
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
        self.sleep.show(&ctx, state, out);
        self.tv_pair.show(&ctx, state, out);
        if self.lyrics_sheet.show(&ctx, state, out) {
            self.player.close(now, state);
            self.select(Tab::Settings, now, out);
            self.settings.open_sub(settings::SubPage::Lyrics);
        }
        let banner_rect = if !self.player.is_open()
            && k <= 0.001
            && !self.player.mini_drag_active()
            && !overlay_open
            && !keyboard
            && !splash_blocking
        {
            let floor = handoff_floor(bar_top, mini) - handoff_room;
            let rect = update_banner::show(ui, full, ins.top, floor, state, out);
            if let Some(r) = rect {
                nikgob_md3e::add_occluded_rect(&ctx, r);
            }
            rect
        } else {
            None
        };
        let mut snack_page = full.bottom() - content_bottom + mini_space + handoff_room + 12.0;
        if let Some(r) = banner_rect {
            snack_page = snack_page.max(full.bottom() - r.top() + 10.0);
        }
        // Over the open player the toast sits just under its top header (which
        // ends at ins.top + 50): clear of the seek bar, the transport and the
        // bottom 5-button row in both player and fullscreen lyrics mode.
        let snack = if self.player.is_open() { (full.height() - ins.top - 112.0).max(ins.bottom + 64.0) } else { snack_page };
        if let Some(r) = self.shell.overlays(&ctx, state, full, snack, out) {
            self.player.close(now, state);
            self.go(r, now, out);
        }
        if let Some(r) = self.shell.take_nav() {
            self.player.close(now, state);
            self.go(r, now, out);
        }
        if self.shell.take_go_back() && !env.back_pressed {
            back_unhandled = !self.handle_back(Some(&ctx), now, state, out);
        }
        if splash_alpha > 0.001 {
            paint_splash(&ctx, full, s.surface, splash_alpha, splash_blocking);
        }
        FrameOut {
            back_unhandled,
            can_go_back: self.can_go_back()
                || self.shell.has_overlay(&ctx)
                || nikgob_md3e::components::sheet::any_overlay_open(&ctx),
            wants_keyboard: ctx.egui_wants_keyboard_input(),
            light_status_bar: !Theme::get(&ctx).dark,
            keep_screen_on: self.player.is_open() && self.player.lyrics && state.player.status == Status::Playing,
            open_url: page_open_url,
            copy_text: page_copy_text,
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
        let top = self.nav.top().cloned();
        match (self.nav.tab(), top) {
            (Tab::Home, None) => home::show(ui, frame, &mut self.shell, &mut self.worlds, state, out),
            (Tab::Search, None) => self.search.show(ui, frame, state, out),
            (Tab::Library, None) => self.library.show(ui, frame, state, out),
            (Tab::Settings, None) => self.settings.show(ui, frame, state, out),
            (_, Some(Route::Release(id))) => detail::album(ui, frame, id, state, out),
            (_, Some(Route::Playlist(id))) => detail::playlist(ui, frame, id, state, out),
            (_, Some(Route::Artist(id))) => detail::artist(ui, frame, id, state, out),
            (_, Some(Route::Stream(page))) => detail::stream(ui, frame, &page, state, out),
            (_, Some(Route::Mix { key, world })) => detail::mix(ui, frame, key, world.as_deref(), state, out),
            (_, Some(Route::History)) => history::show(ui, frame, state, out),
            (_, Some(Route::Settings)) => self.settings.show(ui, frame, state, out),
            (_, Some(route)) => PageOut::nav(self.desktop_page(ui, frame, &route, state, !matches!(route, Route::Devices), out)),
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
        let right = frame.rect.right() - 16.0;
        let rect = Rect::from_min_max(Pos2::new(frame.rect.left() + 16.0, top), Pos2::new(right, frame.rect.bottom()));
        let mut cui = ui.new_child(UiBuilder::new().max_rect(rect).id_salt(("desktop-page", format!("{route:?}"))));
        self.shell.page(&mut cui, route, state, 16.0 + frame.bottom_pad, out)
    }

    /// Opens `route` where it belongs and asks for what it shows.
    fn go(&mut self, route: Route, now: f64, out: &mut Vec<Command>) {
        if let Route::Downloads(tab) = route {
            self.shell.set_downloads_tab(tab);
        }
        if let Some(c) = nav::load_for(&route) {
            out.push(c);
        }
        match self.nav.open(route, now) {
            Opened::Library(chip) => {
                self.library.set_tab(chip);
            }
            Opened::Tab(_) | Opened::Pushed | Opened::Same => {}
        }
    }

    /// A tap on a destination of the bar.
    fn select(&mut self, tab: Tab, now: f64, out: &mut Vec<Command>) {
        if tab != Tab::Search {
            self.prev_tab = tab;
        }
        let re_tap = self.nav.select(tab, now);
        if re_tap {
            self.reset_scroll = true;
            if tab == Tab::Settings {
                self.settings.close_sub();
            }
        }
        if tab == Tab::Search && self.nav.depth() == 0 {
            self.search.focus = true;
        }
        match tab {
            Tab::Home => out.push(Command::LoadHome),
            Tab::Library => out.push(Command::LoadLibrary),
            Tab::Search | Tab::Settings => {}
        }
    }
}

fn paint_splash(ctx: &Context, full: Rect, surface: egui::Color32, alpha: f32, blocking: bool) {
    egui::Area::new(egui::Id::new("phone-splash"))
        .order(egui::Order::Foreground)
        .fixed_pos(full.min)
        .fade_in(false)
        .interactable(blocking)
        .show(ctx, |ui| {
            let mut sui = ui.new_child(UiBuilder::new().max_rect(full).id_salt("phone-splash-inner"));
            sui.set_clip_rect(full);
            if alpha < 1.0 {
                sui.multiply_opacity(alpha);
            }
            sui.painter().rect_filled(full, 0.0, surface);
            if blocking {
                sui.interact(full, egui::Id::new("phone-splash-block"), egui::Sense::click_and_drag());
            }
            let mut bui = sui.new_child(UiBuilder::new().max_rect(full).id_salt("phone-splash-brand"));
            bui.set_clip_rect(full);
            nikgob_md3e::screens::brand::loading(&mut bui);
        });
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
            has_local: false, recording_local: false,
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

        // Open Search tab -> push album -> open player -> open output -> open menu.
        ui.open_search(0.1);
        assert!(ui.search_shown());
        ui.go(Route::Release(ReleaseId::new()), 0.2, &mut out);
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
        assert!(!ui.player.is_open() && ui.nav.depth() == 1);

        // 4. Album pops off Search stack back to Search root.
        assert!(ui.handle_back(None, 0.8, &state, &mut out));
        assert_eq!(ui.nav.depth(), 0);
        assert_eq!(ui.tab(), Tab::Search);

        // 5. Back from Search root returns to Home tab.
        assert!(ui.handle_back(None, 1.0, &state, &mut out));
        assert_eq!(ui.tab(), Tab::Home);
        assert!(!ui.can_go_back());

        // 6. Back at Home root returns false -> OS moves task to back.
        assert!(!ui.handle_back(None, 1.1, &state, &mut out));
    }

    #[test]
    fn downloads_route_loads_wishlist_and_pushes_requested_tab() {
        let mut ui = MobileUi::new();
        let mut out = Vec::new();
        ui.go(Route::Downloads(nikgob_view::DownloadsTab::Wishlist), 0.1, &mut out);
        assert_eq!(ui.nav.top(), Some(&Route::Downloads(nikgob_view::DownloadsTab::Wishlist)));
        assert!(out.contains(&Command::LoadWishlist));
    }

    #[test]
    fn sleep_sheet_and_library_overlays_close_on_back() {
        let mut ui = MobileUi::new();
        let state = ViewState::default();
        let mut out = Vec::new();

        // SleepSheet closes before collapsing player.
        ui.player.open(0.1, &state);
        ui.sleep.open();
        assert!(ui.can_go_back());
        assert!(ui.handle_back(None, 0.2, &state, &mut out));
        assert!(!ui.sleep.is_open());
        assert!(ui.player.is_open());
        assert!(ui.handle_back(None, 0.3, &state, &mut out));
        assert!(!ui.player.is_open());

        // Library overlays (new-playlist dialog & sort sheet) close before leaving Library tab.
        ui.select(Tab::Library, 0.4, &mut out);
        ui.library.open_sort();
        ui.library.open_new_playlist();
        assert!(ui.library.has_overlay());
        assert!(ui.can_go_back());

        // First Back closes the new-playlist dialog while keeping sort sheet open.
        assert!(ui.handle_back(None, 0.5, &state, &mut out));
        assert!(ui.library.has_overlay());
        assert_eq!(ui.tab(), Tab::Library);

        // Second Back closes the sort sheet while staying on Library.
        assert!(ui.handle_back(None, 0.6, &state, &mut out));
        assert!(!ui.library.has_overlay());
        assert_eq!(ui.tab(), Tab::Library);

        // Third Back returns from Library to Home.
        assert!(ui.handle_back(None, 0.7, &state, &mut out));
        assert_eq!(ui.tab(), Tab::Home);
    }

    #[test]
    fn phone_menu_closes_on_back_without_leaving_settings_page() {
        let ctx = Context::default();
        let mut fonts = egui::FontDefinitions::default();
        nikgob_md3e::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        nikgob_md3e::icons::install(&ctx);
        Theme::default().install(&ctx);

        let mut ui = MobileUi::new();
        let mut state = ViewState::default();
        state.home.loading = false;
        state.prefs.name_prompt = false;
        let mut out = Vec::new();
        ui.select(Tab::Settings, 0.0, &mut out);

        let screen = Rect::from_min_size(Pos2::ZERO, vec2(392.0, 852.0));
        let mut t = 0.0;
        let mut step = |events: Vec<egui::Event>, back_pressed: bool| -> (FrameOut, Option<Vec<Rect>>, Tab) {
            t += 0.05;
            let env = MobileEnv {
                back_pressed,
                ..MobileEnv::default()
            };
            let mut fo = FrameOut::default();
            let mut rects = None;
            let mut done = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(t),
                    events,
                    ..Default::default()
                },
                |root| {
                    egui::CentralPanel::default()
                        .frame(egui::Frame::NONE)
                        .show(root, |u| {
                            fo = ui.frame_out(u, &env, &state, &mut out);
                        });
                    rects = nikgob_md3e::components::Menu::item_rects(root, "set-lang-menu");
                },
            );
            done.textures_delta.clear();
            (fo, rects, ui.tab())
        };

        // Settle the initial Settings tab transition, then tap the language picker row.
        for _ in 0..25 {
            step(Vec::new(), false);
        }
        let row_rect = ctx
            .read_response(egui::Id::new("set-lang-row"))
            .expect("language row on settings page")
            .rect;
        let tap = row_rect.center();
        let click = |pos: Pos2, pressed: bool| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        step(vec![egui::Event::PointerMoved(tap)], false);
        step(Vec::new(), false);
        step(vec![click(tap, true)], false);
        step(vec![click(tap, false)], false);
        let (fo, rects, _) = step(Vec::new(), false);

        assert!(fo.can_go_back);
        assert!(
            nikgob_md3e::components::sheet::any_overlay_open(&ctx),
            "language picker menu must open as a tracked bottom sheet on phone"
        );
        let rects = rects.expect("phone menu item rects");
        assert_eq!(rects.len(), nikgob_view::LangPref::ALL.len());
        assert!(rects[0].height() >= 48.0);

        // Press Back: closes only the menu sheet, keeping Settings open.
        let (fo_back, _, tab_after_back) = step(Vec::new(), true);
        assert!(!fo_back.back_unhandled);
        assert_eq!(tab_after_back, Tab::Settings, "Back must dismiss menu without leaving Settings");
        assert!(
            !nikgob_md3e::components::sheet::any_overlay_open(&ctx),
            "menu overlay must be closed after Back"
        );

        // Next Back leaves Settings back to Home.
        let (fo_home, _, tab_after_home) = step(Vec::new(), true);
        assert!(!fo_home.back_unhandled);
        assert_eq!(tab_after_home, Tab::Home);
    }

    #[test]
    fn phone_handoff_capsule_and_snackbar_do_not_overlap() {
        use nikgob_view::{MeshKind, MeshNodeView, MeshPlaying, MeshScope, Status, Toast, ToastKind};
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(392.0, 852.0));
        let insets = SafeInsets { top: 44.0, bottom: 24.0, ime_bottom: 0.0 };

        for (with_track, on_detail) in [(true, false), (false, false), (true, true), (false, true)] {
            let ctx = Context::default();
            let mut fonts = egui::FontDefinitions::default();
            nikgob_md3e::typography::install_fonts(&mut fonts);
            ctx.set_fonts(fonts);
            nikgob_md3e::icons::install(&ctx);
            Theme::default().install(&ctx);

            let mut ui = MobileUi::new();
            let mut state = ViewState::default();
            state.home.loading = false;
            state.prefs.name_prompt = false;
            state.mesh.nodes = vec![MeshNodeView {
                id: "pc-1".into(),
                name: "Desktop".into(),
                kind: MeshKind::Pc,
                scope: MeshScope::Owner,
                online: true,
                playing: Some(MeshPlaying {
                    title: "Звезда по имени Солнце".into(),
                    artists: vec!["Кино".into()],
                    paused: false,
                    at_ms: 100,
                    ..MeshPlaying::default()
                }),
                ..MeshNodeView::default()
            }];
            state.toasts.push(Toast {
                id: 1,
                text: "Добавлено в Любимые".into(),
                action: None,
                open: None,
                at: std::time::Instant::now(),
                kind: ToastKind::Success,
                long: false,
                again: 0,
            });
            if with_track {
                state.player.current = Some(dummy_track());
                state.player.status = Status::Paused;
            }
            let mut out = Vec::new();
            if on_detail {
                ui.go(Route::Release(ReleaseId::new()), 0.0, &mut out);
            }

            let env = MobileEnv { insets, ..MobileEnv::default() };
            let mut t = 0.0;
            let mut last = egui::FullOutput::default();
            for _ in 0..30 {
                t += 0.05;
                last = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        time: Some(t),
                        ..Default::default()
                    },
                    |root| {
                        egui::CentralPanel::default()
                            .frame(egui::Frame::NONE)
                            .show(root, |u| {
                                ui.frame_out(u, &env, &state, &mut out);
                            });
                    },
                );
                last.textures_delta.clear();
            }

            let handoff_rect = ctx
                .read_response(egui::Id::new("phone-handoff").with("tap"))
                .expect("handoff capsule rect")
                .rect;
            assert!(
                handoff_rect.left() >= screen.left() && handoff_rect.right() <= screen.right(),
                "with_track={with_track} detail={on_detail}: handoff outside horizontal bounds: {handoff_rect:?}"
            );
            assert!(
                handoff_rect.bottom() <= screen.bottom() - insets.bottom,
                "with_track={with_track} detail={on_detail}: handoff intrudes into gesture inset: {handoff_rect:?}"
            );

            // Find the rendered toast text and verify it sits cleanly above the handoff capsule.
            let toast_y = last
                .shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Text(txt) if txt.galley.text().contains("Добавлено в Любимые") => {
                        Some(txt.pos.y + txt.galley.size().y)
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("with_track={with_track} detail={on_detail}: toast not drawn"));
            assert!(
                toast_y <= handoff_rect.top(),
                "with_track={with_track} detail={on_detail}: toast bottom {toast_y:.1} overlaps handoff top {:.1}",
                handoff_rect.top()
            );

            // Tapping the capsule emits OutputPull and dismisses it.
            let tap = pos2(handoff_rect.left() + 48.0, handoff_rect.center().y);
            out.clear();
            for ev in [
                vec![egui::Event::PointerMoved(tap)],
                vec![egui::Event::PointerButton {
                    pos: tap,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                }],
                vec![egui::Event::PointerButton {
                    pos: tap,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                }],
            ] {
                t += 0.05;
                let mut done = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), time: Some(t), events: ev, ..Default::default() },
                    |root| {
                        egui::CentralPanel::default()
                            .frame(egui::Frame::NONE)
                            .show(root, |u| {
                                ui.frame_out(u, &env, &state, &mut out);
                            });
                    },
                );
                done.textures_delta.clear();
            }
            assert!(
                out.contains(&Command::OutputPull { node_id: "pc-1".into() }),
                "with_track={with_track} detail={on_detail}: tap should emit OutputPull, got {out:?}"
            );
        }
    }
}
