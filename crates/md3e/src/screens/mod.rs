//! The MD3E design system's screens over the shared view model.
//!
//! [`Md3eUi::frame`] draws a whole window from a [`ViewState`] and pushes
//! [`Command`]s for the runtime. It owns only presentation state: the
//! navigation stack, which panes are open, transitions.

mod ambient;
mod artist_links;
mod automation;
mod bg_shapes;
mod chrome;
mod common;
mod find_song;
mod fullscreen;
mod info_window;
pub mod karaoke_ui;
mod layout;
mod liquid;
mod liquid_player;
mod lyrics;
mod lyrics_front;
pub mod lyrics_ui;
pub mod mcp_pair_dialog;
mod output;
mod pages;
mod pane;
pub mod phone;
mod player_bar;
mod shell;
mod sidebar;
mod sleep_ui;
mod sound_quality;
pub(crate) mod stage;
#[cfg(any(feature = "dev", test))]
pub mod sweep;
mod tag_editor;
#[cfg(test)]
mod tests;
mod theme;
pub mod tv_pair_dialog;
mod visualizer;
mod zoom;

pub mod now_playing;
pub use pages::brand;

/// Synthetic audio levels for demo/screenshot runs (`NIKGOB_VIZ_SYNTH=1`).
pub fn synth_levels(t: f64, bands: &mut Vec<f32>) -> f32 {
    visualizer::synth::levels(t, bands)
}
pub use chrome::{PENDING_PLAY_S, settle_pending_play};
pub use output::{HandoffPeer, handoff_candidate, handoff_dismiss, handoff_visible};
pub(crate) use shell::looks_like_music_url;

use egui::{Context, Key, Modifiers, Rect, Ui, UiBuilder, pos2, vec2};
use nikgob_motion::Animated;
use nikgob_view::{Command, NpSlot, Route, ViewState};

use crate::{
    Icon, SizeClass, Theme,
    components::{NavRail, RailItem, SideSheet, anim, rail},
    size_class,
};

use theme::{SchemeAnim, compact_page};
pub(crate) use theme::{np_spring, scheme_seed_id, theme_key, wave_plays};

/// How long the search text must rest before it is searched for.
const SEARCH_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(260);
/// The next queue entries whose covers are kept and loaded ahead.
const NEXT_COVERS: usize = 2;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PaneTab {
    #[default]
    Lyrics,
    Info,
}

impl PaneTab {
    /// The pane's parts in the order of its tabs.
    pub const ALL: [Self; 2] = [Self::Lyrics, Self::Info];

    /// The part is turned on in Settings (none is by default).
    pub fn on(self, prefs: &nikgob_view::Prefs) -> bool {
        match self {
            Self::Lyrics => prefs.pane_lyrics,
            Self::Info => prefs.pane_info,
        }
    }
}

/// A step of the history: the whole stack, the tabs and chips the page was
/// on, and how far it was scrolled.
#[derive(Clone, Debug)]
struct Place {
    stack: Vec<Route>,
    tabs: pages::Tabs,
    scroll: f32,
}

impl Place {
    /// The same page on the same tabs (the scroll aside).
    fn same(&self, other: &Self) -> bool {
        self.stack == other.stack && self.tabs == other.tabs
    }
}

/// Key describing the active playback/navigation context for next-track cover prefetching.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PrefetchKey {
    revision: u64,
    now_playing: bool,
    route: Route,
    real_covers_ptr: usize,
    cover_files: u64,
    viewport_px: [u32; 2],
}

/// Presentation state of the MD3E window.
pub struct Md3eUi {
    stack: Vec<Route>,
    /// Browser-like history, for the mouse's back and forward buttons (and
    /// Alt+← / Alt+→): a page comes back on its tab, scrolled where it was.
    past: Vec<Place>,
    future: Vec<Place>,
    /// The stack and tabs drawn last frame, and how far it was scrolled: a
    /// tab or chip switched on the same page is a step of the history too.
    seen: Option<Place>,
    /// +1 forward, -1 back, 0 fade-through (top-level switch).
    nav_dir: f32,
    /// «Загрузки» is the route, as the runtime was last told.
    downloads_shown: bool,
    nav_anim: Animated<f32>,
    rail_expanded: bool,
    pane: Option<PaneTab>,
    last_pane: PaneTab,
    was_inline: bool,
    now_playing: bool,
    np_anim: Animated<f32>,
    /// True once the opening spring has reached full coverage so an underdamped
    /// bounce-back never exposes the hidden shell or pulls the container edges
    /// inward.
    np_reached_full: bool,
    /// Now Playing's content takes input (it has nearly arrived), not the
    /// moving container.
    np_live: bool,
    /// `Prefs::np_motion`, for the spring Now Playing opens with.
    np_motion: u8,
    /// Where the floating player was last frame (container-transform origin).
    bar_rect: Rect,
    /// The content panel (for snackbars and centred popups).
    content_rect: Rect,
    search: String,
    search_focus: bool,
    /// `true` when the dedicated full Search Page is open (Enter / «Все результаты»);
    /// `false` keeps the underlying page visible while showing a compact Preview Dropdown.
    search_page: bool,
    /// `true` while the floating Search Preview dropdown is shown below the search bar.
    search_preview_open: bool,
    /// Last frame's bounding rect of the floating Preview Dropdown (for outside-click close).
    search_preview_rect: Rect,
    /// The search text (and how far its results were scrolled) of pages
    /// left from the search results, by the stack they were on: going back
    /// there shows the results again, where they were.
    search_marks: Vec<(Vec<Route>, String, f32)>,
    /// The query last sent to the runtime, and when the text last changed:
    /// it is sent once typing pauses for [`SEARCH_DEBOUNCE`].
    search_sent: String,
    search_edited: Option<std::time::Instant>,
    scheme: SchemeAnim,
    pub(crate) pages: pages::PageState,
    chrome: chrome::Chrome,
    /// The settings' live stage (with a chrome of its own).
    stage: stage::StageUi,
    /// «Найти песню…» over everything.
    find_song: find_song::FindSongUi,
    /// Interactive approval dialog for local MCP / AI clients.
    mcp_pair: mcp_pair_dialog::McpPairDialog,
    system_reduced_motion: bool,
    /// The window can hide to the tray and come back (not on Wayland).
    window_can_hide: bool,
    /// The window's full screen: F11's and the visualizer's.
    fullscreen: fullscreen::Fullscreen,
    /// F11 pressed this frame.
    f11: bool,
    /// The visualizer was up last frame.
    viz_was_open: bool,
    /// The window may go full screen (not in an off-screen screenshot run).
    fullscreen_allowed: bool,
    /// Levels from a made-up song instead of the analyzer (screenshot runs).
    synthetic_levels: bool,
    /// The rail's destination asked for by its key goes to the section's
    /// first page (`Prefs::nav_root`).
    section_key: bool,
    /// Last `ViewState::open_route` sequence number already handled.
    opened_route: u64,
    /// Context for which next-track cover prefetching is tracked.
    prefetch_key: Option<PrefetchKey>,
    /// True until next-track covers for [`Self::prefetch_key`] have finished loading.
    prefetch_pending: bool,
    /// Frames elapsed under [`Self::prefetch_key`] (waits one frame for new tiers).
    prefetch_frames: u8,
}

impl Default for Md3eUi {
    fn default() -> Self {
        Self::new()
    }
}

impl Md3eUi {
    pub fn new() -> Self {
        Self {
            stack: vec![Route::Home],
            past: Vec::new(),
            future: Vec::new(),
            seen: None,
            nav_dir: 0.0,
            downloads_shown: false,
            nav_anim: Animated::new(0.0, crate::tokens::Motion::expressive().slow_effects),
            rail_expanded: true,
            // The pane opens on demand (the lyrics button, a menu), not always.
            pane: None,
            last_pane: PaneTab::Lyrics,
            was_inline: true,
            now_playing: false,
            np_anim: Animated::new(0.0, crate::tokens::Motion::expressive().slow_spatial),
            np_reached_full: false,
            np_live: false,
            np_motion: 1,
            bar_rect: Rect::NOTHING,
            content_rect: Rect::NOTHING,
            search: String::new(),
            search_focus: false,
            search_page: false,
            search_preview_open: false,
            search_preview_rect: Rect::NOTHING,
            search_marks: Vec::new(),
            search_sent: String::new(),
            search_edited: None,
            scheme: SchemeAnim::default(),
            pages: pages::PageState::default(),
            chrome: chrome::Chrome::default(),
            stage: stage::StageUi::default(),
            find_song: find_song::FindSongUi::default(),
            mcp_pair: mcp_pair_dialog::McpPairDialog::default(),
            system_reduced_motion: false,
            window_can_hide: true,
            fullscreen: fullscreen::Fullscreen::default(),
            f11: false,
            viz_was_open: false,
            fullscreen_allowed: true,
            synthetic_levels: false,
            section_key: false,
            opened_route: 0,
            prefetch_key: None,
            prefetch_pending: true,
            prefetch_frames: 0,
        }
    }

    pub fn route(&self) -> &Route {
        self.stack.last().unwrap_or(&Route::Home)
    }

    /// Opens a route. Top-level routes replace the stack (fade through);
    /// detail routes push (forward).
    pub fn navigate(&mut self, ctx: &Context, route: Route, out: &mut Vec<Command>) {
        if self.route() == &route {
            return;
        }
        self.mark_search(ctx, self.stack.clone());
        self.remember();
        let top_level = matches!(
            route,
            Route::Home | Route::Library(_) | Route::Downloads(_) | Route::Stats | Route::Devices | Route::Settings
        );
        if top_level {
            self.stack.clear();
            self.nav_dir = 0.0;
        } else {
            self.nav_dir = 1.0;
        }
        // A route that names a tab of «Загрузки» opens it (the rail's
        // plain «Загрузки» keeps the last one).
        if let Route::Downloads(tab) = route
            && tab != nikgob_view::DownloadsTab::Active
        {
            self.pages.set_downloads_tab(tab);
        }
        self.load_for(&route, out);
        // A page opened anew starts at its top (not where it was last time).
        if !top_level {
            self.pages.scroll_to(route.clone(), 0.0);
        }
        self.stack.push(route);
        self.search.clear();
        self.search_page = false;
        self.search_preview_open = false;
        self.seen = Some(self.place());
        self.restart_nav(ctx);
    }

    /// Remembers the search on screen before going to a page from it.
    fn mark_search(&mut self, ctx: &Context, stack: Vec<Route>) {
        const KEEP: usize = 20;
        if !self.search_page || self.search.trim().is_empty() {
            return;
        }
        self.search_marks.retain(|(s, ..)| *s != stack);
        self.search_marks.push((stack, self.search.clone(), pages::search_scroll(ctx)));
        if self.search_marks.len() > KEEP {
            self.search_marks.remove(0);
        }
    }

    /// Back on a stack that was left from the search: its results again
    /// (the services answer from their cache), scrolled where they were.
    fn restore_search(&mut self, ctx: &Context) {
        if let Some(i) = self.search_marks.iter().rposition(|(s, ..)| *s == self.stack) {
            let (_, text, scroll) = self.search_marks.remove(i);
            self.search = text;
            self.search_page = true;
            self.search_preview_open = false;
            self.search_sent.clear();
            self.search_edited = None;
            pages::restore_search_scroll(ctx, scroll);
        } else {
            self.search.clear();
            self.search_page = false;
            self.search_preview_open = false;
        }
    }

    /// Up one level (the page's ← and Esc). When that is where the user
    /// came from it is a step back in the history, so forward returns.
    pub fn back(&mut self, ctx: &Context, out: &mut Vec<Command>) -> bool {
        if self.stack.len() <= 1 {
            return false;
        }
        let parent = &self.stack[..self.stack.len() - 1];
        if self.past.last().is_some_and(|p| p.stack == parent) {
            return self.history_back(ctx, out);
        }
        self.remember();
        self.stack.pop();
        self.nav_dir = -1.0;
        self.load_for(&self.route().clone(), out);
        self.restore_search(ctx);
        self.seen = Some(self.place());
        self.restart_nav(ctx);
        true
    }

    /// Where the user was before (the mouse's back button).
    pub fn history_back(&mut self, ctx: &Context, out: &mut Vec<Command>) -> bool {
        let Some(prev) = self.past.pop() else {
            return false;
        };
        self.future.push(self.place());
        self.arrive(ctx, prev, -1.0, out);
        true
    }

    /// Back again to where history-back came from.
    pub fn history_forward(&mut self, ctx: &Context, out: &mut Vec<Command>) -> bool {
        let Some(next) = self.future.pop() else {
            return false;
        };
        self.past.push(self.place());
        self.arrive(ctx, next, 1.0, out);
        true
    }

    /// Where the user is now.
    fn place(&self) -> Place {
        Place { stack: self.stack.clone(), tabs: self.pages.tabs(), scroll: self.pages.scroll_now }
    }

    /// Notes the current page before going somewhere new.
    fn remember(&mut self) {
        let here = self.place();
        self.remember_place(here);
    }

    fn remember_place(&mut self, here: Place) {
        const KEEP: usize = 50;
        if !self.past.last().is_some_and(|p| p.same(&here)) {
            self.past.push(here);
            if self.past.len() > KEEP {
                self.past.remove(0);
            }
        }
        self.future.clear();
    }

    /// A tab or chip switched on the page since last frame: where it was
    /// is a step back (and the new tab starts at the top).
    fn note_tab_switch(&mut self) -> bool {
        let now = self.place();
        let mut switched = false;
        // (Settings turning to the tab of a row a link asked for is part
        // of that one step.)
        if let Some(seen) = self.seen.take()
            && seen.stack == now.stack
            && seen.tabs != now.tabs
            && self.pages.focus_setting.is_none()
        {
            self.pages.cancel_kbd_scroll();
            self.remember_place(seen);
            self.pages.scroll_to(self.route().clone(), 0.0);
            switched = true;
        }
        self.seen = Some(now);
        switched
    }

    fn arrive(&mut self, ctx: &Context, place: Place, dir: f32, out: &mut Vec<Command>) {
        self.stack = place.stack;
        if self.stack.is_empty() {
            self.stack.push(Route::Home);
        }
        self.pages.set_tabs(place.tabs);
        self.pages.scroll_to(self.route().clone(), place.scroll);
        self.nav_dir = dir;
        self.load_for(&self.route().clone(), out);
        self.restore_search(ctx);
        self.seen = Some(Place { scroll: place.scroll, ..self.place() });
        self.restart_nav(ctx);
    }

    fn restart_nav(&mut self, ctx: &Context) {
        crate::scroll_wheel::cancel(ctx);
        self.pages.cancel_kbd_scroll();
        let t = anim::now(ctx);
        let spring = anim::effective(ctx, Theme::get(ctx).motion.default_spatial.without_bounce());
        self.nav_anim.snap(1.0);
        self.nav_anim.animate_to(0.0, spring, t);
        ctx.request_repaint();
    }

    /// The queue lives on Now Playing (the main window has no queue pane):
    /// the player bar's queue button and Ctrl+Q open Now Playing with the
    /// queue beside the cover, and put the queue away where it shows.
    fn toggle_queue(&mut self, ctx: &Context, now_playing_open: bool, out: &mut Vec<Command>) {
        if now_playing_open && self.chrome.np_slot == NpSlot::Queue {
            self.chrome.np_slot = NpSlot::None;
            ctx.request_repaint();
            return;
        }
        self.show_queue(ctx, out);
        ctx.request_repaint();
    }

    /// Now Playing on the queue: a compact window's own page (Settings, an
    /// artist) goes to its player; the queue holds while Now Playing opens
    /// (over the slot the prefs keep).
    fn show_queue(&mut self, ctx: &Context, out: &mut Vec<Command>) {
        // The visualizer covers Now Playing: the queue asked for comes out
        // from under it.
        self.chrome.visualizer = false;
        self.chrome.np_slot = NpSlot::Queue;
        let compact = size_class(ctx.content_rect().width()) == SizeClass::Compact;
        if compact && compact_page(self.route()) {
            self.navigate(ctx, Route::Home, out);
        } else if !compact && !self.now_playing {
            self.set_now_playing(ctx, true);
        }
        if !self.chrome.np_loaded {
            self.chrome.np_ask = Some(NpSlot::Queue);
        }
    }

    pub fn set_now_playing(&mut self, ctx: &Context, open: bool) {
        self.now_playing = open;
        self.np_reached_full = false;
        if open {
            self.chrome.np_loaded = false;
        }
        if open && !self.was_inline {
            // A modal pane sheet must not stay on top of Now Playing.
            self.pane = None;
        }
        let spring = anim::effective(ctx, np_spring(self.np_motion));
        self.np_anim
            .animate_to(if open { 1.0 } else { 0.0 }, spring, anim::now(ctx));
        ctx.request_repaint();
    }

    /// Configures headless benchmark defaults (no native fullscreen commands,
    /// deterministic synthetic audio levels when requested).
    #[cfg(feature = "perf-bench")]
    pub fn bench_configure(&mut self, synthetic_levels: bool) {
        self.fullscreen_allowed = false;
        self.synthetic_levels = synthetic_levels;
    }

    /// Switches the Library page tab directly for benchmark scenarios.
    #[cfg(feature = "perf-bench")]
    pub fn bench_set_library_tab(&mut self, tab: nikgob_view::LibraryTab) {
        self.pages.library_tab = tab;
    }

    /// Opens Now Playing directly at `slot` (`open_immediately` snaps the
    /// container-transform spring to `1.0`).
    #[cfg(feature = "perf-bench")]
    pub fn bench_set_np_slot(&mut self, ctx: &Context, slot: NpSlot, open_immediately: bool) {
        self.pane = None;
        self.set_now_playing(ctx, true);
        if open_immediately {
            self.np_anim.snap(1.0);
            self.np_reached_full = true;
        }
        self.chrome.np_loaded = true;
        self.chrome.np_slot = slot;
        self.chrome.np_saved = Some(slot);
    }

    /// Triggers a random-shape reroll morph on the Now Playing cover.
    #[cfg(feature = "perf-bench")]
    pub fn bench_trigger_shape_morph(&self, ctx: &Context) {
        now_playing::reroll_shape(ctx);
    }

    /// Opens the anchored Karaoke popover at `anchor` for benchmark scenarios.
    #[cfg(feature = "perf-bench")]
    pub fn bench_open_karaoke_popover(&self, ctx: &Context, anchor: Rect) {
        karaoke_ui::open_popover_for_bench(ctx, anchor);
    }

    /// Recomputes and animates the colour scheme from the current cover.
    fn update_theme(&mut self, ctx: &Context, state: &ViewState) {
        let prefs = &state.prefs;
        let seed = state
            .player
            .current
            .as_ref()
            .and_then(|t| t.cover.as_ref())
            // A stream's cover is seeded once it is decoded for drawing.
            .and_then(|c| c.seed.or_else(|| c.web_url().and_then(|u| crate::covers::web_seed(ctx, u))))
            .unwrap_or(prefs.fallback_seed);
        // The settings' samples paint other variants of the same seed.
        ctx.data_mut(|d| d.insert_temp(scheme_seed_id(), seed));
        let (dark, variant, contrast) = theme_key(ctx, prefs);
        let spring = anim::effective(ctx, Theme::get(ctx).motion.slow_effects);
        let scheme = self
            .scheme
            .frame(ctx, (seed, dark, variant, contrast), spring);
        // The next track's scheme is made while this one plays, not in the
        // frame it starts on.
        if let Some(next) = state.queue.next.first().and_then(|e| e.track.cover.as_ref()).and_then(|c| c.seed) {
            self.scheme.prewarm((next, dark, variant, contrast));
        }
        // The cover's own colours stay at hand for what Liquid Glass still
        // paints with them (Now Playing's ambient).
        ctx.data_mut(|d| d.insert_temp(ambient::cover_scheme_id(), scheme));
        let theme = Theme::new(scheme, dark)
            .with_reduced_motion(prefs.reduced_motion || self.system_reduced_motion)
            .with_glass(Theme::glass_of(prefs));
        let changed = Theme::get(ctx) != theme;
        if changed {
            theme.install(ctx);
        }
    }

    /// Draws one frame.
    pub fn frame(&mut self, root: &mut Ui, state: &ViewState, out: &mut Vec<Command>) {
        let ctx = &root.ctx().clone();
        let first_cmd = out.len();
        let theme_scope = crate::prof::scope("theme");
        self.update_theme(ctx, state);
        drop(theme_scope);
        // A play or pause the player has caught up with is let go before
        // anything draws the play state.
        self.chrome.settle_play(ctx, state);
        // Keep the live playback progress wave synchronized across mini bar,
        // transition overlay, Now Playing, and hidden-slider states.
        crate::components::Slider::sync_wave(
            ctx,
            "live-player-progress",
            state.player.status == nikgob_view::Status::Playing && state.prefs.progress_wave,
        );
        // «Масштаб интерфейса» and its keys (Ctrl+=, Ctrl+-, Ctrl+0).
        zoom::apply(ctx, &state.prefs, out);
        pages::set_track_menu(ctx, &state.prefs.track_menu);
        pages::set_window_can_hide(ctx, self.window_can_hide);
        crate::components::tooltip::set_enabled(ctx, state.prefs.tooltips);
        root.spacing_mut().scroll = crate::components::scrollbars::apply(ctx);
        // The current and the next cover stay loaded while off screen, and
        // dislike marks are synced (set again only when the state changed;
        // kept in the context, so a new window updates at once).
        let pinned_id = egui::Id::new("md3e-pinned-revision");
        let rev_changed = ctx.data(|d| d.get_temp::<u64>(pinned_id)) != Some(state.revision);
        if rev_changed {
            ctx.data_mut(|d| d.insert_temp(pinned_id, state.revision));
            pages::set_marks(ctx, &state.dislikes);
            let pinned: Vec<String> = (state.player.current.iter())
                .chain(state.queue.next.iter().take(NEXT_COVERS).map(|e| &e.track))
                .filter_map(|t| t.cover.as_ref().map(|c| c.uri()))
                .collect();
            crate::covers::pin(ctx, pinned.iter().map(String::as_str));
        }
        // Cover files rewritten by the app (an import, a retag) or by
        // anything else while the window was away: the covers held are
        // looked at again.
        let files_id = egui::Id::new("md3e-cover-files");
        let focused = ctx.input(|i| i.focused);
        let seen = ctx.data(|d| d.get_temp::<(u64, bool)>(files_id));
        if seen != Some((state.cover_files, focused)) {
            ctx.data_mut(|d| d.insert_temp(files_id, (state.cover_files, focused)));
            let came_back = focused && seen.is_some_and(|(_, was)| !was);
            if came_back || seen.is_some_and(|(n, _)| n != state.cover_files) {
                crate::covers::refresh(ctx);
            }
        }
        // Web covers asked anew («Обновить обложку» of a service's album).
        let refetch_id = egui::Id::new("md3e-cover-refetch");
        if ctx.data(|d| d.get_temp::<u64>(refetch_id)) != Some(state.refetch_covers.0) {
            ctx.data_mut(|d| d.insert_temp(refetch_id, state.refetch_covers.0));
            for url in &state.refetch_covers.1 {
                crate::covers::refetch(ctx, url);
            }
        }
        // Video thumbnails of stream tracks: the real art the runtime found
        // is drawn in their place, those drawn since the last frame are
        // looked up.
        crate::covers::set_real_covers(ctx, &state.real_covers);
        let real_ptr = std::sync::Arc::as_ptr(&state.real_covers) as usize;
        let vp = ctx.content_rect().size();
        let ppp = ctx.pixels_per_point();
        let vp_px = [
            (vp.x.max(0.0) * ppp).round() as u32,
            (vp.y.max(0.0) * ppp).round() as u32,
        ];
        let key_changed = rev_changed
            || self.prefetch_key.as_ref().is_none_or(|k| {
                k.revision != state.revision
                    || k.now_playing != self.now_playing
                    || k.route != *self.route()
                    || k.real_covers_ptr != real_ptr
                    || k.cover_files != state.cover_files
                    || k.viewport_px != vp_px
            });
        if key_changed {
            self.prefetch_key = Some(PrefetchKey {
                revision: state.revision,
                now_playing: self.now_playing,
                route: self.route().clone(),
                real_covers_ptr: real_ptr,
                cover_files: state.cover_files,
                viewport_px: vp_px,
            });
            self.prefetch_pending = true;
            self.prefetch_frames = 0;
        }
        if self.prefetch_pending {
            let next_covers: Vec<String> = state
                .queue
                .next
                .iter()
                .take(NEXT_COVERS)
                .filter_map(|e| e.track.cover.as_ref().map(nikgob_view::Cover::uri))
                .collect();
            if key_changed {
                // The next ones' art is looked up while they wait, not as they start.
                for n in &next_covers {
                    crate::covers::want_real_cover(ctx, n);
                }
            }
            // The next one is decoded and uploaded at the sizes the current one
            // is drawn at, while nothing waits for it.
            let mut all_ready = true;
            if let Some(c) = state
                .player
                .current
                .as_ref()
                .and_then(|t| t.cover.as_ref().map(nikgob_view::Cover::uri))
            {
                for n in &next_covers {
                    all_ready &= crate::covers::prefetch_like_ready(ctx, &c, n);
                }
                // Pre-warm Now Playing's large cover tier on desktop while the
                // track plays in the floating bar so opening Now Playing starts
                // sharp on frame 1 with no mid-transition decode/upload hitch.
                if !crate::is_phone(ctx) && !self.now_playing && vp.x > 0.0 && vp.y > 0.0 {
                    let np_cover = now_playing::expected_cover_size(ctx.content_rect(), &state.prefs);
                    all_ready &= crate::covers::warm_ready(ctx, &c, np_cover);
                }
            }
            if self.prefetch_frames >= 1 && all_ready {
                self.prefetch_pending = false;
            } else {
                self.prefetch_frames = self.prefetch_frames.saturating_add(1);
            }
        }
        let thumbnails = crate::covers::take_thumbnails(ctx);
        if !thumbnails.is_empty() {
            out.push(Command::RealCovers(thumbnails));
        }
        self.np_motion = state.prefs.np_motion;
        if self.synthetic_levels {
            let t = anim::now(ctx);
            self.pages.levels_bass = visualizer::synth::levels(t, &mut self.chrome.bands);
        }
        if !self.chrome.np_loaded {
            self.chrome.np_loaded = true;
            // The track's info is a look-up opened from a menu, never what
            // Now Playing opens with: prefs that kept it open nothing (and
            // are put right below).
            let kept = if state.prefs.np_slot == NpSlot::Info { NpSlot::None } else { state.prefs.np_slot };
            self.chrome.np_slot = self.chrome.np_ask.take().unwrap_or(kept);
            self.chrome.np_saved = Some(state.prefs.np_slot);
        }
        self.chrome.np_covering = self.np_anim.value(anim::now(ctx)) > 0.01;
        let chrome_wheeled = self.chrome.wheel(ctx, state, out);
        crate::scroll_wheel::set_tuning(ctx, crate::scroll_wheel::ScrollTuning::from_prefs(&state.prefs));
        crate::scroll_wheel::begin_frame(ctx, chrome_wheeled);
        crate::update_scroll_hover(ctx);
        let theme = Theme::get(ctx);
        let s = theme.scheme;
        // Now Playing open all the way hides the shell under its opaque
        // surface: the pages are not laid out for nothing (with the side
        // pane's lyrics they cost more than Now Playing itself). Latch full
        // coverage once the opening spring reaches 1.0 so an underdamped
        // rebound never triggers a full background page re-layout spike.
        let np_k_now = self.np_anim.value(anim::now(ctx));
        if self.now_playing && np_k_now >= 0.999 {
            self.np_reached_full = true;
        } else if !self.now_playing {
            self.np_reached_full = false;
        }
        let covered = self.now_playing && (np_k_now >= 0.999 || self.np_reached_full);
        // So does the visualizer once it has faded in (open since the
        // frame before: the frame it opens on still draws the shell under
        // its fade). Keys and the state still go through.
        let viz_covers = self.viz_was_open && self.chrome.visualizer && self.chrome.viz.covers(anim::now(ctx));
        let covered = covered || viz_covers;
        // Shown again only if the page lays out and asks for it.
        self.stage.visible = false;
        self.pages.wants_bass = false;
        let mut first_run_shown = false;
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(s.surface))
            .show(root, |ui| {
                let full = ui.max_rect();
                // The first run takes the whole window, before the shell.
                if pages::first_run::shown(state, &mut self.pages) {
                    first_run_shown = true;
                    self.content_rect = full;
                    pages::first_run::show(ui, full, state, &mut self.pages, out);
                    return;
                }
                let class = size_class(full.width());
                if viz_covers {
                    self.flush_search(ctx, out);
                    return;
                }
                if class == SizeClass::Compact {
                    if compact_page(self.route()) {
                        self.content_rect = full;
                        // The page margins of the full layout.
                        let inner = full.shrink2(vec2(class.margin(), 0.0));
                        let mut pui = ui.new_child(UiBuilder::new().max_rect(inner).id_salt("compact-page"));
                        pui.set_clip_rect(full);
                        if pui.add(crate::components::IconButton::new(crate::Icon::ExpandMore)
                            .tooltip(nikgob_core::i18n::pages().back_to_player).id_salt("compact-settings-close")).clicked() {
                            self.navigate(ctx, Route::Home, out);
                        }
                        let route = self.route().clone();
                        // Another artist from this page stays here; the
                        // rest has no room in mini mode.
                        if let Some(next @ Route::Artist(_)) = pages::page(&mut pui, &route, state, 16.0, &mut self.pages, out) {
                            self.navigate(ctx, next, out);
                        }
                        return;
                    }
                    // Mini mode: Now Playing only.
                    self.chrome.np_covering = true;
                    now_playing::container(ui, full, 1.0);
                    now_playing::show(ui, full, state, true, &mut self.pages, &mut self.chrome, out);
                    return;
                }
                if covered {
                    self.flush_search(ctx, out);
                    return;
                }
                crate::glass::surface::paint_canvas_mist(ui.painter(), full, &theme);
                let _p = crate::prof::scope("layout");
                self.layout(ui, full, class, state, out);
            });
        // Requests pages made this frame.
        if self.note_tab_switch() {
            crate::scroll_wheel::cancel(ctx);
        }
        if std::mem::take(&mut self.pages.go_back) {
            self.back(ctx, out);
        }
        if let Some(tab) = self.pages.open_pane.take() {
            self.pane = Some(tab);
        }

        // Now Playing overlay (`Order::Foreground`), transformed out of the
        // floating player: runs before global `Order::Tooltip` overlays so
        // menus and dialogs triggered from Now Playing (like the playlist
        // picker) appear on the very same frame with zero latency.
        let np_scope = crate::prof::scope("np");
        let t = anim::now(ctx);
        let (k, settled) = self.np_anim.value_and_settled(t);
        if !settled {
            ctx.request_repaint();
        }
        if k > 0.001 && !viz_covers {
            let full = ctx.content_rect();
            if size_class(full.width()) != SizeClass::Compact {
                let from = if self.bar_rect.is_positive() {
                    self.bar_rect
                } else {
                    full
                };
                if self.now_playing && k >= 0.999 {
                    self.np_reached_full = true;
                }
                let kc = if self.now_playing && self.np_reached_full {
                    1.0
                } else {
                    k.clamp(0.0, 1.0)
                };
                let rect = Rect::from_min_max(
                    from.min + (full.min - from.min) * kc,
                    from.max + (full.max - from.max) * kc,
                );
                // Never a cooldown: a click on the moving container turns
                // the spring around from wherever it is, keeping its speed.
                // Closing, the container (and the pill riding it) takes the
                // clicks and reopens; opening, it closes again until it has
                // nearly arrived (the half-faded content's own controls, the
                // cover say, must not swallow a click meant to turn it back).
                let closing = !self.now_playing;
                // Which layer takes the clicks only changes between presses,
                // or a press on one and the release on the other is lost.
                if !ctx.input(|i| i.pointer.any_down() || i.pointer.any_released()) {
                    self.np_live = !closing && (k > 0.9 || self.np_reached_full);
                }
                let live = self.np_live && !closing;
                let mut toggle = false;
                let mut bar_out = Vec::new();
                // Areas fade in when they appear; this one animates itself.
                egui::Area::new(egui::Id::new("md3e-np-container"))
                    .order(egui::Order::Foreground)
                    .fixed_pos(full.min)
                    .interactable(!live)
                    .fade_in(false)
                    .show(ctx, |ui| {
                        ui.set_clip_rect(full);
                        if !live && ui.interact(rect, ui.id().with("np-toggle"), egui::Sense::click()).clicked() {
                            toggle = true;
                        }
                        now_playing::container(ui, rect, kc);
                        // The bar rides the container's bottom edge and
                        // dissolves into it, so the pill never goes blank.
                        let fade = 1.0 - (kc / 0.3).clamp(0.0, 1.0);
                        if fade > 0.0 && self.bar_rect.is_positive() && state.player.current.is_some() {
                            let bar = Rect::from_center_size(
                                pos2(rect.center().x, rect.bottom() - from.height() * 0.5),
                                from.size(),
                            );
                            let mut bui = ui.new_child(UiBuilder::new().max_rect(bar).id_salt("np-bar"));
                            bui.multiply_opacity(fade * fade);
                            let medium = size_class(full.width()) == SizeClass::Medium;
                            let bo = player_bar::show(&mut bui, bar, 0.0, state, self.pane, medium, &mut self.chrome, &mut bar_out);
                            toggle |= bo.open_now_playing;
                        }
                    });
                // Only a closing pill is live; opening, it is just a picture.
                if closing {
                    out.append(&mut bar_out);
                }
                // Scaled around the point between the pill and the window
                // centre; snap to identity once nearly settled so text and
                // covers stay crisp without sub-percent scale shimmer.
                let transform = if settled || (self.now_playing && self.np_reached_full && (k - 1.0).abs() < 0.002) {
                    egui::emath::TSTransform::IDENTITY
                } else {
                    let pivot = from.center().lerp(full.center(), kc).to_vec2();
                    let scale = 0.86 + 0.14 * k;
                    let lift = (from.center().y - full.center().y) * (1.0 - kc) * 0.25;
                    egui::emath::TSTransform::from_translation(pivot + vec2(0.0, lift))
                        * egui::emath::TSTransform::from_scaling(scale)
                        * egui::emath::TSTransform::from_translation(-pivot)
                };
                let content = egui::Area::new(egui::Id::new("md3e-now-playing"))
                    .order(egui::Order::Foreground)
                    .fixed_pos(full.min)
                    .interactable(live)
                    .fade_in(false)
                    .show(ctx, |ui| {
                        // Revealed inside the growing container only.
                        // (inset so the corners stay inside the container's
                        // rounding)
                        let bar_h = if crate::glass::liquid(ctx) {
                            liquid_player::HEIGHT
                        } else {
                            crate::components::toolbar::HEIGHT
                        };
                        let inset = 0.3 * bar_h * 0.5 * (1.0 - kc);
                        ui.set_clip_rect((transform.inverse() * rect.shrink(inset)).intersect(full));
                        let a = ((k - 0.12) / 0.5).clamp(0.0, 1.0);
                        ui.multiply_opacity(a * a * (3.0 - 2.0 * a));
                        now_playing::show(ui, full, state, false, &mut self.pages, &mut self.chrome, out)
                    });
                if content.inner && live {
                    self.set_now_playing(ctx, false);
                }
                if toggle && !live {
                    self.set_now_playing(ctx, closing && state.player.current.is_some());
                }
                ctx.set_transform_layer(content.response.layer_id, transform);
            }
        }
        drop(np_scope);

        let overlays_scope = crate::prof::scope("overlays");
        // Snackbars and centred popups: over the content panel, or the whole
        // window while Now Playing (or the visualizer) covers it.
        let overlay_area = if self.now_playing || self.chrome.np_covering || self.chrome.visualizer {
            ctx.content_rect()
        } else {
            self.content_rect
        };
        // Snackbars: above the floating player; on Now Playing where it
        // leaves room (the place it chose this frame).
        let np_spot = (self.now_playing || self.chrome.np_covering)
            .then(|| ctx.data(|d| d.get_temp::<(Rect, f32)>(egui::Id::new(now_playing::SNACK_SPOT))))
            .flatten();
        let bar_shown = state.player.current.is_some()
            || !state.queue.next.is_empty()
            || state.target.is_some()
            || output::handoff_visible(ctx, state).is_some();
        let snack_bottom = if theme.glass.is_some() {
            if bar_shown {
                if crate::glass::liquid(ctx) { liquid_player::HEIGHT + 14.0 + 16.0 } else { 64.0 + 16.0 + 16.0 }
            } else {
                24.0
            }
        } else {
            64.0 + 16.0 + 16.0
        };
        let snack = np_spot.unwrap_or((overlay_area, snack_bottom));
        // Top-down Escape pre-check for topmost overlays so visual Z-order
        // stays bottom-to-top (MCP dialogs always paint above lower dialogs)
        // while Escape strictly dismisses the topmost open overlay first.
        let mut top_overlay_dismissed = false;
        if artist_links::chooser_is_open(ctx)
            && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape))
        {
            artist_links::close_chooser(ctx);
            top_overlay_dismissed = true;
        } else if mcp_pair_dialog::is_open(ctx)
            && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape))
        {
            mcp_pair_dialog::close(ctx, out);
            top_overlay_dismissed = true;
        } else if karaoke_ui::is_popover_open(ctx)
            && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape))
        {
            karaoke_ui::close_popover(ctx);
            top_overlay_dismissed = true;
        }
        self.pages.overlays(ctx, state, overlay_area, snack, out);
        // The devices' window and dialogs over any page (the output
        // popover's «Добавить»), unless a page of the devices drew them.
        pages::mesh_overlays_elsewhere(root, state, &mut self.pages, out);
        self.chrome.overlays(ctx, state, out);
        self.find_song.show(ctx, state, out);
        lyrics_ui::overlays(ctx, state, out);
        karaoke_ui::overlays(ctx, state, out);
        self.mcp_pair.show(ctx, state, out);
        // «К исполнителю» of a track with several artists: which one.
        if let Some(route) = artist_links::chooser(ctx) {
            self.chrome.nav = Some(route);
        }
        drop(overlays_scope);

        if let Some(id) = self.chrome.setting.take() {
            self.pages.open_setting(id);
        }
        // «Добавить» of the output popover: the window grows out of it.
        if let Some(from) = self.chrome.output.add_device.take() {
            pages::open_add_device_from(ctx, state, &mut self.pages, from, out);
        }
        // «Настройки текста» and the «Текст песни» page, asked under the
        // lyrics.
        match lyrics_ui::take_request(ctx) {
            Some(lyrics_ui::Request::Settings) => self.pages.open_setting_group(lyrics_ui::SETTINGS),
            Some(lyrics_ui::Request::SourcesSettings) => self.pages.open_setting_group(lyrics_ui::SOURCES_SETTINGS),
            Some(lyrics_ui::Request::Page) => self.pages.pending_nav = Some(Route::Lyrics),
            None => {}
        }
        if karaoke_ui::take_settings_request(ctx) {
            self.pages
                .open_setting_group(pages::SettingId::KaraokeModel);
        }
        if let Some((seq, route)) = &state.open_route
            && *seq != self.opened_route
        {
            self.opened_route = *seq;
            self.pages.pending_nav = Some(route.clone());
        }
        if let Some(route) = self.pages.pending_nav.take() {
            if self.pages.focus_setting.is_some() && route == Route::Settings {
                self.pane = None;
                // Keep the page width stable while resolving its scroll target.
                anim::snap_f32(ctx, egui::Id::new("pane-width"), 0.0);
            }
            if self.now_playing {
                self.set_now_playing(ctx, false);
            }
            self.search.clear();
            self.search_page = false;
            self.search_preview_open = false;
            self.navigate(ctx, route, out);
            ctx.request_repaint();
        }

        let shortcuts_blocked = first_run_shown
            || top_overlay_dismissed
            || mcp_pair_dialog::is_open(ctx)
            || crate::components::Menu::shown_lately(ctx)
            || crate::components::dialog::modal_shown_lately(ctx)
            || self.pages.has_modal_overlay(ctx)
            || karaoke_ui::is_popover_open(ctx)
            || state.find_song.is_some()
            || state.tag_editor.track.is_some()
            || lyrics_ui::takes_keys(ctx)
            || self.search_preview_open
            || self.chrome.has_popover();
        if !shortcuts_blocked {
            self.shortcuts(ctx, state, out);
        }

        self.visualizer_and_fullscreen(ctx, state, out);
        self.keyboard_scroll(ctx);

        // Requests from menus: navigate (closing Now Playing), show a pane tab.
        if let Some(route) = self.chrome.nav.take() {
            if self.now_playing {
                self.set_now_playing(ctx, false);
            }
            self.search.clear();
            self.search_page = false;
            self.search_preview_open = false;
            let section_key = std::mem::take(&mut self.section_key);
            // Ctrl+1…6 and a section's own link: it starts at its top.
            if Self::destinations().contains(&route) {
                self.pick_section(ctx, route, state, out);
            } else {
                let arrived = self.route() != &route;
                self.navigate(ctx, route.clone(), out);
                if section_key {
                    self.to_section_root(&route, state, arrived);
                }
            }
        }
        if let Some(tab) = self.chrome.open_pane.take() {
            if tab.on(&state.prefs) {
                self.pane = Some(tab);
            } else if tab == PaneTab::Lyrics {
                // No lyrics in the side pane: Now Playing shows them.
                self.set_now_playing(ctx, true);
                self.chrome.np_ask = Some(NpSlot::Lyrics);
            }
        }
        // A torrent search for a better copy shows its results on the search page.
        let query = out[first_cmd..].iter().rev().find_map(|c| match c {
            Command::SearchTorrents(q) => Some(q.clone()),
            _ => None,
        });
        if let Some(q) = query {
            if self.now_playing {
                self.set_now_playing(ctx, false);
            }
            self.search = q.clone();
            self.search_page = true;
            self.search_preview_open = false;
            // Enter in the bar sent it already.
            if self.search_sent != q {
                self.search_sent = q.clone();
                out.push(Command::Search(q));
            }
        }

        // Esc last: open dialogs, menus and sheets take it first. Order:
        // visualizer (in `shortcuts`), dialogs, sheet, Now Playing, track info,
        // search preview, search page, search text, back.
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            let compact = size_class(ctx.content_rect().width()) == SizeClass::Compact;
            if (self.now_playing || (compact && !compact_page(self.route()))) && self.chrome.np_slot != NpSlot::None {
                self.chrome.np_slot = NpSlot::None;
            } else if self.now_playing {
                self.set_now_playing(ctx, false);
            } else if self.pane == Some(PaneTab::Info) {
                // Track info is a look-up opened from a menu: Esc puts it away.
                self.pane = None;
            } else if self.search_preview_open {
                self.search_preview_open = false;
                self.search.clear();
                if let Some(f) = ctx.memory(|m| m.focused()) {
                    ctx.memory_mut(|m| m.surrender_focus(f));
                }
            } else if self.search_page {
                self.search_page = false;
                self.search.clear();
                if let Some(f) = ctx.memory(|m| m.focused()) {
                    ctx.memory_mut(|m| m.surrender_focus(f));
                }
            } else if !self.search.is_empty() {
                self.search.clear();
            } else if self.pages.bar_filters_library(self.route()) && self.pages.clear_library_filter() {
                // The library's filter (the bar there) empties first.
            } else if *self.route() == Route::Devices && self.pages.mesh.map.close() {
                // On Mesh, Esc closes the open device passport first.
            } else if compact && compact_page(self.route()) {
                self.navigate(ctx, Route::Home, out);
            } else {
                self.back(ctx, out);
            }
        }
        // Kept between openings: the lyrics or the queue, not the track's
        // info (while it is up, what was kept stays as it is).
        if self.chrome.np_slot != NpSlot::Info && self.chrome.np_saved != Some(self.chrome.np_slot) {
            self.chrome.np_saved = Some(self.chrome.np_slot);
            // Preserve any other preference edited during this frame.
            if let Some(Command::SetPrefs(prefs)) = out[first_cmd..].iter_mut().rev().find(|c| matches!(c, Command::SetPrefs(_))) {
                prefs.np_slot = self.chrome.np_slot;
            } else {
                out.push(Command::SetPref(nikgob_view::PrefPatch::NpSlot(self.chrome.np_slot)));
            }
        }
    }

    fn shortcuts(&mut self, ctx: &Context, state: &ViewState, out: &mut Vec<Command>) {
        // An active MCP client approval dialog sits above the visualizer and
        // every page shortcut: Esc denies it instead of dismissing what is
        // underneath, and background hotkeys pause until it is answered.
        if mcp_pair_dialog::is_open(ctx) {
            if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
                mcp_pair_dialog::close(ctx, out);
            }
            return;
        }
        // The lyrics editor takes Space, Enter and the arrows while it is up.
        let typing = (ctx.memory(|m| m.focused().is_some()) && ctx.egui_wants_keyboard_input()) || lyrics_ui::takes_keys(ctx);
        let now_playing_open = self.now_playing || (size_class(ctx.content_rect().width()) == SizeClass::Compact && !compact_page(self.route()));
        let mut previous = false;
        let mut go = None;
        let mut queue = false;
        let mut sound = None;
        let mut toggle = false;
        let mut focus_search = false;
        let mut np_slot_toggled = false;
        ctx.input_mut(|i| {
            // Ctrl+1…6 follow the rail’s destination order.
            for (n, key) in [Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5, Key::Num6].into_iter().enumerate() {
                if i.consume_key(Modifiers::COMMAND, key) {
                    go = Some(n);
                }
            }
            if i.consume_key(Modifiers::NONE, Key::F11) {
                self.f11 = true;
            }
            if i.consume_key(Modifiers::NONE, Key::F12) {
                self.chrome.visualizer = !self.chrome.visualizer;
            }
            if self.chrome.visualizer && i.consume_key(Modifiers::NONE, Key::Escape) {
                self.chrome.visualizer = false;
            }
            if !now_playing_open
                && !self.chrome.visualizer
                && (i.consume_key(Modifiers::COMMAND, Key::K) || i.consume_key(Modifiers::COMMAND, Key::F))
            {
                focus_search = true;
            }
            // Ctrl+Q: the queue, on Now Playing.
            if (now_playing_open || state.player.current.is_some()) && i.consume_key(Modifiers::COMMAND, Key::Q) {
                queue = true;
            }
            if i.consume_key(Modifiers::COMMAND, Key::L)
                && let Some(t) = &state.player.current
            {
                out.push(Command::Like(nikgob_view::LikeTarget::Track(t.id), !t.liked));
            }
            if i.consume_key(Modifiers::COMMAND, Key::ArrowRight) {
                out.push(Command::Next);
            }
            if i.consume_key(Modifiers::COMMAND, Key::ArrowLeft) {
                previous = true;
            }
            if typing || focus_search {
                return;
            }
            if !self.chrome.visualizer
                && now_playing_open
                && i.consume_key(Modifiers::NONE, Key::L)
            {
                self.chrome.np_slot.toggle(NpSlot::Lyrics);
                np_slot_toggled = true;
            }
            if !self.chrome.visualizer && now_playing_open && i.consume_key(Modifiers::NONE, Key::Q) {
                self.chrome.np_slot.toggle(NpSlot::Queue);
                np_slot_toggled = true;
            }
            if i.consume_key(Modifiers::NONE, Key::Space) {
                toggle = true;
            }
            // The sound sheet: the playing track's speed, the equalizer.
            if i.consume_key(Modifiers::NONE, Key::S) {
                sound = Some(pages::sound::Tab::Speed);
            }
            if i.consume_key(Modifiers::NONE, Key::E) {
                sound = Some(pages::sound::Tab::Equalizer);
            }
            // «Таймер сна»: 15, 30, 45, 60, 90 minutes, then off.
            if i.consume_key(Modifiers::NONE, Key::T) {
                let p = &state.player;
                // A timer whose end is not known yet steps on as a short one.
                let left = p.sleep.as_ref().map(|t| t.left(p, std::time::Instant::now()).unwrap_or_default());
                out.push(Command::SleepTimer(nikgob_view::sleep_key_step(left)));
            }
            // The developer profile: the playing track from YouTube Music.
            if nikgob_view::dev::profile() && state.player.current.is_some() && i.consume_key(Modifiers::NONE, Key::Y) {
                out.push(Command::PlayFromYoutube);
            }
            if i.consume_key(Modifiers::NONE, Key::ArrowRight) {
                out.push(Command::SeekBy(5_000));
            }
            if i.consume_key(Modifiers::NONE, Key::ArrowLeft) {
                out.push(Command::SeekBy(-5_000));
            }
            if self.now_playing {
                let max_vol = state.prefs.volume_boost.max_volume();
                if i.consume_key(Modifiers::NONE, Key::ArrowUp) {
                    out.push(Command::SetVolume((state.player.volume + 0.05).min(max_vol)));
                }
                if i.consume_key(Modifiers::NONE, Key::ArrowDown) {
                    out.push(Command::SetVolume((state.player.volume - 0.05).max(0.0)));
                }
            }
        });
        if focus_search {
            self.search_focus = true;
            if !now_playing_open && !self.chrome.visualizer {
                ctx.memory_mut(|m| m.request_focus(egui::Id::new("main-search").with("edit")));
            }
            ctx.request_repaint();
        }
        if np_slot_toggled {
            ctx.request_repaint();
        }
        if toggle {
            self.chrome.toggle_play(ctx, state, out);
        }
        if previous {
            chrome::press_previous(ctx, state, out);
        }
        if let Some(tab) = sound {
            pages::sound::toggle(ctx, tab, state);
        }
        if queue {
            self.toggle_queue(ctx, now_playing_open, out);
        }
        if let Some(n) = go {
            self.chrome.nav = Some(Self::destinations()[n].clone());
            self.section_key = state.prefs.nav_root;
        }
        // The mouse's side buttons (and Alt+arrows) walk the history like a
        // browser; back first closes Now Playing.
        let (mouse_back, mouse_forward) = ctx.input_mut(|i| {
            (
                i.pointer.button_released(egui::PointerButton::Extra1) || i.consume_key(Modifiers::ALT, Key::ArrowLeft),
                i.pointer.button_released(egui::PointerButton::Extra2) || i.consume_key(Modifiers::ALT, Key::ArrowRight),
            )
        });
        if !self.chrome.visualizer {
            if mouse_back {
                if self.now_playing {
                    self.set_now_playing(ctx, false);
                } else if !self.history_back(ctx, out) {
                    self.back(ctx, out);
                }
            }
            if mouse_forward && !self.now_playing {
                self.history_forward(ctx, out);
            }
        }
    }

    /// Routes unconsumed page-navigation keys (`PageUp`, `PageDown`, `Home`,
    /// `End`, `ArrowUp`, `ArrowDown`) to the main page scroll after menus,
    /// overlays, and dialogs have had first chance to consume them.
    fn keyboard_scroll(&mut self, ctx: &Context) {
        let now_playing_open = self.now_playing
            || (size_class(ctx.content_rect().width()) == SizeClass::Compact && !compact_page(self.route()));
        if now_playing_open
            || self.chrome.visualizer
            || self.search_preview_open
            || crate::components::Menu::shown_lately(ctx)
            || lyrics_ui::takes_keys(ctx)
            || ctx.top_layer_id().is_some_and(|l| l.order >= egui::Order::Tooltip)
        {
            return;
        }
        let typing = ctx.memory(|m| m.focused().is_some()) && ctx.egui_wants_keyboard_input();
        if typing {
            return;
        }
        use pages::KbdScroll;
        let cmd = ctx.input_mut(|i| {
            if i.consume_key(Modifiers::NONE, Key::PageDown) {
                Some(KbdScroll::PageDown)
            } else if i.consume_key(Modifiers::NONE, Key::PageUp) {
                Some(KbdScroll::PageUp)
            } else if i.consume_key(Modifiers::NONE, Key::Home) {
                Some(KbdScroll::Top)
            } else if i.consume_key(Modifiers::NONE, Key::End) {
                Some(KbdScroll::Bottom)
            } else if i.consume_key(Modifiers::NONE, Key::ArrowDown) {
                Some(KbdScroll::StepDown)
            } else if i.consume_key(Modifiers::NONE, Key::ArrowUp) {
                Some(KbdScroll::StepUp)
            } else {
                None
            }
        });
        if let Some(cmd) = cmd {
            self.pages.request_kbd_scroll(cmd);
            ctx.request_repaint();
        }
    }
}

#[cfg(test)]
mod mcp_escape_tests {
    use super::*;

    #[test]
    fn active_mcp_dialog_takes_escape_priority_over_visualizer_and_shortcuts() {
        let ctx = Context::default();
        let mut fonts = egui::FontDefinitions::default();
        crate::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        crate::icons::install(&ctx);

        let mut ui = Md3eUi::new();
        ui.fullscreen_allowed = false;
        ui.chrome.visualizer = true;

        let mut state = ViewState::default();
        state.prefs.reduced_motion = true;
        state.mcp_pair.push(nikgob_view::PendingMcpClient {
            id: "viz-req".into(),
            client_name: "Claude Desktop".into(),
            requested: nikgob_view::McpScope::Owner,
            source: "127.0.0.1".into(),
            expires_unix_ms: mcp_pair_dialog::wall_ms() + 60_000,
        });

        let mut time = 0.0;
        let mut step = |ui: &mut Md3eUi, st: &ViewState, key: Option<Key>| -> Vec<Command> {
            time += 0.2;
            let events = key
                .into_iter()
                .map(|key| egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Modifiers::NONE,
                })
                .collect();
            let mut out = Vec::new();
            let mut done = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0))),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |root| ui.frame(root, st, &mut out),
            );
            done.textures_delta.clear();
            out
        };

        for _ in 0..3 {
            let out = step(&mut ui, &state, None);
            assert!(out.is_empty());
        }
        assert!(mcp_pair_dialog::is_open(&ctx));
        assert!(ui.chrome.visualizer);

        // Background hotkeys (F12 / Space) are blocked while the MCP dialog is open.
        let out = step(&mut ui, &state, Some(Key::F12));
        assert!(out.is_empty());
        assert!(ui.chrome.visualizer);
        let out = step(&mut ui, &state, Some(Key::Space));
        assert!(out.is_empty());

        // Escape denies the MCP dialog first without closing the visualizer underneath.
        let out = step(&mut ui, &state, Some(Key::Escape));
        assert!(
            out.contains(&Command::DenyMcpPair {
                id: "viz-req".into()
            }),
            "Escape must deny active MCP dialog: {out:?}"
        );
        assert!(!mcp_pair_dialog::is_open(&ctx));
        assert!(
            ui.chrome.visualizer,
            "visualizer must stay open when Escape dismisses MCP dialog"
        );

        // Next Escape after the dialog is gone closes the visualizer.
        state.mcp_pair.clear();
        step(&mut ui, &state, None);
        step(&mut ui, &state, Some(Key::Escape));
        assert!(!ui.chrome.visualizer);
    }

    #[test]
    fn active_mcp_approval_takes_escape_priority_over_visualizer_and_shortcuts() {
        let ctx = Context::default();
        let mut fonts = egui::FontDefinitions::default();
        crate::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        crate::icons::install(&ctx);

        let mut ui = Md3eUi::new();
        ui.fullscreen_allowed = false;
        ui.chrome.visualizer = true;

        let mut state = ViewState::default();
        state.prefs.reduced_motion = true;
        state.mcp_approvals.push(nikgob_view::PendingMcpApproval {
            id: "ap_viz".into(),
            client_name: "MCP: Claude Desktop".into(),
            action: "trash".into(),
            summary: "Move 1 track to Trash".into(),
            affected: 1,
            items_preview: vec!["Song".into()],
            reversible: true,
            expires_unix_ms: mcp_pair_dialog::wall_ms() + 60_000,
        });

        let mut time = 0.0;
        let mut step = |ui: &mut Md3eUi, st: &ViewState, key: Option<Key>| -> Vec<Command> {
            time += 0.2;
            let events = key
                .into_iter()
                .map(|key| egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Modifiers::NONE,
                })
                .collect();
            let mut out = Vec::new();
            let mut done = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0))),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |root| ui.frame(root, st, &mut out),
            );
            done.textures_delta.clear();
            out
        };

        for _ in 0..3 {
            assert!(step(&mut ui, &state, None).is_empty());
        }
        assert!(mcp_pair_dialog::is_open(&ctx));

        // Escape denies the destructive approval first without closing the visualizer.
        let out = step(&mut ui, &state, Some(Key::Escape));
        assert!(out.contains(&Command::DenyMcpAction { id: "ap_viz".into() }));
        assert!(!mcp_pair_dialog::is_open(&ctx));
        assert!(ui.chrome.visualizer);

        // Next Escape after clearing approvals closes the visualizer.
        state.mcp_approvals.clear();
        step(&mut ui, &state, None);
        step(&mut ui, &state, Some(Key::Escape));
        assert!(!ui.chrome.visualizer);
    }

    #[test]
    fn ctrl_k_focuses_search_and_routes_next_key_without_firing_shortcut() {
        let ctx = Context::default();
        let mut fonts = egui::FontDefinitions::default();
        crate::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        crate::icons::install(&ctx);

        let mut ui = Md3eUi::new();
        ui.fullscreen_allowed = false;

        let mut state = ViewState::default();
        state.prefs.reduced_motion = true;
        state.prefs.first_run = false;

        let mut time = 0.0;
        let mut run = |ui: &mut Md3eUi, events: Vec<egui::Event>| -> egui::FullOutput {
            time += 0.2;
            let mut out = Vec::new();
            let mut done = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0))),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |root| ui.frame(root, &state, &mut out),
            );
            done.textures_delta.clear();
            done
        };

        for _ in 0..3 {
            run(&mut ui, Vec::new());
        }

        // Ctrl+K focuses main-search immediately and requests a repaint.
        let out = run(
            &mut ui,
            vec![egui::Event::Key {
                key: Key::K,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::COMMAND,
            }],
        );
        assert!(
            out.viewport_output[&egui::ViewportId::ROOT]
                .repaint_delay
                .is_zero(),
            "Ctrl+K must request an immediate repaint"
        );
        assert!(
            ctx.memory(|m| m.has_focus(egui::Id::new("main-search").with("edit"))),
            "Ctrl+K must focus main-search edit"
        );

        // Immediately typing 'e' without an intervening idle frame goes into
        // search text and does NOT fire the single-letter Equalizer shortcut.
        run(
            &mut ui,
            vec![
                egui::Event::Key {
                    key: Key::E,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Modifiers::NONE,
                },
                egui::Event::Text("e".into()),
            ],
        );
        assert_eq!(ui.search, "e");
        assert!(
            !pages::sound::is_open(&ctx),
            "typing 'e' after Ctrl+K must not open the sound panel"
        );

        // Dismiss search, then verify 'E' opens sound panel and requests repaint.
        run(
            &mut ui,
            vec![egui::Event::Key {
                key: Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            }],
        );
        run(&mut ui, Vec::new());
        let eq_out = run(
            &mut ui,
            vec![egui::Event::Key {
                key: Key::E,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            }],
        );
        assert!(pages::sound::is_open(&ctx));
        assert!(
            eq_out.viewport_output[&egui::ViewportId::ROOT]
                .repaint_delay
                .is_zero(),
            "E shortcut must request an immediate repaint"
        );
    }

    #[test]
    fn incoming_mcp_dialog_auto_closes_karaoke_popover() {
        let ctx = Context::default();
        let mut fonts = egui::FontDefinitions::default();
        crate::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        crate::icons::install(&ctx);

        let mut ui = Md3eUi::new();
        ui.fullscreen_allowed = false;

        let mut state = ViewState::default();
        state.prefs.reduced_motion = true;
        state.prefs.first_run = false;
        state.karaoke.available = true;
        state.karaoke.active = true;
        state.player.current = Some(nikgob_view::TrackRow {
            id: nikgob_view::TrackId::new(),
            title: "Song".into(),
            artist: "Artist".into(),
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

        let mut time = 0.0;
        let mut step = |ui: &mut Md3eUi, st: &ViewState| {
            time += 0.2;
            let mut out = Vec::new();
            let mut done = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0))),
                    time: Some(time),
                    ..Default::default()
                },
                |root| ui.frame(root, st, &mut out),
            );
            done.textures_delta.clear();
        };

        karaoke_ui::open_popover_for_test(
            &ctx,
            Rect::from_min_size(pos2(500.0, 720.0), vec2(80.0, 32.0)),
        );
        step(&mut ui, &state);
        assert!(karaoke_ui::is_popover_open(&ctx));

        state.mcp_pair.push(nikgob_view::PendingMcpClient {
            id: "mcp-over-karaoke".into(),
            client_name: "Claude Desktop".into(),
            requested: nikgob_view::McpScope::Guest,
            source: "127.0.0.1".into(),
            expires_unix_ms: mcp_pair_dialog::wall_ms() + 60_000,
        });
        step(&mut ui, &state);
        assert!(
            !karaoke_ui::is_popover_open(&ctx),
            "incoming MCP dialog must auto-close karaoke popover so scrim never covers dialog"
        );
        assert!(mcp_pair_dialog::is_open(&ctx));
    }
}
