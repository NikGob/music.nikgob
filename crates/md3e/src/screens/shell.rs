use super::*;

impl Md3eUi {
    /// The load request a route needs, and whether «Загрузки» is shown
    /// (when that changes).
    pub(super) fn load_for(&mut self, route: &Route, out: &mut Vec<Command>) {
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

/// Whether a music link or Mesh pairing paste should go directly to `Command::OpenUrl`.
pub(crate) fn looks_like_music_url(raw: &str) -> bool {
    if nikgob_core::mesh_ticket::looks_like_mesh_ticket_or_pair_url(raw) {
        return true;
    }
    let clean = raw.trim().trim_matches(|c| matches!(c, '"' | '\'' | '<' | '>'));
    if clean.is_empty() || clean.contains(char::is_whitespace) {
        return false;
    }
    let mut lower = clean.to_ascii_lowercase();
    // Mesh wrappers were handled above. Check other wrapped music links against
    // the same host rules as a direct paste, up to the runtime's two levels.
    for _ in 0..2 {
        let Some(rest) = lower.strip_prefix("nikgob://") else {
            break;
        };
        let Some((path, query)) = rest.split_once('?') else {
            break;
        };
        if !matches!(path.trim_end_matches('/'), "open" | "") {
            break;
        }
        let Some(target) = open_link_target(query) else {
            return false;
        };
        lower = target;
    }
    if let Some(rest) = lower.strip_prefix("nikgob://") {
        let route = rest.split(['/', '?', '#']).next().unwrap_or_default();
        return matches!(
            route,
            "track" | "album" | "release" | "artist" | "playlist" | "tv" | "tv-pair" | "auth"
        );
    }
    if let Some(uri) = lower.strip_prefix("spotify:") {
        return !uri.starts_with("//");
    }
    let rest = if let Some(r) = lower.strip_prefix("https://") {
        r
    } else if let Some(r) = lower.strip_prefix("http://") {
        r
    } else {
        return false;
    };
    let (host_port, path_and_query) = match rest.find(['/', '?', '#']) {
        Some(idx) if rest.as_bytes()[idx] == b'/' => (&rest[..idx], &rest[idx + 1..]),
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    if host_port.contains('@') || host_port.contains('\\') {
        return false;
    }
    let host = match host_port.split_once(':') {
        Some((host, port)) if port.parse::<u16>().is_ok_and(|n| n > 0) => host,
        Some(_) => return false,
        None => host_port,
    };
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
            match (segs.next(), segs.next(), segs.next()) {
                (Some("tv" | "pl"), None, None) => true,
                (Some(first), Some(_), None) => {
                    !matches!(first, "pair" | "api" | "_app" | "static" | "assets")
                }
                _ => false,
            }
        }
        _ => false,
    }
}

fn open_link_target(query: &str) -> Option<String> {
    let value = query
        .split('#')
        .next()?
        .split('&')
        .find_map(|part| part.strip_prefix("url=").filter(|url| !url.is_empty()))?;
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

#[cfg(test)]
mod url_tests {
    use super::{Command, Md3eUi, ViewState, looks_like_music_url};
    use crate::components::qr::{deep_link, pair_url, test_tickets};

    #[test]
    fn mesh_pastes_open_directly_and_stay_out_of_search_history() {
        let state = ViewState::default();
        let mut out = Vec::new();
        for ticket in test_tickets([7; 32]) {
            let wrapped = format!(" <{}\r\n  {}> ", &ticket[..16], &ticket[16..]);
            for input in [
                ticket.clone(),
                wrapped.clone(),
                format!("nikgobd pair {ticket}"),
                format!("nikgobd pair {wrapped}"),
                pair_url(&ticket),
                deep_link(&ticket),
                format!("https://music-api.nikgob.com/pair/{ticket}"),
                format!("nikgob://open?url=https%3A%2F%2Fmusic.nikgob.com%2Fpair%23{ticket}"),
                ticket[..ticket.len() - 1].to_owned(),
            ] {
                assert!(looks_like_music_url(&input), "{input}");
                Md3eUi::remember_search(&state, &input, &mut out);
                assert!(out.is_empty(), "{input}");
            }
        }

        let query = "кино группа крови";
        assert!(!looks_like_music_url(query));
        Md3eUi::remember_search(&state, query, &mut out);
        assert!(matches!(
            out.as_slice(),
            [Command::SetPref(nikgob_view::PrefPatch::SearchHistory(history))]
                if history.as_slice() == [query]
        ));
    }

    #[test]
    fn rejects_spoofed_pair_hosts_and_credentials() {
        for ticket in test_tickets([7; 32]) {
            for root in [
                "https://evil.example/pair",
                "https://music.nikgob.com.evil.example/pair",
                "https://music.nikgob.com:443@evil.example/pair",
                "https://music.nikgob.com@evil.example/pair",
                "https://music.nikgob.com\\@evil.example/pair",
                "https://user:pass@music.nikgob.com/pair",
                "https://user@music-api.nikgob.com/pair",
                "https://music.nikgob.com:evil.example/pair",
                "https://music.nikgob.com?x=/pair",
                "nikgob://pair.evil.example",
                "nikgob://pair@evil.example",
                "nikgob://user:pass@pair",
            ] {
                assert!(!looks_like_music_url(&format!("{root}#{ticket}")), "{root}");
            }
            for host in ["music.nikgob.com.evil.example", "user%40music.nikgob.com"] {
                let wrapped = format!("nikgob://open?url=https%3A%2F%2F{host}%2Fpair%23{ticket}");
                assert!(!looks_like_music_url(&wrapped), "{wrapped}");
            }
        }
    }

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
            "https://music.nikgob.com/tv?code=482917",
            "nikgob://tv-pair?code=482917",
            "nikgob://open?url=https%3A%2F%2Fyoutu.be%2FdQw4w9WgXcQ",
            "nikgob://open?url=nikgob%3A%2F%2Fopen%3Furl%3Dhttps%253A%252F%252Fyoutu.be%252Fabc",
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
            "https://open.spotify.com:443@evil.example/track/4cOdK2wGLETKBW3PvgPWqT",
            "https://user:pass@open.spotify.com/track/123",
            "https://open.spotify.com.evil.example/track/123",
            "nikgob://user:pass@track/123",
            "nikgob://open?url=https%3A%2F%2Fuser%40open.spotify.com%2Ftrack%2F123",
            "nikgob://open?url=https%3A%2F%2Fevil.example%2Ftrack%2F123",
            "nikgob://open?url=https%3A%2F%2Fyoutu.be%2Fabc%zz",
            "spotify://user@evil.example/track/123",
        ] {
            assert!(!looks_like_music_url(plain), "expected non-URL to be rejected: {plain}");
        }
    }
}

impl Md3eUi {

    /// Sends the search text once it has not changed for
    /// [`SEARCH_DEBOUNCE`] (clearing it is sent at once), so a burst of
    /// keys is one search, not one per key.
    pub(super) fn flush_search(&mut self, ctx: &egui::Context, out: &mut Vec<Command>) {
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
    pub(super) fn remember_search(state: &ViewState, raw: &str, out: &mut Vec<Command>) {
        let q = raw.trim();
        if q.chars().count() < 2
            || looks_like_music_url(q)
            || q.starts_with("http://")
            || q.starts_with("https://")
            || q.starts_with("spotify:")
            || q.starts_with("nikgob:")
        {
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
    pub(super) fn visualizer_and_fullscreen(&mut self, ctx: &Context, state: &ViewState, out: &mut Vec<Command>) {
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

    /// Whether a full-spectrum consumer (visualizer, or Now Playing's ring /
    /// reactive background shapes) is visible and needs 64-band FFT analysis.
    pub fn wants_bands(&self, state: &ViewState) -> bool {
        let playing = state.player.status == nikgob_view::Status::Playing;
        if !playing && self.pages.levels_bass <= 0.005 && !self.chrome.bands.iter().any(|&v| v > 0.005) {
            return false;
        }
        let ring_on = state.prefs.ring && state.prefs.cover_shape != nikgob_view::CoverShape::Original;
        let np_bands = ring_on || state.prefs.bg_shapes != nikgob_view::BgShapes::Off;
        let np_open = self.now_playing || self.chrome.np_covering || self.np_anim.target() > 0.5;
        self.chrome.visualizer || ((np_open || self.stage.visible) && np_bands)
    }

    /// Whether an ambient glow, lyrics pulse, or reactive card (Now Playing,
    /// the visualizer, the pane's lyrics, the settings' stage, or the
    /// «Любимые» heart while playing on Home) wants lightweight bass energy.
    pub fn wants_bass(&self, state: &ViewState) -> bool {
        if state.player.status != nikgob_view::Status::Playing && self.pages.levels_bass <= 0.005 {
            return false;
        }
        self.now_playing
            || self.chrome.np_covering
            || self.np_anim.target() > 0.5
            || self.chrome.visualizer
            || self.pane == Some(PaneTab::Lyrics)
            || self.stage.visible
            || self.pages.wants_bass
    }

    /// Whether any audio level consumer is currently visible.
    pub fn wants_levels(&self) -> bool {
        self.now_playing
            || self.chrome.np_covering
            || self.np_anim.target() > 0.5
            || self.chrome.visualizer
            || self.pane == Some(PaneTab::Lyrics)
            || self.stage.visible
            || self.pages.wants_bass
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
    /// Статистика, Mesh, then Настройки at the bottom (also Ctrl+1…6).
    pub(super) fn destinations() -> [Route; 6] {
        [
            Route::Home,
            Route::Library(Default::default()),
            Route::Downloads(Default::default()),
            Route::Stats,
            Route::Devices,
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
    pub(super) fn to_section_root(&mut self, route: &Route, state: &ViewState, arrived: bool) {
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
    pub(super) fn rail(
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
            Route::Devices => Some(4),
            Route::Settings | Route::Marks | Route::Stream(_) | Route::Lyrics => None,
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
        let nav = nikgob_core::i18n::nav();
        // Liquid Glass: always uses the unified sidebar / compact icon rail
        // (never falling back to Material NavRail or FabMenu).
        if crate::glass::liquid(&ctx) {
            let items = [
                sidebar::Item { icon: Icon::Home, label: nav.home, badge: 0 },
                sidebar::Item { icon: Icon::LibraryMusic, label: nav.library, badge: 0 },
                sidebar::Item { icon: Icon::Download, label: nav.downloads, badge: pending },
                sidebar::Item { icon: Icon::Equalizer, label: nav.stats, badge: 0 },
                sidebar::Item { icon: Icon::SpeakerGroup, label: nav.mesh, badge: 0 },
                sidebar::Item { icon: Icon::Settings, label: nav.settings, badge: 0 },
            ];
            // A playlist of the list is lit there rather than Библиотека.
            let playlist = match self.route() {
                Route::Playlist(id) if state.library.playlists.iter().any(|p| p.id == *id) => Some(*id),
                _ => None,
            };
            let chosen = if playlist.is_some() {
                None
            } else if matches!(self.route(), Route::Settings | Route::Marks) {
                Some(5)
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
            RailItem { icon: Icon::Home, label: nav.home, badge: None },
            RailItem { icon: Icon::LibraryMusic, label: nav.library, badge: None },
            RailItem { icon: Icon::Download, label: nav.downloads, badge: Some(pending) },
            RailItem { icon: Icon::Equalizer, label: nav.stats, badge: None },
            RailItem { icon: Icon::SpeakerGroup, label: nav.mesh, badge: None },
        ];
        let bottom = [RailItem { icon: Icon::Settings, label: nav.settings, badge: None }];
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
                    bottom_selected: matches!(self.route(), Route::Settings | Route::Marks).then_some(0),
                }
                .show(ui)
            })
            .inner;
        let picked = rail_out.clicked.or(rail_out.bottom_clicked.map(|_| 5));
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
    pub(super) fn pick_destination(&mut self, ctx: &Context, picked: Option<usize>, state: &ViewState, out: &mut Vec<Command>) -> bool {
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

    /// A section opened by its own button (the rail, the sidebar, Ctrl+1…6):
    /// Главная and the rest start at their top. Already on it, its button
    /// goes back to the beginning of the feed instead of doing nothing;
    /// arrived at anew, the section opens from its first row. The history's
    /// back and forward are no such buttons: they bring a page back exactly
    /// where it was scrolled ([`Self::arrive`]).
    pub(super) fn pick_section(&mut self, ctx: &Context, route: Route, state: &ViewState, out: &mut Vec<Command>) {
        let arrived = self.route() != &route;
        self.navigate(ctx, route.clone(), out);
        self.to_section_root(&route, state, arrived);
        self.pages.scroll_to(route, 0.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wants_bands_vs_wants_bass_avoids_fft_on_home_and_lyrics_pane() {
        let mut ui = Md3eUi::new();
        let mut state = ViewState::default();
        assert!(!ui.wants_bands(&state));
        assert!(!ui.wants_bass(&state));

        // While paused/stopped with settled levels, no consumer requests analysis.
        state.player.status = nikgob_view::Status::Paused;
        ui.now_playing = true;
        state.prefs.ring = true;
        state.prefs.cover_shape = nikgob_view::CoverShape::Circle;
        assert!(!ui.wants_bands(&state));
        assert!(!ui.wants_bass(&state));
        ui.now_playing = false;

        // While playing: Home «Любимые» heart only needs bass, never a full 4096-pt FFT.
        state.player.status = nikgob_view::Status::Playing;
        ui.pages.wants_bass = true;
        assert!(!ui.wants_bands(&state));
        assert!(ui.wants_bass(&state));
        ui.pages.wants_bass = false;

        // Lyrics side pane only needs bass, never full spectrum bands.
        ui.pane = Some(PaneTab::Lyrics);
        assert!(!ui.wants_bands(&state));
        assert!(ui.wants_bass(&state));
        ui.pane = None;

        // Now Playing with ring/shapes off only needs bass for ambient glow.
        ui.now_playing = true;
        state.prefs.ring = false;
        state.prefs.bg_shapes = nikgob_view::BgShapes::Off;
        assert!(!ui.wants_bands(&state));
        assert!(ui.wants_bass(&state));

        // Enabling ring on a shaped cover requests full spectrum bands.
        state.prefs.ring = true;
        state.prefs.cover_shape = nikgob_view::CoverShape::Circle;
        assert!(ui.wants_bands(&state));
        assert!(ui.wants_bass(&state));
        ui.now_playing = false;

        // Visualizer always requests full spectrum bands.
        ui.chrome.visualizer = true;
        assert!(ui.wants_bands(&state));
        assert!(ui.wants_bass(&state));
    }
}
