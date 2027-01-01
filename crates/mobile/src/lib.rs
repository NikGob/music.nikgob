//! The phone app's interface: one column under the thumb, four default
//! destinations in the navigation bar (Главная, Библиотека, Mesh, Настройки),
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
mod downloads;
pub mod fonts;
mod gesture;
mod history;
mod home;
#[cfg(feature = "host")]
pub mod host;
mod library;
mod karaoke;
mod mcp_pair;
mod menu;
mod mesh;
mod nav;
mod onboarding;
mod output;
mod pair;
mod parts;
mod player;
mod queue;
mod rows;
mod search;
mod settings;
mod sheets;
mod text;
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
pub(crate) use pair as tv_pair;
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
pub(crate) fn scroll(
    ui: &Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    reset: bool,
) -> egui::ScrollArea {
    scroll_drag(ui, id, reset, true)
}

/// Like [`scroll`], allowing callers to pause touch dragging while an inner
/// horizontal shelf, sheet drag, or reorder owns the gesture.
pub(crate) fn scroll_drag(
    ui: &Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    reset: bool,
    drag: bool,
) -> egui::ScrollArea {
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

// The phone host shows one snackbar, 42 dp on one line or 56 dp on two.
const SNACK_HEIGHT: f32 = 56.0;
const SNACK_GAP: f32 = 16.0;
const SNACK_TOP_GAP: f32 = 8.0;

#[derive(Clone, Copy)]
struct SnackSlot {
    top: f32,
    bottom: f32,
}

impl SnackSlot {
    fn bottom_inset(self, screen: Rect) -> f32 {
        screen.bottom() - self.bottom
    }

    fn correction(self, rect: Rect) -> f32 {
        let last = (self.bottom - rect.height()).max(self.top);
        rect.top().clamp(self.top, last) - rect.top()
    }
}

/// Keep the entire two-line bar in the safe area. While dragging the player,
/// use the space above its moving header as soon as the bar fits there.
fn snack_slot(
    screen: Rect,
    ins: SafeInsets,
    content_bottom: f32,
    chrome: [Option<Rect>; 3],
    expanded: bool,
    header: Option<Rect>,
    overlay: bool,
) -> SnackSlot {
    let safe_top = screen.top() + ins.top + SNACK_TOP_GAP;
    let safe_bottom = screen.bottom() - ins.bottom.max(ins.ime_bottom);
    if overlay || expanded {
        let mut top = safe_top;
        if !overlay
            && let Some(h) = header
            && h.top() < safe_top + SNACK_HEIGHT + SNACK_TOP_GAP
        {
            top = h.bottom() + SNACK_TOP_GAP;
        }
        let top = top
            .min(safe_bottom - SNACK_HEIGHT - SNACK_TOP_GAP)
            .max(safe_top);
        return SnackSlot {
            top,
            bottom: top + SNACK_HEIGHT,
        };
    }
    let mut floor = content_bottom.min(safe_bottom);
    if ins.ime_bottom <= 0.0 {
        for r in chrome.into_iter().flatten() {
            floor = floor.min(r.top());
        }
    }
    let bottom = (floor - SNACK_GAP).max(safe_top + SNACK_HEIGHT);
    SnackSlot {
        top: bottom - SNACK_HEIGHT,
        bottom,
    }
}

/// The shared host adds a rise on entry and springs between anchors.
/// Constrain the transformed area as well, so painting and hits stay together.
fn keep_snack_in_slot(
    ctx: &Context,
    state: &ViewState,
    slot: SnackSlot,
    previous: Option<egui::Id>,
) -> Option<egui::Id> {
    let host = egui::Id::new("toasts");
    // The host keeps drawing the outgoing bar after dismissing its toast.
    let bar = state
        .toasts
        .iter()
        .map(|t| host.with(("bar", t.id)))
        .chain(previous)
        .find_map(|id| ctx.read_response(id))?;
    let mut transform = ctx
        .layer_transform_to_global(bar.layer_id)
        .unwrap_or_default();
    let delta = slot.correction(transform * bar.rect);
    if delta.abs() > 0.01 {
        transform.translation.y += delta;
        ctx.set_transform_layer(bar.layer_id, transform);
    }
    Some(bar.id)
}

/// Player drags and edge swipes read raw presses outside egui's hit testing.
fn over_snackbar(ctx: &Context, pos: Pos2) -> bool {
    ctx.layer_id_at(pos)
        .is_some_and(|layer| layer.order == egui::Order::Debug)
}

/// Minimum hold time (seconds) once the full-screen startup splash is shown.
const SPLASH_MIN_S: f64 = 0.35;
/// Crossfade-out duration (seconds) revealing Home + NavBar once loaded.
const SPLASH_FADE_S: f64 = 0.26;

/// The phone's interface and what it keeps between frames.
pub struct MobileUi {
    shell: PhonePages,
    snackbar: Option<egui::Id>,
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
    downloads: downloads::Downloads,
    search: search::Search,
    player: player::Player,
    queue: queue::QueueSheet,
    menu: menu::TrackMenu,
    output: output::OutputSheet,
    sleep: sheets::SleepSheet,
    lyrics_sheet: sheets::LyricsSheet,
    karaoke: karaoke::KaraokeSheet,
    tv_pair: tv_pair::TvPairSheet,
    mesh: mesh::MeshPage,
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
            snackbar: None,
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
            downloads: downloads::Downloads::default(),
            search: search::Search::default(),
            player: player::Player::default(),
            queue: queue::QueueSheet::default(),
            menu: menu::TrackMenu::default(),
            output: output::OutputSheet::default(),
            sleep: sheets::SleepSheet::default(),
            lyrics_sheet: sheets::LyricsSheet::default(),
            karaoke: karaoke::KaraokeSheet::default(),
            tv_pair: tv_pair::TvPairSheet::default(),
            mesh: mesh::MeshPage::default(),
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
        self.library.close_all_overlays();
        self.settings.close_dialog();
        if self.nav.tab() != Tab::Search {
            self.prev_tab = self.nav.tab();
        }
        self.nav.select(Tab::Search, now);
        self.search.focus = true;
    }

    fn open_karaoke(&mut self, state: &ViewState, out: &mut Vec<Command>) {
        let activating = !state.karaoke.active && state.player.current.is_some();
        if activating {
            out.push(Command::KaraokeToggle);
        }
        self.karaoke.open_activating(activating);
    }

    /// Cancels any active touch gesture (e.g. when Android sends the activity
    /// into Recents / background mid-swipe) so no sheet stays stuck mid-air.
    pub fn cancel_gestures(&mut self, ctx: &Context, state: &ViewState) {
        self.player.cancel_drag(anim::now(ctx), state);
        self.queue_external_drag = false;
        self.queue.cancel_drag(ctx);
        self.menu.cancel_drag(ctx);
        self.lyrics_sheet.cancel_drag(ctx);
        self.karaoke.cancel_drag(ctx);
        self.sleep.cancel_drag();
        nikgob_md3e::components::sheet::cancel_sheet_drags(ctx);
    }

    fn library_overlay_open(&self) -> bool {
        self.nav.tab() == Tab::Library && self.nav.depth() == 0 && self.library.has_overlay()
    }

    fn settings_dialog_open(&self) -> bool {
        self.nav.tab() == Tab::Settings && self.nav.depth() == 0 && self.settings.has_dialog()
    }

    /// Global overlays painted after `self.page`, which safely block page
    /// scrolling and clicks without interfering with page-local bottom sheets.
    fn global_overlay_open(&self, ctx: &Context) -> bool {
        (self.queue.is_open() && !self.queue_external_drag)
            || self.menu.is_open()
            || self.output.is_open()
            || self.sleep.is_open()
            || self.lyrics_sheet.is_open()
            || self.karaoke.is_open()
            || self.tv_pair.is_open()
            || self.mesh.has_overlay()
            || self.shell.has_overlay(ctx)
            || nikgob_md3e::screens::mcp_pair_dialog::is_open(ctx)
    }

    fn has_modal(&self) -> bool {
        self.settings_dialog_open()
            || self.tv_pair.is_open()
            || self.mesh.has_overlay()
            || self.library_overlay_open()
            || self.lyrics_sheet.is_open()
            || self.karaoke.is_open()
            || self.sleep.is_open()
            || self.menu.is_open()
            || self.output.is_open()
    }

    fn overlay_visible(&self, ctx: &Context) -> bool {
        let now = anim::now(ctx);
        self.has_modal()
            || self.queue.is_visible(now)
            || self.menu.is_visible(now)
            || self.lyrics_sheet.is_visible(now)
            || self.karaoke.is_visible(now)
            || self.shell.has_overlay(ctx)
            || nikgob_md3e::components::sheet::any_overlay_visible(ctx)
    }

    /// True while a back gesture can close a sheet, collapse the player, pop a
    /// page or return from another tab to Главная.
    pub fn can_go_back(&self) -> bool {
        self.has_modal()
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
        if self.nav.tab() == Tab::Search
            && self.prev_tab != Tab::Search
            && self.prev_tab != Tab::Home
        {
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
    fn handle_back(
        &mut self,
        ctx: Option<&Context>,
        now: f64,
        state: &ViewState,
        out: &mut Vec<Command>,
    ) -> bool {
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
        if self.settings_dialog_open() {
            self.settings.close_dialog();
            true
        } else if self.tv_pair.is_open() {
            self.tv_pair.back(state, out)
        } else if self.mesh.close_overlay(state, out) {
            true
        } else if self.library_overlay_open() {
            self.library.close_overlay();
            true
        } else if self.lyrics_sheet.is_open() {
            self.lyrics_sheet.close();
            true
        } else if self.karaoke.is_open() {
            self.karaoke.close();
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
    /// `tab:home|library|mesh|settings|search`, `search:text` (Поиск with that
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
    pub fn shot_step(
        &mut self,
        ctx: &Context,
        verb: &str,
        arg: &str,
        state: &ViewState,
        out: &mut Vec<Command>,
    ) -> Option<u32> {
        let now = anim::now(ctx);
        let wait = match verb {
            "tab" => {
                self.player.close(now, state);
                match arg {
                    "search" => self.open_search(now),
                    "library" => self.select(Tab::Library, now, out),
                    "mesh" | "devices" => self.select(Tab::Mesh, now, out),
                    "settings" => {
                        self.select(Tab::Settings, now, out);
                        self.settings.close_all_subs();
                    }
                    _ => self.select(Tab::Home, now, out),
                }
                30
            }
            "settings" if matches!(arg, "mesh" | "devices") => {
                self.player.close(now, state);
                self.select(Tab::Mesh, now, out);
                30
            }
            "settings" => {
                self.player.close(now, state);
                self.select(Tab::Settings, now, out);
                match settings::SubPage::from_shot_arg(arg) {
                    Some(sub) => self.settings.open_sub(sub),
                    None => {
                        self.settings.close_all_subs();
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
                    out.push(Command::LoadTracks {
                        offset: 0,
                        limit: 200,
                        sort: state.library.track_sort,
                    });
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
                arg.parse().unwrap_or(60)
            }
            "lyrics_fs" => {
                if state.player.current.is_some() {
                    self.player.open(now, state);
                    self.player.lyrics = true;
                    self.player.lyrics_fullscreen = true;
                }
                arg.parse().unwrap_or(60)
            }
            "mesh_add" => {
                self.player.close(now, state);
                self.select(Tab::Mesh, now, out);
                nikgob_md3e::screens::tv_pair_dialog::request_open_add_device(ctx);
                arg.parse().unwrap_or(40)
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
            "karaoke" => {
                self.open_karaoke(state, out);
                45
            }
            "downloads" => {
                self.player.close(now, state);
                self.go(
                    Route::Downloads(nikgob_view::DownloadsTab::Active),
                    now,
                    out,
                );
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
                let r = state
                    .library
                    .releases
                    .iter()
                    .find(|r| arg.is_empty() || r.title == arg);
                if let Some(r) = r {
                    self.go(Route::Release(r.id), now, out);
                }
                30
            }
            "artist" => {
                let a = state
                    .library
                    .artists
                    .iter()
                    .find(|a| a.name == arg)
                    .or(state.library.artists.first());
                if let Some(a) = a {
                    self.go(Route::Artist(a.id), now, out);
                }
                30
            }
            "playlist" => {
                let p = state
                    .library
                    .playlists
                    .iter()
                    .find(|p| !p.pinned && (arg.is_empty() || p.name == arg));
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
                self.settings.close_all_subs();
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
            Some(Route::Artist(_)) => state.artist.as_ref().and_then(|a| {
                a.popular_tracks
                    .iter()
                    .find_map(|t| match t {
                        nikgob_view::SearchTrack::Library(r) => Some(r),
                        nikgob_view::SearchTrack::Stream(_) => None,
                    })
                    .or_else(|| a.top_tracks.first())
            }),
            _ => None,
        };
        let here = top.clone().unwrap_or(Route::Home);
        page.or(state.library.tracks.first())
            .map(|t| (t.clone(), here))
            .or_else(|| {
                state
                    .player
                    .current
                    .clone()
                    .map(|t| (t, state.player.context_page.clone().unwrap_or(Route::Home)))
            })
    }

    /// Draws one frame over the whole of `ui` (the phone's screen) and
    /// pushes what the user asked for to `out`.
    pub fn frame(
        &mut self,
        ui: &mut Ui,
        env: &MobileEnv,
        state: &ViewState,
        out: &mut Vec<Command>,
    ) {
        let _ = self.frame_out(ui, env, state, out);
    }

    /// Draws one frame over the whole of `ui` and returns what the mobile OS
    /// shell should mirror (IME, status-bar tint, wake lock, predictive back).
    pub fn frame_out(
        &mut self,
        ui: &mut Ui,
        env: &MobileEnv,
        state: &ViewState,
        out: &mut Vec<Command>,
    ) -> FrameOut {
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
            if !state.home.loading
                && (now - started) >= SPLASH_MIN_S
                && self.splash_done_at.is_none()
            {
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
            let back_unhandled = env.back_pressed
                && !splash_blocking
                && !nikgob_md3e::screens::mcp_pair_dialog::close(&ctx, out)
                && !self.tv_pair.back(state, out)
                && !self.onboarding.handle_back(now);
            let po = self.onboarding.show(ui, full, env.insets, state, out);
            // A scanned invitation can be the very first launch of the app.
            let copied = self.tv_pair.show(&ctx, state, out);
            mcp_pair::overlay(&ctx, state, out);
            let mcp_open = nikgob_md3e::screens::mcp_pair_dialog::is_open(&ctx);
            let slot = snack_slot(
                full,
                env.insets,
                full.bottom() - env.insets.bottom.max(env.insets.ime_bottom),
                [None, None, None],
                false,
                None,
                self.tv_pair.is_open() || mcp_open,
            );
            // Onboarding asks for a name on its final step. Keep the shared
            // snackbars available without opening the desktop prompt.
            if state.prefs.name_prompt {
                let mut masked = state.clone();
                masked.prefs.name_prompt = false;
                self.shell.overlays(&ctx, &masked, full, slot.bottom_inset(full), out);
            } else {
                self.shell.overlays(&ctx, state, full, slot.bottom_inset(full), out);
            }
            self.snackbar = keep_snack_in_slot(&ctx, state, slot, self.snackbar);
            if splash_alpha > 0.001 {
                paint_splash(&ctx, full, s.surface, splash_alpha, splash_blocking);
            }
            return FrameOut {
                back_unhandled,
                can_go_back: mcp_open
                    || self.tv_pair.is_open()
                    || self.onboarding.can_go_back(),
                wants_keyboard: ctx.egui_wants_keyboard_input(),
                light_status_bar: !Theme::get(&ctx).dark,
                keep_screen_on: false,
                open_url: po.open_url,
                copy_text: copied.or(po.copy_text),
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
            let shown = anim::fraction(
                &ctx,
                egui::Id::new("phone-nav-room"),
                if hides_bar { 0.0 } else { 1.0 },
                theme.motion.default_spatial,
            );
            let bar_h = NAV_H + ins.bottom;
            let room = bar_room(ins.bottom, shown);
            let bar_top = full.bottom() - bar_h * shown + bar_h * k;
            let mini_rest_bottom = full.bottom() - room - player::MINI_GAP;
            let mini_bottom = mini_rest_bottom + bar_h * k;
            let mini_space = if has_track && !keyboard {
                player::MINI_H + player::MINI_GAP + 8.0
            } else {
                0.0
            };
            let content_bottom = if keyboard {
                full.bottom() - ins.ime_bottom
            } else {
                full.bottom() - room
            };
            let content = Rect::from_min_max(
                full.min,
                pos2(full.right(), content_bottom.max(full.top() + 1.0)),
            );
            let mini = Rect::from_min_size(
                pos2(
                    full.left() + player::MINI_MARGIN,
                    mini_bottom - player::MINI_H,
                ),
                vec2(
                    (full.width() - 2.0 * player::MINI_MARGIN).max(1.0),
                    player::MINI_H,
                ),
            );
            let mini_rest = Rect::from_min_size(
                pos2(
                    full.left() + player::MINI_MARGIN,
                    mini_rest_bottom - player::MINI_H,
                ),
                vec2(
                    (full.width() - 2.0 * player::MINI_MARGIN).max(1.0),
                    player::MINI_H,
                ),
            );
            (
                bar_h,
                bar_top,
                content_bottom,
                mini_space,
                content,
                mini,
                mini_rest,
            )
        };
        let is_detail = |r: Option<&Route>| {
            matches!(
                r,
                Some(
                    Route::Release(_)
                        | Route::Playlist(_)
                        | Route::Artist(_)
                        | Route::Stream(_)
                        | Route::Mix { .. }
                )
            )
        };
        let search_in_bar = state.prefs.mobile_search_in_bar;
        let hides_bar =
            is_detail(self.nav.top()) || (!search_in_bar && self.nav.tab() == Tab::Search);
        let (
            bar_h,
            mut bar_top,
            mut content_bottom,
            mut mini_space,
            mut content,
            mut mini,
            mut mini_rest,
        ) = layout(hides_bar);
        // Another device plays while nothing plays here: the capsule over the
        // mini player (or the navigation bar) that picks its music up, while
        // nothing covers that place.
        let handoff_wanted = !keyboard
            && k < 0.01
            && !self.player.is_open()
            && !self.player.mini_drag_active()
            && !self.overlay_visible(&ctx)
            && !splash_blocking;
        let handoff = output::Handoff::frame(
            &ctx,
            nikgob_md3e::screens::handoff_visible(&ctx, state),
            handoff_wanted,
        );
        let handoff_room = handoff.room();
        let (handoff_left, handoff_right) = (
            full.left() + player::MINI_MARGIN,
            full.right() - player::MINI_MARGIN,
        );
        let handoff_floor = |bar_top: f32, mini: Rect| {
            if has_track {
                mini.top()
            } else {
                bar_top.min(full.bottom() - ins.bottom)
            }
        };

        // Under a player open all the way nothing else is laid out.
        // While a full-player swipe-down is active, keep the underlying page
        // visible as it reveals, but block touch drags and accidental clicks
        // from leaking into the page, nav bar, or mini-player behind it.
        let player_blocking = self.player.full_drag_active() || k > 0.25;
        let snack_visible = !state.toasts.is_empty() || self.snackbar.is_some();
        let toast_press = ctx
            .input(|i| i.pointer.press_origin())
            .is_some_and(|p| over_snackbar(&ctx, p));
        let mut handoff_rect = None;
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
            let overlay_open_pre = self.overlay_visible(&ctx) || splash_blocking;
            let pointer_in_mini_pre = has_track
                && !keyboard
                && k < 0.25
                && !overlay_open_pre
                && ctx.input(|i| {
                    (i.pointer.primary_down() || i.pointer.primary_pressed())
                        && i.pointer
                            .press_origin()
                            .or(i.pointer.interact_pos())
                            .is_some_and(|p| mini.contains(p))
                });
            let mini_blocking_pre = self.player.mini_drag_active() || pointer_in_mini_pre;
            let edge = gesture::edge_back(
                &ctx,
                content,
                egui::Id::new("phone-edge"),
                can_back
                    && !self.player.is_open()
                    && !player_blocking
                    && !mini_blocking_pre
                    && !overlay_open_pre
                    && !toast_press,
            );
            if edge.back {
                if !self.page_back(now) && self.nav.tab() == Tab::Search {
                    self.select(Tab::Home, now, out);
                }
                let hides_bar =
                    is_detail(self.nav.top()) || (!search_in_bar && self.nav.tab() == Tab::Search);
                (
                    _,
                    bar_top,
                    content_bottom,
                    mini_space,
                    content,
                    mini,
                    mini_rest,
                ) = layout(hides_bar);
            }
            let bar_rect =
                Rect::from_min_size(pos2(full.left(), bar_top), vec2(full.width(), bar_h));
            nikgob_md3e::clear_occluded_rects(&ctx);
            if !keyboard && k < 0.25 {
                handoff_rect =
                    handoff.rect(handoff_left, handoff_right, handoff_floor(bar_top, mini));
                if !overlay_open_pre {
                    if has_track {
                        nikgob_md3e::add_occluded_rect(&ctx, mini);
                    }
                    nikgob_md3e::add_occluded_rect(&ctx, bar_rect);
                    if let Some(r) = handoff_rect {
                        nikgob_md3e::add_occluded_rect(&ctx, r);
                    }
                }
            }
            let pointer_in_mini = has_track
                && !keyboard
                && k < 0.25
                && !overlay_open_pre
                && ctx.input(|i| {
                    (i.pointer.primary_down() || i.pointer.primary_pressed())
                        && i.pointer
                            .press_origin()
                            .or(i.pointer.interact_pos())
                            .is_some_and(|p| mini.contains(p))
                });
            let mini_blocking = self.player.mini_drag_active() || pointer_in_mini;
            if mini_blocking {
                nikgob_md3e::set_control_drag(&ctx);
            }
            let page_blocking = player_blocking
                || mini_blocking
                || self.global_overlay_open(&ctx)
                || splash_blocking
                || toast_press;
            let reset = std::mem::take(&mut self.reset_scroll);
            let (dx, alpha) = self.transition(&ctx, now, content.width());
            let page_rect = content.translate(vec2(dx + edge.offset, 0.0));
            // Let the last row scroll completely above even a persistent two-line notification.
            let toast_pad = if snack_visible && !overlay_open_pre {
                SNACK_HEIGHT + SNACK_GAP
            } else {
                0.0
            };
            let frame = PageFrame {
                rect: page_rect,
                top: ins.top,
                bottom_pad: mini_space + handoff_room + toast_pad,
                reset,
            };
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
            || self.has_modal()
            || self.shell.has_overlay(&ctx)
            || nikgob_md3e::components::sheet::any_overlay_open(&ctx)
            || splash_blocking;
        let po = self
            .player
            .full(ui, full, mini_rest, env, overlay_open, state, out);
        // Paint the sliding bottom navigation bar and fading mini-player over
        // the descending full-player transition so the nav bar rises cleanly
        // over the bottom edge while the player dissolves into the mini capsule.
        if (k < 0.999 || self.player.mini_drag_active()) && !keyboard {
            let bar_rect =
                Rect::from_min_size(pos2(full.left(), bar_top), vec2(full.width(), bar_h));
            let tabs = Tab::bar(search_in_bar);
            let items: Vec<NavBarItem<'_>> = tabs
                .iter()
                .map(|t| NavBarItem {
                    icon: t.icon(),
                    label: t.label(),
                    badge: None,
                })
                .collect();
            let selected = tabs.iter().position(|&t| t == self.nav.tab());
            if let Some(i) = NavBar::new("phone-nav", &items)
                .selected(selected)
                .bottom_inset(ins.bottom)
                .show(ui, bar_rect)
                && !player_blocking
                && !self.player.mini_drag_active()
                && !splash_blocking
            {
                self.select(tabs[i], now, out);
            }
            if has_track && !splash_blocking {
                let gesture_floor = full.bottom() - ins.bottom.max(16.0);
                self.player
                    .mini(ui, mini, mini.top() - full.top(), gesture_floor, state, out);
            }
            if !splash_blocking {
                handoff.show(
                    ui,
                    handoff_left,
                    handoff_right,
                    handoff_floor(bar_top, mini),
                    out,
                );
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
                if std::mem::take(&mut self.queue_external_drag) {
                    self.queue.cancel_drag(&ctx);
                }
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
        if po.karaoke {
            self.open_karaoke(state, out);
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
        let sheet_top = full.top()
            + ins.top
            + if snack_visible {
                SNACK_HEIGHT + 2.0 * SNACK_TOP_GAP
            } else {
                0.0
            };
        if let Some((t, here)) = self.queue.show(&ctx, state, sheet_top, out) {
            self.menu.open(t, here);
        }
        match self.menu.show(&ctx, &mut self.shell, state, sheet_top, out) {
            menu::TrackMenuOut::Nav(r) => {
                self.queue.close(&ctx);
                self.player.close(now, state);
                self.go(r, now, out);
            }
            menu::TrackMenuOut::OpenKaraoke => self.open_karaoke(state, out),
            menu::TrackMenuOut::None => {}
        }
        if self.output.show(&ctx, state, out) {
            self.player.close(now, state);
            self.go(Route::Devices, now, out);
        }
        self.sleep.show(&ctx, state, out);
        self.mesh.show_overlays(&ctx, state, out);
        let tv_copy_text = self.tv_pair.show(&ctx, state, out);
        match self.lyrics_sheet.show(&ctx, state, sheet_top, out) {
            sheets::LyricsSheetAction::OpenSettings => {
                self.player.close(now, state);
                self.select(Tab::Settings, now, out);
                self.settings.open_sub(settings::SubPage::Lyrics);
            }
            sheets::LyricsSheetAction::OpenKaraoke => self.open_karaoke(state, out),
            sheets::LyricsSheetAction::None => {}
        }
        match self.karaoke.show(&ctx, state, sheet_top, out) {
            karaoke::KaraokeSheetAction::OpenMesh => {
                self.player.close(now, state);
                self.select(Tab::Mesh, now, out);
            }
            karaoke::KaraokeSheetAction::None => {}
        }
        mcp_pair::overlay(&ctx, state, out);
        let overlay_visible = self.overlay_visible(&ctx);
        let slot = snack_slot(
            full,
            ins,
            content_bottom,
            [has_track.then_some(mini_rest), handoff_rect, None],
            self.player.is_open() || self.player.expand(now) > 0.25 || po.header.is_some(),
            po.header,
            overlay_visible,
        );
        if let Some(r) = self
            .shell
            .overlays(&ctx, state, full, slot.bottom_inset(full), out)
        {
            self.player.close(now, state);
            self.go(r, now, out);
        }
        self.snackbar = keep_snack_in_slot(&ctx, state, slot, self.snackbar);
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
            keep_screen_on: self.player.is_open()
                && self.player.lyrics
                && state.player.status == Status::Playing,
            open_url: page_open_url,
            copy_text: tv_copy_text.or(page_copy_text),
        }
    }

    /// The page on screen's offset and opacity while it comes in: from the
    /// side it was pushed from (or back from), or fading through on another
    /// destination; the default spatial spring.
    fn transition(&self, ctx: &egui::Context, now: f64, width: f32) -> (f32, f32) {
        let Some(c) = self.nav.change() else {
            return (0.0, 1.0);
        };
        let t = (now - c.at) as f32;
        if t >= 1.0 {
            return (0.0, 1.0);
        }
        ctx.request_repaint();
        let theme = Theme::get(ctx);
        let (x, _) = theme.motion.default_spatial.solve(1.0, 0.0, t);
        let (e, _) = theme.motion.default_effects.solve(1.0, 0.0, t);
        let shift = if theme.reduced_motion {
            0.0
        } else {
            c.dir * (width * 0.12).min(48.0) * x
        };
        (shift, (1.0 - e).clamp(0.0, 1.0))
    }

    /// The page of the destination's top.
    fn page(
        &mut self,
        ui: &mut Ui,
        frame: PageFrame,
        state: &ViewState,
        out: &mut Vec<Command>,
    ) -> PageOut {
        let top = self.nav.top().cloned();
        match (self.nav.tab(), top) {
            (Tab::Home, None) => {
                home::show(ui, frame, &mut self.shell, &mut self.worlds, state, out)
            }
            (Tab::Search, None) => self.search.show(ui, frame, state, out),
            (Tab::Library, None) => self.library.show(ui, frame, state, out),
            (Tab::Mesh, None) | (_, Some(Route::Devices)) => self.mesh.show(ui, frame, state, out),
            (Tab::Settings, None) => self.settings.show(ui, frame, state, out),
            (_, Some(Route::Release(id))) => detail::album(ui, frame, id, state, out),
            (_, Some(Route::Playlist(id))) => detail::playlist(ui, frame, id, state, out),
            (_, Some(Route::Artist(id))) => detail::artist(ui, frame, id, state, out),
            (_, Some(Route::Stream(page))) => detail::stream(ui, frame, &page, state, out),
            (_, Some(Route::Mix { key, world })) => {
                detail::mix(ui, frame, key, world.as_deref(), state, out)
            }
            (_, Some(Route::History)) => history::show(ui, frame, state, out),
            (_, Some(Route::Downloads(_))) => self.downloads.show(ui, frame, state, out),
            (_, Some(Route::Settings)) => self.settings.show(ui, frame, state, out),
            (_, Some(route)) => PageOut::nav(self.desktop_page(ui, frame, &route, state, out)),
        }
    }

    /// A page the phone has no layout of its own for, as the desktop draws
    /// it, under a bar with ← when it is one of the stack's.
    fn desktop_page(
        &mut self,
        ui: &mut Ui,
        frame: PageFrame,
        route: &Route,
        state: &ViewState,
        out: &mut Vec<Command>,
    ) -> Option<Route> {
        let top = frame.rect.top() + frame.top;
        let bar = Rect::from_min_size(pos2(frame.rect.left() + 4.0, top + 4.0), vec2(48.0, 48.0));
        if crate::parts::put(
            ui,
            bar,
            nikgob_md3e::components::IconButton::new(Icon::ArrowBack).id_salt("phone-page-back"),
        )
        .clicked()
        {
            self.nav.back(anim::now(ui.ctx()));
            return None;
        }
        let top = top + 56.0;
        let right = frame.rect.right() - 16.0;
        let rect = Rect::from_min_max(
            Pos2::new(frame.rect.left() + 16.0, top),
            Pos2::new(right, frame.rect.bottom()),
        );
        let mut cui = ui.new_child(
            UiBuilder::new()
                .max_rect(rect)
                .id_salt(("desktop-page", format!("{route:?}"))),
        );
        self.shell
            .page(&mut cui, route, state, 16.0 + frame.bottom_pad, out)
    }

    /// Opens `route` where it belongs and asks for what it shows.
    fn go(&mut self, route: Route, now: f64, out: &mut Vec<Command>) {
        self.library.close_all_overlays();
        self.settings.close_dialog();
        if let Route::Downloads(tab) = route {
            self.downloads.set_tab(tab);
        }
        if let Some(c) = nav::load_for(&route) {
            out.push(c);
        }
        match self.nav.open(route, now) {
            Opened::Library(chip) => {
                self.library.set_tab(chip);
            }
            Opened::Tab(tab) => self.prev_tab = tab,
            Opened::Pushed | Opened::Same => {}
        }
    }

    /// A tap on a destination of the bar.
    fn select(&mut self, tab: Tab, now: f64, out: &mut Vec<Command>) {
        self.library.close_all_overlays();
        self.settings.close_dialog();
        if tab != Tab::Search {
            self.prev_tab = tab;
        }
        let re_tap = self.nav.select(tab, now);
        if re_tap {
            self.reset_scroll = true;
            if tab == Tab::Settings {
                self.settings.close_all_subs();
            }
        }
        if tab == Tab::Search && self.nav.depth() == 0 {
            self.search.focus = true;
        }
        match tab {
            Tab::Home => out.push(Command::LoadHome),
            Tab::Library => out.push(Command::LoadLibrary),
            Tab::Search | Tab::Mesh | Tab::Settings => {}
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
            let mut sui = ui.new_child(
                UiBuilder::new()
                    .max_rect(full)
                    .id_salt("phone-splash-inner"),
            );
            sui.set_clip_rect(full);
            if alpha < 1.0 {
                sui.multiply_opacity(alpha);
            }
            sui.painter().rect_filled(full, 0.0, surface);
            if blocking {
                sui.interact(
                    full,
                    egui::Id::new("phone-splash-block"),
                    egui::Sense::click_and_drag(),
                );
            }
            let mut bui = sui.new_child(
                UiBuilder::new()
                    .max_rect(full)
                    .id_salt("phone-splash-brand"),
            );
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
            has_local: false,
            recording_local: false,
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
        assert_eq!(
            bar_room(16.0, 0.0),
            16.0,
            "a page without the bar keeps its gesture inset"
        );
        assert_eq!(bar_room(0.0, 1.0), NAV_H);
        // Half-way there the room is half the bar's height above the inset.
        assert_eq!(bar_room(16.0, 0.5), NAV_H * 0.5 + 16.0);
    }

    #[test]
    fn page_snackbar_clears_the_highest_visible_surface() {
        let screen = Rect::from_min_size(pos2(4.0, 20.0), vec2(360.0, 800.0));
        let ins = SafeInsets {
            top: 28.0,
            bottom: 24.0,
            ime_bottom: 0.0,
        };
        for shown in [0.0, 0.5, 1.0] {
            let floor = screen.bottom() - bar_room(ins.bottom, shown);
            let mini = Rect::from_min_size(
                pos2(16.0, floor - player::MINI_GAP - player::MINI_H),
                vec2(336.0, player::MINI_H),
            );
            let handoff = Rect::from_min_size(
                pos2(16.0, mini.top() - output::HANDOFF_GAP - output::HANDOFF_H),
                vec2(336.0, output::HANDOFF_H),
            );
            let banner = Rect::from_min_size(pos2(16.0, handoff.top() - 114.0), vec2(336.0, 104.0));
            for (chrome, edge) in [
                ([None; 3], floor),
                ([Some(mini), None, None], mini.top()),
                ([Some(mini), Some(handoff), None], handoff.top()),
                ([None, Some(handoff), None], handoff.top()),
                ([None, None, Some(banner)], banner.top()),
                ([Some(mini), Some(handoff), Some(banner)], banner.top()),
            ] {
                let slot = snack_slot(screen, ins, floor, chrome, false, None, false);
                assert_eq!(screen.bottom() - slot.bottom_inset(screen), edge - 16.0);
                assert!(slot.bottom - SNACK_HEIGHT > screen.top() + ins.top);
            }
        }
    }

    #[test]
    fn ime_replaces_the_page_chrome_for_snackbars() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(360.0, 800.0));
        for height in [120.0, 300.0, 420.0] {
            let ins = SafeInsets {
                top: 28.0,
                bottom: 24.0,
                ime_bottom: height,
            };
            let floor = screen.bottom() - height;
            let stale = Rect::from_min_size(pos2(12.0, 340.0), vec2(336.0, 120.0));
            let slot = snack_slot(screen, ins, floor, [Some(stale); 3], false, None, false);
            assert_eq!(slot.bottom_inset(screen), height + 16.0);
            let modal = snack_slot(screen, ins, floor, [None; 3], false, None, true);
            assert!(modal.top > ins.top && modal.bottom < floor);
        }
    }

    #[test]
    fn player_snackbar_tracks_the_visible_header_and_lifts_in_lyrics() {
        let screen = Rect::from_min_size(pos2(0.0, 12.0), vec2(360.0, 800.0));
        let ins = SafeInsets {
            top: 28.0,
            bottom: 24.0,
            ime_bottom: 0.0,
        };
        let floor = screen.bottom() - bar_room(ins.bottom, 1.0);
        let header =
            Rect::from_min_size(pos2(24.0, screen.top() + ins.top + 6.0), vec2(312.0, 48.0));
        for slide in [0.0, 32.0, 65.0, 66.0, 120.0, 475.0] {
            let h = header.translate(vec2(0.0, slide));
            let slot = snack_slot(screen, ins, floor, [None; 3], true, Some(h), false);
            assert!(slot.top >= screen.top() + ins.top + 8.0);
            assert!(slot.bottom <= h.top() - 8.0 || slot.top >= h.bottom() + 8.0);
            assert_eq!(slot.bottom - slot.top, 56.0);
            assert!(slot.bottom < screen.center().y);
        }
        let lyrics = snack_slot(screen, ins, floor, [None; 3], true, None, false);
        assert_eq!(lyrics.top, screen.top() + ins.top + 8.0);
        assert_eq!(lyrics.bottom, lyrics.top + 56.0);
    }

    #[test]
    fn sheets_and_dialogs_use_the_top_slot_even_over_a_page() {
        let ctx = Context::default();
        let mut ui = MobileUi::new();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(392.0, 852.0));
        let ins = SafeInsets {
            top: 44.0,
            bottom: 24.0,
            ime_bottom: 0.0,
        };
        let check = |ui: &MobileUi| {
            let overlay = ui.overlay_visible(&ctx);
            assert!(overlay);
            let slot = snack_slot(screen, ins, 760.0, [None; 3], false, None, overlay);
            assert_eq!((slot.top, slot.bottom), (52.0, 108.0));
        };
        ui.menu.open(dummy_track(), Route::Home);
        check(&ui);
        ui.menu.close();
        ui.queue.open(&ctx);
        check(&ui);
        ui.queue.close(&ctx);
        ui.sleep.open();
        check(&ui);
        ui.sleep.close();
        ui.lyrics_sheet.open();
        check(&ui);
        ui.lyrics_sheet.close();
        ui.output.open();
        check(&ui);
        ui.output.close();
        ui.select(Tab::Library, 0.0, &mut Vec::new());
        ui.library.open_sort();
        check(&ui);
        ui.library.close_overlay();
        ui.library.open_new_playlist();
        check(&ui);
    }

    #[test]
    fn snackbar_entry_and_anchor_changes_stay_inside_the_slot() {
        let slot = SnackSlot {
            top: 90.0,
            bottom: 146.0,
        };
        for height in [42.0, 56.0] {
            for bottom in [70.0, 146.0, 190.0, 650.0] {
                let bar = Rect::from_min_size(pos2(16.0, bottom - height), vec2(328.0, height));
                let placed = bar.translate(vec2(0.0, slot.correction(bar)));
                assert!(placed.top() >= slot.top && placed.bottom() <= slot.bottom);
            }
        }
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
        ui.go(
            Route::Downloads(nikgob_view::DownloadsTab::Wishlist),
            0.1,
            &mut out,
        );
        assert_eq!(
            ui.nav.top(),
            Some(&Route::Downloads(nikgob_view::DownloadsTab::Wishlist))
        );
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
        let mut step =
            |events: Vec<egui::Event>, back_pressed: bool| -> (FrameOut, Option<Vec<Rect>>, Tab) {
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
        assert_eq!(
            tab_after_back,
            Tab::Settings,
            "Back must dismiss menu without leaving Settings"
        );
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
        use nikgob_view::{
            MeshKind, MeshNodeView, MeshPlaying, MeshScope, Status, Toast, ToastKind,
        };
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(392.0, 852.0));
        let insets = SafeInsets {
            top: 44.0,
            bottom: 24.0,
            ime_bottom: 0.0,
        };

        for (with_track, on_detail) in [(true, false), (false, false), (true, true), (false, true)]
        {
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

            let env = MobileEnv {
                insets,
                ..MobileEnv::default()
            };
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
            let snack = ctx
                .read_response(egui::Id::new("toasts").with(("bar", 1_u64)))
                .expect("snackbar");
            let bounds = ctx
                .layer_transform_to_global(snack.layer_id)
                .unwrap_or_default()
                * snack.rect;
            assert!((handoff_rect.top() - bounds.bottom() - SNACK_GAP).abs() <= 1.0);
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
                .unwrap_or_else(|| {
                    panic!("with_track={with_track} detail={on_detail}: toast not drawn")
                });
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
                    egui::RawInput {
                        screen_rect: Some(screen),
                        time: Some(t),
                        events: ev,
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
                done.textures_delta.clear();
            }
            assert!(
                out.contains(&Command::OutputPull {
                    node_id: "pc-1".into()
                }),
                "with_track={with_track} detail={on_detail}: tap should emit OutputPull, got {out:?}"
            );
        }
    }

    #[test]
    fn mobile_bar_keeps_mesh_between_library_and_settings() {
        let mut state = ViewState::default();
        state.prefs.mobile_search_in_bar = false;
        assert_eq!(
            Tab::bar(state.prefs.mobile_search_in_bar),
            &[Tab::Home, Tab::Library, Tab::Mesh, Tab::Settings]
        );
        state.prefs.mobile_search_in_bar = true;
        assert_eq!(
            Tab::bar(state.prefs.mobile_search_in_bar),
            &[
                Tab::Home,
                Tab::Search,
                Tab::Library,
                Tab::Mesh,
                Tab::Settings
            ]
        );
    }

    #[test]
    fn devices_route_and_screenshot_shortcuts_open_the_native_mesh_tab() {
        let mut app = MobileUi::new();
        let state = ViewState::default();
        let mut out = Vec::new();
        app.go(Route::Settings, 0.1, &mut out);
        app.go(Route::Devices, 0.2, &mut out);
        assert_eq!(app.tab(), Tab::Mesh);
        assert_eq!(app.nav.top(), None);
        app.select(Tab::Search, 0.21, &mut out);
        assert!(app.page_back(0.25));
        assert_eq!(app.tab(), Tab::Mesh);
        let ctx = Context::default();
        for verb in ["tab", "settings"] {
            for arg in ["mesh", "devices"] {
                app.go(Route::Settings, 0.3, &mut out);
                assert!(app.shot_step(&ctx, verb, arg, &state, &mut out).is_some());
                assert_eq!(app.tab(), Tab::Mesh);
            }
        }
    }

    struct Phone {
        ctx: Context,
        app: MobileUi,
        state: ViewState,
        time: f64,
        out: Vec<Command>,
        shapes: Vec<egui::epaint::ClippedShape>,
    }

    impl Phone {
        fn new() -> Self {
            let ctx = Context::default();
            let mut fonts = egui::FontDefinitions::default();
            nikgob_md3e::typography::install_fonts(&mut fonts);
            ctx.set_fonts(fonts);
            nikgob_md3e::icons::install(&ctx);
            Theme::default().install(&ctx);
            nikgob_md3e::set_phone(&ctx, true);
            let mut state = ViewState::default();
            state.home.loading = false;
            state.prefs.name_prompt = false;
            state.prefs.language = nikgob_view::LangPref::En;
            state.mesh.enabled = true;
            state.mesh.running = true;
            Self {
                ctx,
                state,
                app: MobileUi::new(),
                time: 0.0,
                out: Vec::new(),
                shapes: Vec::new(),
            }
        }

        fn step(&mut self, events: Vec<egui::Event>, back_pressed: bool) -> FrameOut {
            self.time += 0.20;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(392.0, 852.0))),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            let mut env = MobileEnv {
                back_pressed,
                ..Default::default()
            };
            let mut fo = FrameOut::default();
            let mut done = self.ctx.run_ui(input, |root| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(root, |ui| {
                        let pass = self.app.frame_out(ui, &env, &self.state, &mut self.out);
                        env.back_pressed = false;
                        if fo.copy_text.is_none() {
                            fo = pass;
                        }
                    });
            });
            done.textures_delta.clear();
            self.shapes = done.shapes;
            fo
        }

        fn tap(&mut self, label: &str) -> FrameOut {
            for _ in 0..8 {
                self.step(Vec::new(), false);
            }
            let pos = self
                .shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Text(txt) if txt.galley.text() == label => {
                        Some(txt.galley.rect.translate(txt.pos.to_vec2()).center())
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing button {label}"));
            let click = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            self.step(vec![egui::Event::PointerMoved(pos)], false);
            self.step(vec![click(true)], false);
            self.step(vec![click(false)], false)
        }
    }

    use crate::pair::fixtures::invite_ticket;

    #[test]
    fn output_sheet_network_map_opens_mesh_tab() {
        let mut phone = Phone::new();
        phone.state.mesh.paired = true;
        phone.state.mesh.nodes.push(nikgob_view::MeshNodeView {
            id: "pi".into(),
            name: "Pi".into(),
            online: true,
            ..Default::default()
        });
        phone.app.output.open();
        phone.tap(nikgob_core::i18n::mobile_in(phone.state.prefs.resolved_locale()).network_map);
        assert!(!phone.app.output.is_open());
        assert_eq!(phone.app.tab(), Tab::Mesh);
        assert_eq!(phone.app.nav.top(), None);
    }

    #[test]
    fn pending_mesh_join_opens_confirmation_and_back_clears_the_request() {
        let mut phone = Phone::new();
        phone.state.pending_mesh_join = Some(nikgob_view::PendingMeshJoin {
            ticket: invite_ticket(),
            kind: nikgob_view::MeshPendingKind::Invite,
            host_hint: Some("192.168.1.42".into()),
            device_name: None,
            seq: 1,
        });
        for _ in 0..6 {
            assert!(phone.step(Vec::new(), false).can_go_back);
        }
        assert!(phone.app.tv_pair.is_open());
        assert!(phone.app.has_modal());
        phone.out.clear();
        assert!(!phone.step(Vec::new(), true).back_unhandled);
        assert!(!phone.app.tv_pair.is_open());
        assert!(
            phone
                .out
                .contains(&Command::ClearPendingMeshJoin { seq: 1 })
        );
        assert_eq!(phone.app.tab(), Tab::Home);
    }

    #[test]
    fn onboarding_shows_pairing_errors_without_opening_the_desktop_name_dialog() {
        use nikgob_view::{Toast, ToastKind};

        let mut phone = Phone::new();
        phone.state.prefs.first_run = true;
        phone.state.prefs.name_prompt = true;
        phone.state.prefs.user_name.clear();
        let message = nikgob_core::i18n::mesh_in(nikgob_core::i18n::Locale::En).invite_expired;
        phone.state.toasts.push(Toast {
            id: 17,
            text: message.into(),
            action: None,
            open: None,
            at: std::time::Instant::now(),
            kind: ToastKind::Error,
            long: false,
            again: 0,
        });

        let dialog = egui::Id::new("home-name-dialog");
        for _ in 0..6 {
            let frame = phone.step(Vec::new(), false);
            assert!(!frame.wants_keyboard);
            assert_ne!(
                phone.ctx.data(|d| d.get_temp::<bool>(dialog.with("focused"))),
                Some(true)
            );
        }
        assert!(phone.ctx.read_response(egui::Id::new("onb-skip")).is_some());
        assert!(phone.state.prefs.name_prompt);
        let bar = phone.ctx.read_response(egui::Id::new("toasts").with(("bar", 17_u64)))
            .expect("onboarding snackbar");
        let bounds = phone.ctx.layer_transform_to_global(bar.layer_id).unwrap_or_default() * bar.rect;
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(392.0, 852.0));
        assert!(screen.contains_rect(bounds));
        assert!(phone.shapes.iter().any(|s| {
            matches!(&s.shape, egui::Shape::Text(t) if t.galley.text() == message
                && !t.galley.elided && s.clip_rect.intersects(t.galley.rect.translate(t.pos.to_vec2())))
        }));
    }

    #[test]
    fn onboarding_back_unwinds_leave_confirmation_before_dismissing_invite() {
        let mut phone = Phone::new();
        phone.state.prefs.first_run = true;
        phone.state.mesh.paired = true;
        phone.state.pending_mesh_join = Some(nikgob_view::PendingMeshJoin {
            ticket: invite_ticket(),
            kind: nikgob_view::MeshPendingKind::Invite,
            host_hint: None,
            device_name: None,
            seq: 7,
        });
        let m = nikgob_core::i18n::mesh_in(nikgob_core::i18n::Locale::En);
        phone.tap(m.leave_and_join);
        phone.out.clear();
        let first = phone.step(Vec::new(), true);
        assert!(first.can_go_back && !first.back_unhandled);
        assert!(phone.app.tv_pair.is_open());
        assert!(
            !phone
                .out
                .contains(&Command::ClearPendingMeshJoin { seq: 7 })
        );

        assert!(!phone.step(Vec::new(), true).back_unhandled);
        assert!(!phone.app.tv_pair.is_open());
        assert!(
            phone
                .out
                .contains(&Command::ClearPendingMeshJoin { seq: 7 })
        );
        assert!(phone.step(Vec::new(), true).back_unhandled);
    }

    #[test]
    fn back_gesture_unwinds_add_device_subviews_before_closing_sheet() {
        let mut phone = Phone::new();
        phone.state.mesh.paired = true;
        phone.state.mesh.ring_holder = true;
        phone.app.go(Route::Devices, 0.0, &mut phone.out);
        nikgob_md3e::screens::tv_pair_dialog::request_open_add_device(&phone.ctx);
        let m = nikgob_core::i18n::mesh_in(nikgob_core::i18n::Locale::En);
        phone.tap(m.tv_connect_by_code);
        assert!(phone.app.tv_pair.is_open());
        assert!(phone.out.contains(&Command::MeshCancelInvite));

        // First Back unwinds TV subview to Add Device root (sheet stays open).
        phone.out.clear();
        assert!(!phone.step(Vec::new(), true).back_unhandled);
        assert!(phone.app.tv_pair.is_open());
        assert!(phone.out.contains(&Command::ClearTvPair));
        assert!(!phone.out.contains(&Command::MeshCancelInvite));
        assert_eq!(phone.app.tab(), Tab::Mesh);

        // Second Back closes Add Device sheet from root and cancels invite.
        phone.out.clear();
        assert!(!phone.step(Vec::new(), true).back_unhandled);
        assert!(!phone.app.tv_pair.is_open());
        assert!(phone.out.contains(&Command::MeshCancelInvite));
        assert_eq!(phone.app.tab(), Tab::Mesh);
    }

    #[test]
    fn mobile_ui_plumbs_add_device_invite_copy_through_frame_out() {
        let mut phone = Phone::new();
        phone.state.mesh.paired = true;
        phone.state.mesh.ring_holder = true;
        phone.state.mesh.invite = Some(nikgob_view::MeshInvite {
            ticket: invite_ticket(),
            expires_ms: i64::MAX,
            scope: nikgob_view::MeshScope::Owner,
        });
        nikgob_md3e::screens::tv_pair_dialog::request_open_add_device(&phone.ctx);
        let fo = phone.tap("Copy link");
        assert_eq!(
            fo.copy_text,
            Some(nikgob_core::mesh_ticket::pair_url(&invite_ticket()))
        );
    }

    #[test]
    fn onboarding_renders_mcp_pair_overlay_and_back_denies_it() {
        let mut phone = Phone::new();
        phone.state.prefs.first_run = true;
        phone.state.mcp_pair.push(nikgob_view::PendingMcpClient {
            id: "onb-mcp-1".into(),
            client_name: "Cursor".into(),
            requested: nikgob_view::McpScope::Owner,
            source: "127.0.0.1".into(),
            expires_unix_ms: nikgob_md3e::screens::mcp_pair_dialog::wall_ms() + 60_000,
        });

        let mut fo = FrameOut::default();
        for _ in 0..6 {
            fo = phone.step(Vec::new(), false);
        }
        assert!(nikgob_md3e::screens::mcp_pair_dialog::is_open(&phone.ctx));
        assert!(fo.can_go_back);
        let scr = nikgob_core::i18n::screens_in(nikgob_core::i18n::Locale::En);
        assert!(phone.shapes.iter().any(|s| {
            matches!(&s.shape, egui::Shape::Text(t) if t.galley.text() == "“Cursor”")
        }));
        assert!(phone.shapes.iter().any(|s| {
            matches!(&s.shape, egui::Shape::Text(t) if t.galley.text() == scr.mcp_pair_subtitle_phone)
        }));
        assert!(phone.shapes.iter().any(|s| {
            matches!(&s.shape, egui::Shape::Text(t) if t.galley.text() == scr.mcp_pair_owner_requested)
        }));

        phone.out.clear();
        let after = phone.step(Vec::new(), true);
        assert!(!after.back_unhandled);
        assert!(phone.out.contains(&Command::DenyMcpPair {
            id: "onb-mcp-1".into(),
        }));
        assert!(!nikgob_md3e::screens::mcp_pair_dialog::is_open(&phone.ctx));
    }

    #[test]
    fn hidden_mini_player_does_not_block_bottom_sheet_in_its_band() {
        let mut phone = Phone::new();
        phone.state.player.current = Some(dummy_track());
        phone.state.player.status = Status::Paused;
        phone.app.menu.open(dummy_track(), Route::Home);
        for _ in 0..8 {
            phone.step(Vec::new(), false);
        }
        // Mini-player sits at the bottom above the nav bar (~y = 700..764).
        let mini_band = pos2(196.0, 732.0);
        phone.step(
            vec![
                egui::Event::PointerMoved(mini_band),
                egui::Event::PointerButton {
                    pos: mini_band,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            false,
        );
        assert!(
            !nikgob_md3e::is_control_drag(&phone.ctx),
            "hidden mini-player must not claim control drag while a bottom sheet is open"
        );
        assert!(
            !nikgob_md3e::is_pointer_occluded(&phone.ctx, mini_band),
            "hidden mini-player must not occlude touches inside an open bottom sheet"
        );
    }

    #[test]
    fn navigating_away_from_library_closes_overlays_and_scopes_has_modal() {
        let mut app = MobileUi::new();
        let mut out = Vec::new();
        app.select(Tab::Library, 0.1, &mut out);
        app.library.open_sort();
        app.library.open_new_playlist();
        assert!(app.has_modal());

        // Switching tabs closes both Library overlays cleanly.
        app.select(Tab::Home, 0.2, &mut out);
        assert!(!app.library.has_overlay());
        assert!(!app.has_modal());

        // Pushing a detail route from Library also closes Library overlays.
        app.select(Tab::Library, 0.3, &mut out);
        app.library.open_sort();
        assert!(app.has_modal());
        app.go(Route::Release(ReleaseId::new()), 0.4, &mut out);
        assert!(!app.library.has_overlay());
        assert!(!app.has_modal());

        // Even if a Library overlay flag were toggled off-tab, has_modal scopes it to Library root.
        app.library.open_sort();
        assert!(!app.has_modal());
    }

    #[test]
    fn abandoned_external_queue_drag_cancels_cleanly() {
        let mut phone = Phone::new();
        phone.state.player.current = Some(dummy_track());
        phone.app.queue_external_drag = true;
        phone.app.queue.external_drag_move(-36.0);
        assert!(phone.app.queue.is_open());

        // Next frame has no pointer down and no active player queue drag: cancels cleanly.
        phone.step(Vec::new(), false);
        assert!(!phone.app.queue_external_drag);
        assert!(!phone.app.queue.is_open());
    }
}
