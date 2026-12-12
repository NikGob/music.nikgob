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
mod liquid;
mod liquid_player;
mod lyrics;
mod lyrics_front;
pub mod lyrics_ui;
mod output;
mod pages;
mod pane;
pub mod phone;
mod player_bar;
mod sleep_ui;
mod sidebar;
mod sonic_route;
mod sound_quality;
pub(crate) mod stage;
#[cfg(any(feature = "dev", test))]
pub mod sweep;
mod tag_editor;
mod theme;
mod visualizer;
mod zoom;
#[cfg(test)]
mod tests;

pub mod now_playing;
pub use pages::brand;
pub use chrome::{PENDING_PLAY_S, settle_pending_play};
pub use output::{HandoffPeer, handoff_candidate, handoff_dismiss, handoff_visible};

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
const SEARCH_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(90);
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
            Route::Home | Route::Library(_) | Route::Downloads(_) | Route::Stats | Route::Settings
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
        let Some(prev) = self.past.pop() else { return false };
        self.future.push(self.place());
        self.arrive(ctx, prev, -1.0, out);
        true
    }

    /// Back again to where history-back came from.
    pub fn history_forward(&mut self, ctx: &Context, out: &mut Vec<Command>) -> bool {
        let Some(next) = self.future.pop() else { return false };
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
    fn note_tab_switch(&mut self) {
        let now = self.place();
        // (Settings turning to the tab of a row a link asked for is part
        // of that one step.)
        if let Some(seen) = self.seen.take()
            && seen.stack == now.stack
            && seen.tabs != now.tabs
            && self.pages.focus_setting.is_none()
        {
            self.remember_place(seen);
            self.pages.scroll_to(self.route().clone(), 0.0);
        }
        self.seen = Some(now);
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
        let t = anim::now(ctx);
        let spring = anim::effective(ctx, Theme::get(ctx).motion.default_spatial);
        self.nav_anim.snap(1.0);
        self.nav_anim.animate_to(0.0, spring, t);
    }

    /// The queue lives on Now Playing (the main window has no queue pane):
    /// the player bar's queue button and Ctrl+Q open Now Playing with the
    /// queue beside the cover, and put the queue away where it shows.
    fn toggle_queue(&mut self, ctx: &Context, now_playing_open: bool, out: &mut Vec<Command>) {
        if now_playing_open && self.chrome.np_slot == NpSlot::Queue {
            self.chrome.np_slot = NpSlot::None;
            return;
        }
        self.show_queue(ctx, out);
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
        self.chrome.wheel(ctx, state, out);
        self.shortcuts(ctx, state, out);
        let theme = Theme::get(ctx);
        let s = theme.scheme;
        // Now Playing open all the way hides the shell under its opaque
        // surface: the pages are not laid out for nothing (with the side
        // pane's lyrics they cost more than Now Playing itself).
        let covered = self.now_playing && self.np_anim.value(anim::now(ctx)) >= 0.999;
        // So does the visualizer once it has faded in (open since the
        // frame before: the frame it opens on still draws the shell under
        // its fade). Keys and the state still go through.
        let viz_covers = self.viz_was_open && self.chrome.visualizer && self.chrome.viz.covers(anim::now(ctx));
        let covered = covered || viz_covers;
        // Shown again only if the page lays out and asks for it.
        self.stage.visible = false;

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(s.surface))
            .show(root, |ui| {
                let full = ui.max_rect();
                // The first run takes the whole window, before the shell.
                if pages::first_run::shown(state, &mut self.pages) {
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
        let overlays_scope = crate::prof::scope("overlays");

        // Requests pages made this frame.
        self.note_tab_switch();
        if std::mem::take(&mut self.pages.go_back) {
            self.back(ctx, out);
        }
        if let Some(tab) = self.pages.open_pane.take() {
            self.pane = Some(tab);
        }
        // Snackbars and centred popups: over the content panel, or the whole
        // window while Now Playing (or the visualizer) covers it.
        let overlay_area = if self.now_playing || self.chrome.np_covering || self.chrome.visualizer {
            ctx.content_rect()
        } else {
            self.content_rect
        };
        // Snackbars: above the floating player; on Now Playing where it
        // leaves room (the place it chose last frame).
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
        self.pages.overlays(ctx, state, overlay_area, snack, out);
        // The devices' window and dialogs over any page (the output
        // popover's «Добавить»), unless a page of the devices drew them.
        pages::mesh_overlays_elsewhere(root, state, &mut self.pages, out);
        self.chrome.overlays(ctx, state, out);
        self.find_song.show(ctx, state, out);
        lyrics_ui::overlays(ctx, state, out);
        // «К исполнителю» of a track with several artists: which one.
        if let Some(route) = artist_links::chooser(ctx) {
            self.chrome.nav = Some(route);
        }

        drop(overlays_scope);
        let _np_scope = crate::prof::scope("np");
        // Now Playing overlay, transformed out of the floating player: the
        // container grows from the pill to the window while the content,
        // laid out for the full window, scales up from the pill and fades in.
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
                let kc = k.clamp(0.0, 1.0);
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
                    self.np_live = !closing && k > 0.9;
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
                // centre; the spring's overshoot gives it a little bounce.
                let pivot = from.center().lerp(full.center(), kc).to_vec2();
                let scale = 0.86 + 0.14 * k;
                let lift = (from.center().y - full.center().y) * (1.0 - kc) * 0.25;
                let transform = egui::emath::TSTransform::from_translation(pivot + vec2(0.0, lift))
                    * egui::emath::TSTransform::from_scaling(scale)
                    * egui::emath::TSTransform::from_translation(-pivot);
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
            Some(lyrics_ui::Request::Page) => self.pages.pending_nav = Some(Route::Lyrics),
            None => {}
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

        self.visualizer_and_fullscreen(ctx, state, out);

        // Requests from menus: navigate (closing Now Playing), show a pane tab.
        if let Some(route) = self.chrome.nav.take() {
            if self.now_playing {
                self.set_now_playing(ctx, false);
            }
            self.search.clear();
            self.search_page = false;
            self.search_preview_open = false;
            let section_key = std::mem::take(&mut self.section_key);
            // Ctrl+1…5 and a section's own link: it starts at its top.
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
        // The lyrics editor takes Space, Enter and the arrows while it is up.
        let typing = (ctx.memory(|m| m.focused().is_some()) && ctx.egui_wants_keyboard_input()) || lyrics_ui::takes_keys(ctx);
        let now_playing_open = self.now_playing || (size_class(ctx.content_rect().width()) == SizeClass::Compact && !compact_page(self.route()));
        let mut previous = false;
        let mut go = None;
        let mut queue = false;
        let mut sound = None;
        let mut toggle = false;
        ctx.input_mut(|i| {
            // Ctrl+1…5: the rail's destinations.
            for (n, key) in [Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5].into_iter().enumerate() {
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
            if i.consume_key(Modifiers::COMMAND, Key::K) || i.consume_key(Modifiers::COMMAND, Key::F) {
                self.search_focus = true;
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
            if typing {
                return;
            }
            if !self.chrome.visualizer
                && now_playing_open
                && i.consume_key(Modifiers::NONE, Key::L)
            {
                self.chrome.np_slot.toggle(NpSlot::Lyrics);
            }
            if !self.chrome.visualizer && now_playing_open && i.consume_key(Modifiers::NONE, Key::Q) {
                self.chrome.np_slot.toggle(NpSlot::Queue);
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

    fn layout(
        &mut self,
        ui: &mut Ui,
        full: Rect,
        class: SizeClass,
        state: &ViewState,
        out: &mut Vec<Command>,
    ) {
        let ctx = ui.ctx().clone();
        let theme = Theme::get(&ctx);
        let s = theme.scheme;
        let liquid = crate::glass::liquid(&ctx);
        let sea = crate::glass::sea(&ctx);
        let glass = theme.glass.is_some();

        // Rail.
        // "Always compact": icons only, whatever the window size.
        let compact_rail = state.prefs.rail_compact;
        let can_toggle = class >= SizeClass::Large && !compact_rail;
        let wants_expanded = self.rail_expanded && can_toggle;
        let expansion = anim::fraction(
            &ctx,
            egui::Id::new("rail-expansion"),
            if wants_expanded { 1.0 } else { 0.0 },
            // Widths move the whole layout: no bounce, or everything wobbles.
            theme.motion.default_spatial.without_bounce(),
        );
        let rail_w = if liquid { sidebar::width(expansion) } else { rail::width(expansion) };
        let rail_slot = rail_w;
        let rail_rect = Rect::from_min_size(full.min, vec2(rail_w, full.height()));

        // Supporting pane (inline on Large/XL). A part turned off in
        // Settings closes, and the pane comes back on a part that is on.
        if self.pane.is_some_and(|t| !t.on(&state.prefs)) {
            self.pane = None;
        }
        if let Some(t) = PaneTab::ALL.into_iter().find(|t| t.on(&state.prefs))
            && !self.last_pane.on(&state.prefs)
        {
            self.last_pane = t;
        }
        let inline_pane = class >= SizeClass::Large;
        // Dropping below Large turns the inline pane into a modal sheet: do
        // not pop it open over the content just because it was visible.
        if !inline_pane && self.was_inline {
            self.pane = None;
        }
        self.was_inline = inline_pane;
        let pane_target = if inline_pane && self.pane.is_some() {
            if class == SizeClass::ExtraLarge { 412.0 } else { 360.0 }
        } else {
            0.0
        };
        let pane_w = anim::f32(
            &ctx,
            egui::Id::new("pane-width"),
            pane_target,
            theme.motion.default_spatial.without_bounce(),
        )
        .max(0.0);
        let gap = 24.0 * (pane_w / 360.0).min(1.0);
        let content = Rect::from_min_max(
            pos2(full.left() + rail_slot, full.top()),
            pos2(full.right() - pane_w - gap, full.bottom()),
        );
        self.content_rect = content;

        self.rail(ui, rail_rect, expansion, can_toggle, state, out);
        // Rail collapse toggle on Large+, in the rail's top space (gone
        // when the rail is always compact).
        // Liquid Glass's sidebar renders its own collapse/expand button in
        // both expanded and compact modes.
        if can_toggle && !liquid {
            // Centred over the FAB icon (x 48 collapsed, 40 expanded).
            // In Sea Glass, sit inside the glass island head aligned with the top bar.
            let toggle_y = if sea { 14.0 } else { 2.0 };
            let r = Rect::from_min_size(rail_rect.min + vec2(28.0 - 8.0 * expansion, toggle_y), vec2(40.0, 40.0));
            let mut tui = ui.new_child(UiBuilder::new().max_rect(r).id_salt("rail-toggle"));
            let expanded = self.rail_expanded;
            let draw_toggle = |tui: &mut Ui| {
                tui.add(
                    crate::components::IconButton::new(if expanded { Icon::ChevronLeft } else { Icon::ChevronRight })
                        .size(crate::components::Size::S)
                        .tooltip(if expanded { nikgob_core::i18n::pages().collapse_menu } else { nikgob_core::i18n::pages().expand_menu }),
                )
                .clicked()
            };
            let clicked = if sea {
                crate::glass::with_glass_scope(&ctx, || draw_toggle(&mut tui))
            } else {
                draw_toggle(&mut tui)
            };
            if clicked {
                self.rail_expanded = !expanded;
            }
        }
        let route = self.route().clone();

        // Content panel: search bar on top, page under it, player floating.
        let margin = class.margin();
        let inner = content.shrink2(vec2(margin, 0.0));
        let search_focused = ctx.memory(|m| m.has_focus(egui::Id::new("main-search").with("edit")));
        let search_wide = search_focused || !self.search.is_empty() || !self.pages.library_filter().is_empty();
        // Liquid Glass: a light top bar with a compact capsule on the right
        // aligned at y_center = 35 with the sidebar head.
        // Sea Glass: a balanced 46 dp capsule beside history buttons at y_center = 37.
        // Material 3 Expressive: full-width 56 dp search bar untouched.
        let search_rect = if liquid {
            let w = anim::f32(
                &ctx,
                egui::Id::new("liquid-search-w"),
                if search_wide { 420.0 } else { 300.0 },
                theme.motion.default_spatial.without_bounce(),
            );
            let w = w.min(inner.width() - 104.0).max(160.0);
            Rect::from_min_size(pos2(inner.right() - w, content.top() + 15.0), vec2(w, 40.0))
        } else if sea {
            let hist_span = 38.0 + 8.0 + 38.0 + 16.0;
            let avail_after_hist = (inner.width() - hist_span).max(160.0);
            let target_w = if search_wide { 640.0 } else { 520.0 };
            let w = anim::f32(
                &ctx,
                egui::Id::new("sea-search-w"),
                target_w,
                theme.motion.default_spatial.without_bounce(),
            )
            .min(avail_after_hist)
            .max(160.0_f32.min(avail_after_hist));
            let span_left = inner.left() + hist_span;
            let ideal_x = inner.center().x - w * 0.5;
            let x = ideal_x.clamp(span_left, (inner.right() - w).max(span_left));
            Rect::from_min_size(pos2(x, content.top() + 14.0), vec2(w, 46.0))
        } else {
            Rect::from_min_size(inner.min + vec2(0.0, 16.0), vec2(inner.width(), 56.0))
        };
        // Liquid Glass only: the page runs edge to edge under the floating
        // top bar (its first rows start below it and scroll up under it);
        // Settings, «Карта сети» and the search page keep their own heads.
        // Sea Glass clips cleanly below the search capsule so content never
        // parks behind or above the search bar.
        let edge_to_edge = liquid
            && !matches!(route, Route::Settings | Route::Devices)
            && !(self.search_page && !self.search.trim().is_empty());
        let page_rect = if edge_to_edge {
            Rect::from_min_max(pos2(inner.left(), content.top()), inner.max)
        } else if sea {
            Rect::from_min_max(pos2(inner.left(), search_rect.bottom() + 12.0), inner.max)
        } else {
            Rect::from_min_max(pos2(inner.left(), search_rect.bottom() + 16.0), inner.max)
        };
        self.pages.top_inset = if edge_to_edge { search_rect.bottom() + 15.0 - content.top() } else { 0.0 };
        // History ← and → in their own tight Order::Middle Area (both Liquid
        // Glass and Sea Glass), leaving the gap between them and Search open
        // for page interaction.
        if liquid || sea {
            let (btn_sz, y_off, back_id, fwd_id) = if liquid {
                (36.0, 2.0, "liquid-back", "liquid-forward")
            } else {
                (38.0, 4.0, "sea-back", "sea-forward")
            };
            let back = Rect::from_min_size(pos2(inner.left(), search_rect.top() + y_off), vec2(btn_sz, btn_sz));
            let forward = back.translate(vec2(btn_sz + 8.0, 0.0));
            let mut go_back = false;
            let mut go_forward = false;
            let can_back = !self.past.is_empty() || self.stack.len() > 1;
            let can_forward = !self.future.is_empty();
            chrome_area(&ctx, "md3e-chrome-history", back.union(forward), |hist_ui| {
                let common = nikgob_core::i18n::common();
                if liquid::glass_button(hist_ui, back, egui::Id::new(back_id), Icon::ChevronLeft, can_back, common.back).clicked() {
                    go_back = true;
                }
                if liquid::glass_button(hist_ui, forward, egui::Id::new(fwd_id), Icon::ChevronRight, can_forward, common.forward).clicked() {
                    go_forward = true;
                }
            });
            if go_back && !self.history_back(&ctx, out) {
                self.back(&ctx, out);
            }
            if go_forward {
                self.history_forward(&ctx, out);
            }
        }

        if std::mem::take(&mut self.pages.focus_search) {
            self.search_focus = true;
        }
        // One field: on Библиотека (when not on the Search Page) the bar filters
        // the library (Enter or «Искать везде» opens the full Search Page);
        // elsewhere typing opens a compact Preview Dropdown over the current page,
        // and Enter / «Все результаты» opens the dedicated Search Page.
        let on_settings = route == Route::Settings;
        let mut draw_search = |bar_ui: &mut Ui| {
            if self.search.is_empty() && !self.search_page && self.pages.bar_filters_library(&route) {
                self.search_preview_open = false;
                self.search_preview_rect = Rect::NOTHING;
                pages::library_bar(bar_ui, search_rect, &mut self.pages, &mut self.search_focus, out);
            } else {
                let bar = pages::search_bar(bar_ui, search_rect, &mut self.search, &mut self.search_focus, self.search_page);
                let pasted = ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Paste(_))));
                if bar.escaped {
                    ctx.input_mut(|i| {
                        i.consume_key(Modifiers::NONE, Key::Escape);
                    });
                    if self.search_preview_open || self.search_page || !self.search.is_empty() {
                        self.search_preview_open = false;
                        self.search_page = false;
                        self.search.clear();
                        if let Some(f) = ctx.memory(|m| m.focused()) {
                            ctx.memory_mut(|m| m.surrender_focus(f));
                        }
                    }
                } else {
                    if bar.back_clicked {
                        self.search.clear();
                        self.search_page = false;
                        self.search_preview_open = false;
                    } else if bar.cleared {
                        self.search_page = false;
                        self.search_preview_open = true;
                    }
                    if bar.edited {
                        self.search_edited = Some(std::time::Instant::now());
                        if !self.search_page {
                            self.search_preview_open = true;
                        }
                        if self.search.trim().is_empty() && self.search_page {
                            self.search_page = false;
                            self.search_preview_open = true;
                        }
                    } else if bar.focused && !self.search_page {
                        self.search_preview_open = true;
                    }

                    if (bar.submitted || (bar.edited && pasted)) && looks_like_music_url(&self.search) {
                        let url = self.search.trim().to_owned();
                        self.search.clear();
                        self.search_page = false;
                        self.search_preview_open = false;
                        self.search_sent.clear();
                        self.search_edited = None;
                        out.push(Command::OpenUrl(url));
                    } else if bar.submitted && !self.search.trim().is_empty() {
                        // Enter: open the dedicated Search Page immediately & save to history.
                        self.search_page = true;
                        self.search_preview_open = false;
                        self.search_edited = None;
                        Self::remember_search(state, &self.search, out);
                        if state.prefs.prowlarr_configured {
                            out.push(Command::SearchTorrents(self.search.trim().to_owned()));
                        }
                    }

                    // Dismiss preview dropdown on a pointer press outside both the bar and dropdown,
                    // or when the window loses focus.
                    if self.search_preview_open && !self.search_page {
                        let clicked_outside = ctx.input(|i| {
                            !i.focused
                                || (i.pointer.any_pressed()
                                    && i.pointer.interact_pos().is_some_and(|p| {
                                        !search_rect.contains(p) && !self.search_preview_rect.contains(p)
                                    }))
                        });
                        if clicked_outside {
                            self.search_preview_open = false;
                        }
                    }
                }
            }
        };
        if glass {
            chrome_area(&ctx, "md3e-chrome-search", search_rect, draw_search);
        } else {
            draw_search(ui);
        }
        if let Some(q) = self.pages.search_everywhere.take() {
            self.pages.set_library_filter("");
            self.search = q;
            self.search_page = true;
            self.search_preview_open = false;
            self.search_edited = None;
            Self::remember_search(state, &self.search, out);
            self.search_focus = true;
        }
        if self.search_preview_open && !self.search_page {
            pages::ensure_mixed_sources(&ctx, state, out);
        }
        self.flush_search(&ctx, out);

        // Page with nav transition.
        let t = anim::now(&ctx);
        let (k, settled) = self.nav_anim.value_and_settled(t);
        if !settled {
            ctx.request_repaint();
        }
        let offset = self.nav_dir * 48.0 * k;
        let page_ui_rect = page_rect.translate(vec2(offset, 0.0));
        let mut page_ui = ui.new_child(
            UiBuilder::new()
                .max_rect(page_ui_rect)
                .id_salt(("page", self.stack.len())),
        );
        page_ui.set_clip_rect(page_rect.expand2(vec2(6.0, 0.0)).intersect(content));
        page_ui.multiply_opacity((1.0 - k.abs()).clamp(0.0, 1.0));
        let bar_shown = state.player.current.is_some()
            || !state.queue.next.is_empty()
            || state.target.is_some()
            || output::handoff_visible(&ctx, state).is_some();
        let bottom_inset = if glass {
            if bar_shown {
                if liquid { liquid_player::HEIGHT + 14.0 + 16.0 } else { 64.0 + 16.0 + 16.0 }
            } else {
                24.0
            }
        } else {
            64.0 + 16.0 + 16.0
        };
        let mut nav = None;
        let _page_scope = crate::prof::scope("layout.page");
        self.pages.liquid_bar_title = None;
        if self.search_page && !self.search.trim().is_empty() {
            nav = pages::search_results(&mut page_ui, &self.search, on_settings, state, bottom_inset, &mut self.pages, out).or(nav);
        } else {
            nav = pages::page(&mut page_ui, &route, state, bottom_inset, &mut self.pages, out);
        }
        // Liquid Glass: a detail page whose editorial title scrolled out of
        // sight hands its title to the top bar, centred between ←/→ and Search.
        if liquid
            && let Some(title) = self.pages.liquid_bar_title.as_deref()
            && !title.is_empty()
        {
            let span_left = inner.left() + 80.0 + 16.0;
            let span_right = search_rect.left() - 16.0;
            let max_pill_w = span_right - span_left;
            if max_pill_w >= 96.0 {
                let color = crate::glass::label(&theme);
                let galley = crate::components::text_line(
                    ui.painter(),
                    title,
                    crate::TypeRole::TitleSmall.emphasized(),
                    color,
                    (max_pill_w - 28.0).max(40.0),
                );
                let pill_w = (galley.size().x + 28.0).min(max_pill_w);
                let pill_h = 36.0;
                let ideal_x = inner.center().x - pill_w * 0.5;
                let x = ideal_x.clamp(span_left, (span_right - pill_w).max(span_left));
                let title_rect = Rect::from_min_size(
                    pos2(x, search_rect.center().y - pill_h * 0.5),
                    vec2(pill_w, pill_h),
                );
                chrome_area(&ctx, "md3e-chrome-title", title_rect, |tui| {
                    crate::glass::Glass::new(title_rect).paint(tui.painter());
                    let pos = title_rect.center() - galley.size() * 0.5;
                    tui.painter().with_clip_rect(title_rect.shrink2(vec2(10.0, 0.0))).galley(pos, galley, color);
                });
            }
        }

        // Floating Search Preview dropdown over the current page (distinct from the Search Page).
        if self.search_preview_open && !self.search_page {
            let is_url = looks_like_music_url(&self.search);
            // Liquid Glass: wider than its pill, along its right edge.
            let anchor = if liquid {
                Rect::from_min_max(pos2((search_rect.right() - 480.0).max(inner.left()), search_rect.top()), search_rect.max)
            } else {
                search_rect
            };
            let prev = pages::search_preview(&ctx, anchor, &self.search, on_settings, is_url, state, out);
            self.search_preview_rect = prev.rect;
            if let Some(id) = prev.open_setting {
                self.search.clear();
                self.search_preview_open = false;
                self.search_page = false;
                if let Some(f) = ctx.memory(|m| m.focused()) {
                    ctx.memory_mut(|m| m.surrender_focus(f));
                }
                self.pages.open_setting(id);
            } else if let Some(url) = prev.open_url {
                self.search.clear();
                self.search_preview_open = false;
                self.search_page = false;
                self.search_sent.clear();
                self.search_edited = None;
                if let Some(f) = ctx.memory(|m| m.focused()) {
                    ctx.memory_mut(|m| m.surrender_focus(f));
                }
                out.push(Command::OpenUrl(url));
            } else if let Some(q) = prev.pick_query {
                self.search = q;
                self.search_page = true;
                self.search_preview_open = false;
                self.search_edited = None;
                Self::remember_search(state, &self.search, out);
                self.flush_search(&ctx, out);
                ctx.request_repaint();
            } else if prev.open_full_page {
                self.search_page = true;
                self.search_preview_open = false;
                self.search_edited = None;
                Self::remember_search(state, &self.search, out);
                if state.prefs.prowlarr_configured {
                    out.push(Command::SearchTorrents(self.search.trim().to_owned()));
                }
                self.flush_search(&ctx, out);
                ctx.request_repaint();
            } else if let Some(r) = prev.nav {
                Self::remember_search(state, &self.search, out);
                self.search_preview_open = false;
                if let Some(f) = ctx.memory(|m| m.focused()) {
                    ctx.memory_mut(|m| m.surrender_focus(f));
                }
                nav = Some(r);
            } else if prev.played {
                Self::remember_search(state, &self.search, out);
                self.search_preview_open = false;
                if let Some(f) = ctx.memory(|m| m.focused()) {
                    ctx.memory_mut(|m| m.surrender_focus(f));
                }
            }
        } else {
            self.search_preview_rect = Rect::NOTHING;
        }
        // The settings' live stage, when the page asked for it: in a layer
        // just over the page's, under the pane, menus, dialogs and snackbars.
        self.stage.draw(
            &ctx,
            page_ui.layer_id(),
            page_ui.clip_rect(),
            page_ui.opacity(),
            state,
            (self.pages.levels_bass, &self.chrome.bands),
        );
        if let Some(r) = nav {
            if !self.search.trim().is_empty() {
                Self::remember_search(state, &self.search, out);
            }
            self.navigate(&ctx, r, out);
        }
        // Liquid Glass: scroll-gated top edge dissolve with an opaque cap over
        // the gap above the floating bar. Sea Glass: subtle 18 dp linear alpha
        // feather at page_rect.top() once scrolled (zero GPU blur pass).
        if edge_to_edge {
            let scroll_k = (self.pages.scroll_now / 28.0).clamp(0.0, 1.0);
            if scroll_k > 0.001 {
                let band = Rect::from_min_max(pos2(page_rect.left(), content.top()), pos2(page_rect.right(), search_rect.bottom() + 30.0));
                let top_cap_px = (search_rect.top() - content.top()).max(0.0);
                crate::glass::scroll_edge_strength(
                    &ui.painter().with_clip_rect(page_rect),
                    band,
                    crate::glass::EdgeSide::Top,
                    s.surface,
                    scroll_k,
                    top_cap_px,
                );
            }
        } else if sea && self.pages.scroll_now > 1.0 {
            let strength = (self.pages.scroll_now / 24.0).clamp(0.0, 1.0);
            let band = Rect::from_min_max(
                pos2(page_rect.left(), page_rect.top()),
                pos2(page_rect.right(), (page_rect.top() + 18.0).min(page_rect.bottom())),
            );
            paint_top_feather(&ui.painter().with_clip_rect(page_rect), band, s.surface, strength);
        }

        drop(_page_scope);
        // Floating player.
        // A running sleep timer's chip or a handoff pill widens the pill by its
        // own room (where the window has it), so it takes nothing from the rest.
        let max_bar_w = (content.width() - 32.0).max(0.0);
        let sleep_extra = sleep_ui::chip_width(ui, state, "bar-sleep", false);
        let handoff_h = if liquid { 30.0 } else { 32.0 };
        let handoff_extra = output::handoff_bar_extra(ui, "bar-handoff", output::handoff_visible(&ctx, state).as_ref(), handoff_h);
        let bar_cap = if liquid { 900.0 } else { 960.0 } + sleep_extra + handoff_extra;
        let bar_w = max_bar_w.min(bar_cap);
        let bar_headroom = (max_bar_w - bar_w).max(0.0);
        let bar = if liquid {
            // Liquid Glass: a slimmer capsule.
            let h = liquid_player::HEIGHT;
            Rect::from_center_size(pos2(content.center().x, content.bottom() - 14.0 - h * 0.5), vec2(bar_w, h))
        } else {
            Rect::from_center_size(
                pos2(content.center().x, content.bottom() - 16.0 - 32.0),
                vec2(bar_w, 64.0),
            )
        };
        self.bar_rect = bar;
        // While Now Playing grows out of it, the overlay draws the bar.
        if bar_shown && !self.chrome.np_covering {
            let bo = chrome_area(&ctx, "md3e-chrome-player", bar, |bar_ui| {
                player_bar::show(
                    bar_ui,
                    bar,
                    bar_headroom,
                    state,
                    self.pane,
                    class == SizeClass::Medium,
                    &mut self.chrome,
                    out,
                )
            });
            if bo.open_now_playing || std::mem::take(&mut self.pages.open_now_playing) {
                self.set_now_playing(&ctx, true);
            }
            if let Some(tab) = bo.toggle_pane {
                self.pane = if self.pane == Some(tab) { None } else { Some(tab) };
            }
        } else if self.chrome.np_covering && state.player.current.is_some() {
            // The overlay's layers miss a click now and then (an area's first
            // frame takes no input): the pill's spot still turns Now Playing
            // around instead of clicking the page under it.
            if ui.interact(bar, ui.id().with("bar-under-np"), egui::Sense::click()).clicked() {
                let open = !self.now_playing;
                self.set_now_playing(&ctx, open);
            }
        }

        // Supporting pane.
        let mut configure_lyrics = false;
        if let Some(mut tab) = self.pane.or(Some(self.last_pane)) {
            if inline_pane && pane_w > 1.0 {
                let po = if glass {
                    let inset = if liquid { 10.0 } else { 12.0 };
                    let k_pane = (pane_w / pane_target.max(1.0)).clamp(0.0, 1.0);
                    let rect = Rect::from_min_max(
                        pos2(full.right() - pane_w, full.top() + inset),
                        pos2(full.right() - inset * k_pane, full.bottom() - inset),
                    );
                    let radius = if liquid { sidebar::RADIUS } else { 24.0 };
                    let mut gp = ui.painter().clone();
                    gp.set_clip_rect(crate::glass::shadow_extent(rect).intersect(full));
                    crate::glass::Glass::new(rect).squircle(radius).large(true).paint(&gp);
                    let mut pui = ui.new_child(
                        UiBuilder::new()
                            .max_rect(rect.shrink(16.0))
                            .id_salt("pane"),
                    );
                    pui.set_clip_rect(rect);
                    crate::glass::with_glass_scope(&ctx, || {
                        pane::show(&mut pui, state, &mut tab, self.pages.levels_bass, out)
                    })
                } else {
                    let rect = Rect::from_min_max(
                        pos2(full.right() - pane_w, full.top() + 16.0),
                        pos2(full.right() - 16.0 * (pane_w / pane_target.max(1.0)), full.bottom() - 16.0),
                    );
                    ui.painter().rect_filled(
                        rect,
                        crate::tokens::shape::EXTRA_LARGE as u8,
                        s.surface_container_low,
                    );
                    let mut pui = ui.new_child(
                        UiBuilder::new()
                            .max_rect(rect.shrink(16.0))
                            .id_salt("pane"),
                    );
                    pui.set_clip_rect(rect);
                    pane::show(&mut pui, state, &mut tab, self.pages.levels_bass, out)
                };
                configure_lyrics = po.configure_lyrics;
                let closed = po.closed;
                if self.pane.is_some() {
                    self.pane = (!closed).then_some(tab);
                    self.last_pane = tab;
                }
            } else if !inline_pane {
                // Medium/Expanded: a modal side sheet over the content.
                let mut open = self.pane.is_some();
                let mut closed = false;
                SideSheet::new("md3e-pane-sheet").show(&ctx, &mut open, |ui| {
                    let po = pane::show(ui, state, &mut tab, self.pages.levels_bass, out);
                    configure_lyrics = po.configure_lyrics;
                    closed = po.closed;
                });
                open &= !closed;
                if self.pane.is_some() {
                    self.pane = open.then_some(tab);
                    if open {
                        self.last_pane = tab;
                    }
                }
            }
        }
        if configure_lyrics {
            self.pages.open_setting_group(lyrics_ui::SETTINGS);
        }
    }
}

/// Hosts a floating chrome island in a tightly-scoped `Order::Middle`
/// `egui::Area` so `AreaState` registers in `memory.areas` and occludes
/// `Order::Background` hit-tests without clipping outer drop shadows.
fn chrome_area<R>(
    ctx: &Context,
    id: impl egui::AsId,
    rect: Rect,
    add: impl FnOnce(&mut Ui) -> R,
) -> R {
    egui::Area::new(egui::Id::new(id))
        .order(egui::Order::Middle)
        .fixed_pos(rect.min)
        .default_size(rect.size())
        .fade_in(false)
        .constrain(false)
        .interactable(true)
        .show(ctx, |ui| {
            ui.set_min_size(rect.size());
            ui.set_max_size(rect.size());
            let mut child = ui.new_child(UiBuilder::new().max_rect(rect));
            child.set_clip_rect(rect.expand(36.0).intersect(ctx.content_rect()));
            add(&mut child)
        })
        .inner
}

/// Non-blurring linear alpha feather into `surface` at the top of a scrolled
/// Sea Glass page (zero GPU blur pass).
fn paint_top_feather(painter: &egui::Painter, band: Rect, surface: egui::Color32, strength: f32) {
    let strength = strength.clamp(0.0, 1.0);
    if !band.is_positive() || strength <= 0.001 {
        return;
    }
    let (y0, h) = (band.top(), band.height().max(1.0));
    let mut mesh = egui::Mesh::default();
    let rows = 8u32;
    for i in 0..=rows {
        let f = i as f32 / rows as f32;
        let y = y0 + h * f;
        let t = 1.0 - f;
        let m = t * t * (3.0 - 2.0 * t);
        let color = surface.gamma_multiply(m * strength);
        mesh.vertices.push(egui::epaint::Vertex { pos: pos2(band.left(), y), uv: egui::epaint::WHITE_UV, color });
        mesh.vertices.push(egui::epaint::Vertex { pos: pos2(band.right(), y), uv: egui::epaint::WHITE_UV, color });
        if i > 0 {
            let b = i * 2;
            mesh.add_triangle(b - 2, b - 1, b + 1);
            mesh.add_triangle(b - 2, b + 1, b);
        }
    }
    painter.add(egui::Shape::mesh(mesh));
}

impl Md3eUi {
    /// The load request a route needs, and whether «Загрузки» is shown
    /// (when that changes).
    fn load_for(&mut self, route: &Route, out: &mut Vec<Command>) {
        let downloads = matches!(route, Route::Downloads(_));
        if downloads != self.downloads_shown {
            self.downloads_shown = downloads;
            out.push(Command::DownloadsShown(downloads));
        }
        load_for(route, out);
    }
}

/// The load request a route needs.
fn load_for(route: &Route, out: &mut Vec<Command>) {
    match route {
        Route::Home => out.push(Command::LoadHome),
        Route::Library(_) => out.push(Command::LoadLibrary),
        Route::Release(id) => out.push(Command::LoadRelease(*id)),
        // The runtime loads the discography with the artist (cached).
        Route::Artist(id) => out.push(Command::LoadArtist(*id)),
        Route::Playlist(id) => out.push(Command::LoadPlaylist(*id)),
        Route::Stream(page) => out.push(Command::LoadStream(page.clone())),
        Route::World(key) => out.push(Command::LoadWorld(key.clone())),
        // Of what is on screen already (Главная, the world's page); a world
        // left meanwhile is loaded by the page itself.
        Route::Mix { .. } | Route::NewReleases => {}
        Route::Downloads(_) => out.push(Command::LoadWishlist),
        Route::Stats => out.push(Command::LoadStats(Default::default())),
        Route::History => out.push(Command::LoadHistory),
        Route::Settings | Route::Lyrics | Route::Marks | Route::Devices => {}
    }
}

/// Whether `raw` looks like a music URL / URI that should open directly via `Command::OpenUrl`.
pub(crate) fn looks_like_music_url(raw: &str) -> bool {
    let clean = raw.trim().trim_matches(|c| matches!(c, '"' | '\'' | '<' | '>'));
    if clean.is_empty() || clean.contains(char::is_whitespace) {
        return false;
    }
    let lower = clean.to_ascii_lowercase();
    if lower.starts_with("nikgob://") || lower.starts_with("spotify:") {
        return true;
    }
    let rest = if let Some(r) = lower.strip_prefix("https://") {
        r
    } else if let Some(r) = lower.strip_prefix("http://") {
        r
    } else {
        return false;
    };
    let (host_port, path_and_query) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx + 1..]),
        None => (rest, ""),
    };
    let host = host_port.split(':').next().unwrap_or(host_port);
    let path = path_and_query.split(['?', '#']).next().unwrap_or("").trim_matches('/');
    let first_seg = path.split('/').next().unwrap_or("");
    match host {
        "open.spotify.com" | "play.spotify.com" => !path.is_empty(),
        "music.youtube.com" => !path.is_empty(),
        "youtube.com" | "www.youtube.com" | "m.youtube.com" => {
            matches!(first_seg, "watch" | "playlist" | "channel" | "browse" | "shorts")
        }
        "youtu.be" => !first_seg.is_empty(),
        "deezer.com" | "www.deezer.com" => !path.is_empty(),
        "soundcloud.com" | "www.soundcloud.com" | "m.soundcloud.com" => !path.is_empty(),
        "music.nikgob.com" | "music-api.nikgob.com" => {
            let mut segs = path.split('/').filter(|s| !s.is_empty());
            matches!(
                (segs.next(), segs.next(), segs.next()),
                (Some(a), Some(_), None) if !matches!(a, "api" | "_app" | "static" | "assets")
            )
        }
        _ => false,
    }
}

#[cfg(test)]
mod url_tests {
    use super::looks_like_music_url;

    #[test]
    fn recognizes_supported_music_urls_and_rejects_plain_queries() {
        for url in [
            "nikgob://track/123",
            "spotify:track:4cOdK2wGLETKBW3PvgPWqT",
            "http://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT",
            "https://play.spotify.com/album/abc",
            "http://music.youtube.com/watch?v=abc",
            "https://m.youtube.com/watch?v=abc",
            "https://www.youtube.com/playlist?list=PL123",
            "https://youtube.com/channel/UC123",
            "https://youtube.com/browse/MPREb_123",
            "https://www.youtube.com/shorts/abc123",
            "http://youtu.be/dQw4w9WgXcQ",
            "http://deezer.com/track/123",
            "https://m.soundcloud.com/daft-punk/get-lucky",
            "https://music.nikgob.com/t/BB10fQ7S",
            "https://music.nikgob.com/a/TGMg25eJ",
            "https://music.nikgob.com/p/pl123456",
            "https://music.nikgob.com/mzlff/odnopolyarnosti",
            "https://music.nikgob.com/nyan-mp3/digital-castle",
            "\"https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT\"",
        ] {
            assert!(looks_like_music_url(url), "expected URL to match: {url}");
        }
        for plain in [
            "",
            "кино группа крови",
            "https://example.com/music",
            "https://youtube.com/",
            "https://youtube.com/results?search_query=kino",
            "spotify",
        ] {
            assert!(!looks_like_music_url(plain), "expected non-URL to be rejected: {plain}");
        }
    }
}

impl Md3eUi {

    /// Sends the search text once it has not changed for
    /// [`SEARCH_DEBOUNCE`] (clearing it is sent at once), so a burst of
    /// keys is one search, not one per key.
    fn flush_search(&mut self, ctx: &egui::Context, out: &mut Vec<Command>) {
        if self.search == self.search_sent {
            return;
        }
        if looks_like_music_url(&self.search) {
            return;
        }
        let waited = self.search_edited.map_or(SEARCH_DEBOUNCE, |t| t.elapsed());
        if self.search.trim().is_empty() || waited >= SEARCH_DEBOUNCE {
            self.search_sent = self.search.clone();
            out.push(Command::Search(self.search.clone()));
        } else {
            ctx.request_repaint_after(SEARCH_DEBOUNCE - waited);
        }
    }

    /// Prepends a submitted search query to `Prefs::search_history` (deduplicated, capped at 12).
    fn remember_search(state: &ViewState, raw: &str, out: &mut Vec<Command>) {
        let q = raw.trim();
        if q.chars().count() < 2 || q.starts_with("http://") || q.starts_with("https://") || q.starts_with("spotify:") || q.starts_with("nikgob:") {
            return;
        }
        let mut next: Vec<String> = Vec::with_capacity(state.prefs.search_history.len() + 1);
        next.push(q.to_owned());
        for existing in &state.prefs.search_history {
            if !existing.eq_ignore_ascii_case(q) && existing.to_lowercase() != q.to_lowercase() {
                next.push(existing.clone());
            }
            if next.len() >= 12 {
                break;
            }
        }
        if next != state.prefs.search_history {
            out.push(Command::SetPref(nikgob_view::PrefPatch::SearchHistory(next)));
        }
    }
}

impl Md3eUi {
    /// The visualizer (F12) and the window's full screen (F11, or the
    /// visualizer's own choice while it is up).
    fn visualizer_and_fullscreen(&mut self, ctx: &Context, state: &ViewState, out: &mut Vec<Command>) {
        let now = anim::now(ctx);
        let open = self.chrome.visualizer;
        if open && !self.viz_was_open {
            self.fullscreen.open_viz(state.prefs.viz_fullscreen);
            self.chrome.viz.open(now);
        }
        self.viz_was_open = open;
        let mut toggle = std::mem::take(&mut self.f11);
        if open {
            let full = self.fullscreen.want(true);
            match self.chrome.viz.show(ctx, state, &self.chrome.bands, self.pages.levels_bass, full, out) {
                visualizer::VizAction::Close => self.chrome.visualizer = false,
                visualizer::VizAction::ToggleFullscreen => toggle = true,
                visualizer::VizAction::None => {}
            }
        }
        if toggle && let Some(choice) = self.fullscreen.toggle(open) {
            out.push(Command::SetPref(nikgob_view::PrefPatch::VizFullscreen(choice)));
        }
        let open = self.chrome.visualizer;
        if self.fullscreen_allowed {
            // The window manager's own change, inside the visualizer, is
            // its new choice too.
            if let Some(choice) = self.fullscreen.observe(ctx.input(|i| i.viewport().fullscreen), open, now) {
                out.push(Command::SetPref(nikgob_view::PrefPatch::VizFullscreen(choice)));
            }
            if let Some(full) = self.fullscreen.command(open, now) {
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(full));
            }
        }
    }

    /// Whether the window may go full screen (an off-screen screenshot run
    /// must not cover the user's screen).
    pub fn set_fullscreen_allowed(&mut self, on: bool) {
        self.fullscreen_allowed = on;
    }

    /// Levels from a made-up song instead of the analyzer
    /// (`NIKGOB_VIZ_SYNTH`, for screenshots of the visualizer).
    pub fn set_synthetic_levels(&mut self, on: bool) {
        self.synthetic_levels = on;
    }

    /// Whether the ambient glow is on screen and wants audio levels (Now
    /// Playing, the visualizer, the pane's lyrics, the settings' stage).
    pub fn wants_levels(&self) -> bool {
        self.now_playing
            || self.chrome.np_covering
            || self.np_anim.target() > 0.5
            || self.chrome.visualizer
            || self.pane == Some(PaneTab::Lyrics)
            || self.stage.visible
    }

    /// The latest bass energy (0..1) for the ambient glow.
    pub fn set_levels(&mut self, bass: f32) {
        self.pages.levels_bass = bass;
    }

    /// The OS asks for less animation (Windows "Показывать анимацию" off).
    pub fn set_system_reduced_motion(&mut self, on: bool) {
        self.system_reduced_motion = on;
    }

    /// Whether the window can hide to the tray and come back as it was:
    /// «Быстрое открытие из трея» is shown only then.
    pub fn set_window_can_hide(&mut self, can: bool) {
        self.window_can_hide = can;
    }

    /// The latest spectrum bands (0..1, low to high) for the visualizer.
    pub fn set_bands(&mut self, bands: &[f32]) {
        self.chrome.bands.clear();
        self.chrome.bands.extend_from_slice(bands);
    }
}

impl Md3eUi {
    /// The rail's destinations, in order: Главная, Библиотека, Загрузки,
    /// Статистика, then Настройки at the bottom (also Ctrl+1…5).
    fn destinations() -> [Route; 5] {
        [
            Route::Home,
            Route::Library(Default::default()),
            Route::Downloads(Default::default()),
            Route::Stats,
            Route::Settings,
        ]
    }

    /// A section of the rail opened by its button (or its key) starts on its
    /// first page with «Разделы открываются с начала»: the library on «Всё»,
    /// not on the tab left there (Главная's pages are a stack, and a
    /// top-level route clears it anyway).
    /// Called after the navigation: a section `arrived` at anew starts on
    /// that page as the history's step (no step back to the tab it was
    /// left on); the section on screen already turns to it as a tab does.
    fn to_section_root(&mut self, route: &Route, state: &ViewState, arrived: bool) {
        let all = nikgob_view::LibraryTab::All;
        if state.prefs.nav_root && matches!(route, Route::Library(_)) && self.pages.library_tab != all {
            self.pages.library_tab = all;
            // From its top, not where the tab left was scrolled.
            self.pages.scroll_to(route.clone(), 0.0);
            if arrived {
                self.seen = Some(self.place());
            }
        }
    }

    /// Draws the rail in `rail_rect` and handles its clicks. True when a
    /// destination was picked.
    #[allow(clippy::too_many_arguments)]
    fn rail(
        &mut self,
        ui: &mut Ui,
        rail_rect: Rect,
        expansion: f32,
        can_toggle: bool,
        state: &ViewState,
        out: &mut Vec<Command>,
    ) -> bool {
        let ctx = ui.ctx().clone();
        let of = |r: &Route| match r {
            Route::Home | Route::World(_) | Route::Mix { .. } | Route::NewReleases => Some(0),
            Route::Library(_) | Route::Release(_) | Route::Artist(_) | Route::Playlist(_) => {
                Some(1)
            }
            Route::Downloads(_) => Some(2),
            Route::Stats | Route::History => Some(3),
            Route::Settings | Route::Marks | Route::Devices | Route::Stream(_) | Route::Lyrics => None,
        };
        // A service's page belongs where it was opened from (the search
        // over Главная, an artist of the library…).
        let selected = self
            .stack
            .iter()
            .rev()
            .find(|r| !matches!(r, Route::Stream(_)))
            .filter(|_| matches!(self.route(), Route::Stream(_)))
            .map_or_else(|| of(self.route()), of);
        let pending = state.downloads.confirm.iter().filter(|c| c.answerable()).count() as u32;
        // Liquid Glass: always uses the unified sidebar / compact icon rail
        // (never falling back to Material NavRail or FabMenu).
        if crate::glass::liquid(&ctx) {
            let nav = nikgob_core::i18n::nav();
            let items = [
                sidebar::Item { icon: Icon::Home, label: nav.home, badge: 0 },
                sidebar::Item { icon: Icon::LibraryMusic, label: nav.library, badge: 0 },
                sidebar::Item { icon: Icon::Download, label: nav.downloads, badge: pending },
                sidebar::Item { icon: Icon::Equalizer, label: nav.stats, badge: 0 },
                sidebar::Item { icon: Icon::Settings, label: nav.settings, badge: 0 },
            ];
            // A playlist of the list is lit there rather than Библиотека.
            let playlist = match self.route() {
                Route::Playlist(id) if state.library.playlists.iter().any(|p| p.id == *id) => Some(*id),
                _ => None,
            };
            let chosen = if playlist.is_some() {
                None
            } else if matches!(self.route(), Route::Settings | Route::Marks | Route::Devices) {
                Some(4)
            } else {
                selected
            };
            let mut slot_ui = ui.new_child(UiBuilder::new().max_rect(rail_rect).id_salt("liquid-sidebar-slot"));
            let so = sidebar::show(
                &mut slot_ui,
                rail_rect,
                expansion,
                can_toggle,
                self.rail_expanded,
                &items,
                chosen,
                playlist,
                state,
            );
            if so.toggle_expand {
                self.rail_expanded = !self.rail_expanded;
            }
            if let Some(add) = &so.add {
                self.pages.add_dropdown(add, out);
            }
            if let Some(id) = so.playlist {
                self.navigate(&ctx, Route::Playlist(id), out);
                return true;
            }
            return self.pick_destination(&ctx, so.picked, state, out);
        }
        let items = [
            RailItem { icon: Icon::Home, label: nikgob_core::i18n::nav().home, badge: None },
            RailItem { icon: Icon::LibraryMusic, label: nikgob_core::i18n::nav().library, badge: None },
            RailItem { icon: Icon::Download, label: nikgob_core::i18n::nav().downloads, badge: Some(pending) },
            RailItem { icon: Icon::Equalizer, label: nikgob_core::i18n::nav().stats, badge: None },
        ];
        let bottom = [RailItem { icon: Icon::Settings, label: nikgob_core::i18n::nav().settings, badge: None }];
        let rail_out = ui
            .scope_builder(UiBuilder::new().max_rect(rail_rect), |ui| {
                ui.set_clip_rect(rail_rect);
                NavRail {
                    id: egui::Id::new("md3e-rail"),
                    expansion,
                    fab: Some((Icon::Add, nikgob_core::i18n::common().add)),
                    // Glass: the add menu's own button is the FAB (a second
                    // one under the glass island would show as it morphs);
                    // Material covers the rail's with the surface.
                    fab_drawn: crate::glass::on(&ctx),
                    items: &items,
                    bottom: &bottom,
                    selected,
                    bottom_selected: matches!(self.route(), Route::Settings | Route::Marks | Route::Devices).then_some(0),
                }
                .show(ui)
            })
            .inner;
        let picked = rail_out.clicked.or(rail_out.bottom_clicked.map(|_| 4));
        let went = self.pick_destination(&ctx, picked, state, out);
        if let Some(fab) = &rail_out.fab {
            if crate::glass::on(&ctx) {
                crate::glass::with_glass_scope(&ctx, || self.pages.add_menu(ui, fab, out));
            } else {
                self.pages.add_menu(ui, fab, out);
            }
        }
        went
    }

    /// Goes to the destination picked in the rail or the sidebar (its
    /// index in [`Self::destinations`]). True when one was.
    fn pick_destination(&mut self, ctx: &Context, picked: Option<usize>, state: &ViewState, out: &mut Vec<Command>) -> bool {
        let picked = picked.map(|i| Self::destinations()[i].clone());
        if let Some(r) = picked.clone() {
            // The page the search was typed over: its destination leaves the
            // results for it too.
            if self.route() == &r {
                self.search.clear();
                self.search_page = false;
                self.search_preview_open = false;
            }
            self.pick_section(ctx, r, state, out);
        }
        picked.is_some()
    }

    /// A section opened by its own button (the rail, the sidebar, Ctrl+1…5):
    /// Главная and the rest start at their top. Already on it, its button
    /// goes back to the beginning of the feed instead of doing nothing;
    /// arrived at anew, the section opens from its first row. The history's
    /// back and forward are no such buttons: they bring a page back exactly
    /// where it was scrolled ([`Self::arrive`]).
    fn pick_section(&mut self, ctx: &Context, route: Route, state: &ViewState, out: &mut Vec<Command>) {
        let arrived = self.route() != &route;
        self.navigate(ctx, route.clone(), out);
        self.to_section_root(&route, state, arrived);
        self.pages.scroll_to(route, 0.0);
    }
}
