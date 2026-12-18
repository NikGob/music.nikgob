//! Mobile Settings redesigned for one-handed phone ergonomics in Material 3
//! Expressive style: quick top appearance controls, grouped category cards with
//! clean native icons, and dedicated native mobile sub-screens for Player &
//! Appearance, Lyrics, Sound, Library, Downloads & Storage, Services, Mesh, and
//! System/Advanced (keeping the full desktop settings page as a power-user
//! fallback).

use egui::{Id, Rect, Sense, Stroke, Ui, UiBuilder, pos2, vec2};
use nikgob_core::i18n::settings::{settings_choices_in, settings_row_labels_in};
use nikgob_core::i18n::{common, downloads_in, errors, mesh as i18n_mesh, mobile, mobile_in, nav, settings_in, settings_tabs_in, update_in};
use nikgob_core::streaming::{Account, LoginInput, Service};
use nikgob_md3e::components::paint::{self, Radii};
use nikgob_md3e::components::{
    Button, Dialog, IconButton, LoadingIndicator, Menu, MenuItem, Size, Slider, Style, Switch, TextField, anim,
};
use nikgob_md3e::screens::phone;
use nikgob_md3e::{Icon, Theme, TypeRole};
use nikgob_view::{
    Ambient, Command, CoverShape, DownloadsTab, LIKED_PLAYLIST, LangPref, Locale, MeshPairing, MeshProfile, MeshTransfer, PrefPatch, Prefs,
    Route, SourceKey, StorageView, ThemeMode, UpdateStatus, ViewState, kind_label,
};

use crate::parts::{self, PageOut};
use crate::{PageFrame, detail, text};

const ROW_H: f32 = 56.0;
const SUB_ROW_H: f32 = 66.0;
const CAT_ROW_H: f32 = 68.0;
/// Space between rows within a grouped card.
const ROW_GAP: f32 = 3.0;
/// Outer and inner corner radii of a grouped card.
const GROUP_END: f32 = 20.0;
const GROUP_INNER: f32 = 4.0;

/// Dedicated native mobile Settings sub-screens.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SubPage {
    PlayerLook,
    Lyrics,
    Sound,
    Library,
    Storage,
    Services,
    Mesh,
    System,
}

impl SubPage {
    fn title(self) -> &'static str {
        let m = mobile();
        match self {
            Self::PlayerLook => m.cat_player_look,
            Self::Lyrics => m.cat_lyrics,
            Self::Sound => m.cat_sound,
            Self::Library => m.cat_library,
            Self::Storage => m.cat_storage,
            Self::Services => m.cat_services,
            Self::Mesh => m.cat_mesh,
            Self::System => m.cat_system,
        }
    }

    pub fn from_shot_arg(arg: &str) -> Option<Self> {
        match arg {
            "player" | "look" => Some(Self::PlayerLook),
            "lyrics" => Some(Self::Lyrics),
            "sound" | "audio" => Some(Self::Sound),
            "library" => Some(Self::Library),
            "storage" | "downloads" => Some(Self::Storage),
            "services" | "accounts" | "spotify" => Some(Self::Services),
            "mesh" | "devices" => Some(Self::Mesh),
            "system" | "about" => Some(Self::System),
            _ => None,
        }
    }
}

/// The corners of row `i` of a group of `n`.
fn row_radii(i: usize, n: usize) -> Radii {
    let top = if i == 0 { GROUP_END } else { GROUP_INNER };
    let bottom = if i + 1 >= n { GROUP_END } else { GROUP_INNER };
    Radii([top, top, bottom, bottom])
}

/// A group's title: the primary colour, over its rows.
fn group_title(ui: &mut Ui, title: &str) {
    let theme = Theme::get(ui.ctx());
    ui.add_space(12.0);
    let style = TypeRole::TitleSmall.emphasized();
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), style.line_height + 10.0), Sense::hover());
    text::paint_line(ui, pos2(r.left() + 28.0, r.top()), title, style, theme.scheme.primary, r.width() - 44.0);
}

/// Row `i` of a group of `n` with custom height `h`: its card with the page's
/// margins (a press lights it). Returns the card and its response.
fn group_row_h(ui: &mut Ui, id: Id, i: usize, n: usize, h: f32, sense: Sense) -> (Rect, egui::Response) {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let (slot, _) = ui.allocate_exact_size(vec2(ui.available_width(), h + ROW_GAP), Sense::hover());
    let card = Rect::from_min_size(pos2(slot.left() + 16.0, slot.top()), vec2((slot.width() - 32.0).max(64.0), h));
    let resp = ui.interact(card, id, sense);
    let radii = row_radii(i, n);
    paint::container(ui.painter(), card, radii, s.surface_container, Stroke::NONE);
    let layer = anim::fraction(ui.ctx(), id.with("l"), if resp.is_pointer_button_down_on() { 0.10 } else { 0.0 }, theme.motion.fast_effects);
    paint::state_layer(ui.painter(), card, radii, s.on_surface, layer);
    (card, resp)
}

/// Standard 56 dp grouped row.
fn group_row(ui: &mut Ui, id: Id, i: usize, n: usize, sense: Sense) -> (Rect, egui::Response) {
    group_row_h(ui, id, i, n, ROW_H, sense)
}

pub(crate) const SPOTIFY_DASHBOARD_URL: &str = "https://developer.spotify.com/dashboard";
pub(crate) const SPOTIFY_REDIRECT_URI: &str = "http://127.0.0.1:8989/login";

pub(crate) fn is_valid_spotify_client_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|c| c.is_ascii_alphanumeric())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PurgeAsk {
    masters: bool,
    convert_tracks: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CopiedTag {
    RedirectUri,
    LoginUrl,
}

#[derive(Default)]
pub struct Settings {
    sub: Option<SubPage>,
    ticket: String,
    spotify_client_id: String,
    spotify_edit_id: bool,
    advanced_open: bool,
    copied_at: Option<(f64, CopiedTag)>,
    #[cfg(not(target_os = "android"))]
    soundcloud_token: String,
    purge_ask: Option<PurgeAsk>,
}

/// An invitation as pasted: the `nkm1…` ticket inside whatever came with
/// it (a line of a message, the install command), if there is one.
pub fn ticket_of(pasted: &str) -> Option<String> {
    pasted
        .split(|c: char| c.is_whitespace() || c == '"' || c == '\'')
        .map(str::trim)
        .find(|w| w.len() > 8 && w.starts_with("nkm1"))
        .map(str::to_owned)
}

/// Sends `edit` of the prefs as the fields it changed, not the whole copy:
/// the runtime lays them over the prefs as they are when the command
/// arrives, so a change still on its way is not taken back. A no-op edit
/// sends nothing (and writes no prefs file).
pub(crate) fn push_prefs(p: &Prefs, out: &mut Vec<Command>, edit: impl FnOnce(&mut Prefs)) {
    let mut next = p.clone();
    edit(&mut next);
    if next != *p {
        out.push(Command::SetPref(PrefPatch::Edit { before: Box::new(p.clone()), after: Box::new(next) }));
    }
}

impl Settings {
    pub fn has_dialog(&self) -> bool {
        self.purge_ask.is_some()
    }

    pub fn close_dialog(&mut self) {
        self.purge_ask = None;
    }

    pub fn is_subpage(&self) -> bool {
        self.sub.is_some()
    }

    pub fn open_sub(&mut self, page: SubPage) {
        self.sub = Some(page);
    }

    pub fn close_sub(&mut self) -> bool {
        self.sub.take().is_some()
    }

    pub fn show(&mut self, ui: &mut Ui, frame: PageFrame, state: &ViewState, out: &mut Vec<Command>) -> PageOut {
        let mut page = PageOut::default();
        let rect = frame.rect;
        let theme = Theme::get(ui.ctx());
        let s = theme.scheme;
        let head = Rect::from_min_size(pos2(rect.left(), rect.top() + frame.top), vec2(rect.width(), parts::BAR_H));

        if let Some(sub) = self.sub {
            let back_r = Rect::from_min_size(pos2(head.left() + 4.0, head.center().y - 24.0), vec2(48.0, 48.0));
            if parts::put(ui, back_r, IconButton::new(Icon::ArrowBack).id_salt("set-sub-back")).clicked() {
                // The app's own back: it closes the sub-screen and plays the
                // same slide out the system's back gesture does.
                page.back = true;
            }
            let style = TypeRole::TitleLarge.emphasized();
            text::paint_line(
                ui,
                pos2(back_r.right() + 4.0, head.center().y - style.line_height * 0.5),
                sub.title(),
                style,
                s.on_surface,
                (head.right() - 16.0 - (back_r.right() + 4.0)).max(48.0),
            );
        } else {
            let style = TypeRole::TitleLarge.emphasized();
            text::paint_line(
                ui,
                pos2(head.left() + 16.0, head.center().y - style.line_height * 0.5),
                nav().settings,
                style,
                s.on_surface,
                head.width() - 32.0,
            );
        }

        let body = Rect::from_min_max(pos2(rect.left(), head.bottom()), rect.max);
        let scroll_salt = ("phone-settings-scroll", self.sub);
        let mut bui = ui.new_child(UiBuilder::new().max_rect(body).id_salt(("phone-settings", self.sub)));
        bui.set_clip_rect(body.intersect(ui.clip_rect()));
        crate::scroll(&bui, scroll_salt, frame.reset).show(&mut bui, |ui| {
            match self.sub {
                None => self.root(ui, body, state, out),
                Some(SubPage::PlayerLook) => self.sub_player_look(ui, state, out),
                Some(SubPage::Lyrics) => self.sub_lyrics(ui, state, out),
                Some(SubPage::Sound) => self.sub_sound(ui, state, out),
                Some(SubPage::Library) => self.sub_library(ui, state, out),
                Some(SubPage::Storage) => self.sub_storage(ui, state, out, &mut page),
                Some(SubPage::Services) => self.sub_services(ui, state, out, &mut page),
                Some(SubPage::Mesh) => self.mesh(ui, state, out, &mut page),
                Some(SubPage::System) => self.sub_system(ui, body, state, out, &mut page),
            }
            ui.add_space(24.0 + frame.bottom_pad);
        });
        self.show_purge_dialog(ui.ctx(), state, out);
        page
    }

    /// Root mobile Settings: clean Appearance top group, dedicated Network & Mode
    /// group, Streaming & Devices (no duplicate Services rows), Player, Storage,
    /// and System/Updates (zero desktop-only settings or duplicate controls).
    fn root(&mut self, ui: &mut Ui, body: Rect, state: &ViewState, out: &mut Vec<Command>) {
        let loc = state.prefs.resolved_locale();
        let m = mobile_in(loc);
        self.look(ui, state, out);
        self.network_mode(ui, state, out);

        // Streaming & Devices right up front without duplicate rows for the same page.
        let streaming_group = match loc {
            Locale::Ru => "Стриминг и устройства",
            Locale::En => "Streaming & devices",
        };
        group_title(ui, streaming_group);
        let svc_sub = self.services_subtitle(state);
        if category_row(ui, "set-cat-services", (0, 2), Icon::CloudDownload, m.cat_services, &svc_sub) {
            self.sub = Some(SubPage::Services);
        }
        let mesh_sub = self.mesh_subtitle(state);
        if category_row(ui, "set-cat-mesh", (1, 2), Icon::Sync, m.cat_mesh, &mesh_sub) {
            self.sub = Some(SubPage::Mesh);
        }

        group_title(ui, m.group_player);
        if category_row(ui, "set-cat-player", (0, 3), Icon::AutoAwesome, m.cat_player_look, m.cat_player_look_sub) {
            self.sub = Some(SubPage::PlayerLook);
        }
        if category_row(ui, "set-cat-lyrics", (1, 3), Icon::Lyrics, m.cat_lyrics, m.cat_lyrics_sub) {
            self.sub = Some(SubPage::Lyrics);
        }
        if category_row(ui, "set-cat-sound", (2, 3), Icon::Equalizer, m.cat_sound, m.cat_sound_sub) {
            self.sub = Some(SubPage::Sound);
        }

        group_title(ui, m.group_storage);
        if category_row(ui, "set-cat-library", (0, 2), Icon::LibraryMusic, m.cat_library, m.cat_library_sub) {
            self.sub = Some(SubPage::Library);
        }
        if category_row(ui, "set-cat-storage", (1, 2), Icon::Download, m.cat_storage, m.cat_storage_sub) {
            self.sub = Some(SubPage::Storage);
        }

        group_title(ui, common().more);
        let sys_sub = self.system_subtitle(state);
        if category_row(ui, "set-cat-system", (0, 1), Icon::Tune, m.cat_system, &sys_sub) {
            self.sub = Some(SubPage::System);
        }
        ui.add_space(16.0);
        nikgob_md3e::screens::brand::made_by(ui, body.x_range());
    }

    fn services_subtitle(&self, state: &ViewState) -> String {
        let loc = state.prefs.resolved_locale();
        let mut connected = Vec::new();
        for service in [Service::Spotify, Service::Youtube, Service::Soundcloud] {
            if let Some(acc) = state.account(service)
                && let Account::LoggedIn { name, audio, .. } = &acc.account
            {
                if service == Service::Spotify && !audio {
                    connected.push(match loc {
                        Locale::Ru => format!("Spotify · {name} (включить звук)"),
                        Locale::En => format!("Spotify · {name} (enable audio)"),
                    });
                } else {
                    connected.push(format!("{} · {name}", service.display_name()));
                }
            }
        }
        if !connected.is_empty() {
            return connected.join(" · ");
        }
        "Spotify, YouTube Music, SoundCloud, Deezer".to_owned()
    }

    fn system_subtitle(&self, state: &ViewState) -> String {
        let loc = state.prefs.resolved_locale();
        let u = update_in(loc);
        let ver = format!("v{}", state.update.current_version);
        match &state.update.status {
            UpdateStatus::Available(offer) => format!("{ver} → v{}", offer.version),
            UpdateStatus::Downloading { version, received, total } => {
                let pct = total
                    .filter(|t| *t > 0)
                    .map(|t| format!(" {}%", (received.saturating_mul(100) / t).min(100)))
                    .unwrap_or_default();
                format!("v{version} · {}{pct}", u.downloading)
            }
            UpdateStatus::ReadyToInstall { version, .. } => format!("{ver} · {} v{version}", u.install_apk_btn),
            _ => match loc {
                Locale::Ru => format!("{ver} · Обновления, первый запуск, расширенные"),
                Locale::En => format!("{ver} · Updates, setup wizard, advanced"),
            },
        }
    }

    fn mesh_subtitle(&self, state: &ViewState) -> String {
        let loc = state.prefs.resolved_locale();
        let mesh = &state.mesh;
        if mesh.enabled && mesh.paired {
            if let Some(sub) = this_mesh_subtitle(mesh, loc) {
                return sub;
            }
        }
        mobile_in(loc).cat_mesh_sub.to_owned()
    }

    fn look(&mut self, ui: &mut Ui, state: &ViewState, out: &mut Vec<Command>) {
        let p = &state.prefs;
        let loc = p.resolved_locale();
        let m = mobile_in(loc);
        group_title(ui, m.group_look);
        let lang_label = settings_in(loc).language_label;
        if let Some(lang) = language_picker(ui, (0, 2), Icon::Tune, lang_label, p.language, loc) {
            out.push(Command::SetPref(PrefPatch::Language(lang)));
        }
        let (r, _) = group_row(ui, Id::new("set-theme-row"), 1, 2, Sense::hover());
        // 48 dp tall touch targets inside the 56 dp row.
        let inner = r.shrink2(vec2(6.0, 4.0));
        let modes = [ThemeMode::System, ThemeMode::Dark, ThemeMode::Light];
        let at = modes.iter().position(|mode| *mode == p.theme).unwrap_or(0);
        if let Some(i) = segmented_bar(ui, "set-theme", inner, &[m.theme_system, m.theme_dark, m.theme_light], at) {
            push_prefs(p, out, |n| n.theme = modes[i]);
        }
    }

    fn network_mode(&mut self, ui: &mut Ui, state: &ViewState, out: &mut Vec<Command>) {
        let p = &state.prefs;
        let loc = p.resolved_locale();
        let m = mobile_in(loc);
        let labels = settings_row_labels_in(loc);
        let net_group = match loc {
            Locale::Ru => "Сеть и режим",
            Locale::En => "Network & mode",
        };
        group_title(ui, net_group);
        if let Some(on) = switch_sub(ui, "set-root-offline", (0, 2), Icon::DownloadDone, m.offline_mode, m.offline_mode_sub, p.offline_mode) {
            out.push(Command::SetPref(PrefPatch::OfflineMode(on)));
        }
        let low_bw_sub = match loc {
            Locale::Ru => "Без фоновых загрузок и синка",
            Locale::En => "Pauses background downloads and sync",
        };
        if let Some(on) = switch_sub(ui, "set-root-low-bw", (1, 2), Icon::Sync, labels.low_bandwidth, low_bw_sub, p.low_bandwidth) {
            out.push(Command::SetPref(PrefPatch::LowBandwidth(on)));
        }
    }

    /// Sub-screen: Appearance & Player (Search placement, Cover gestures, Cover
    /// shape & effects, Wavy progress bar, Ambient glow, Bitrate).
    fn sub_player_look(&mut self, ui: &mut Ui, state: &ViewState, out: &mut Vec<Command>) {
        let m = mobile();
        let p = &state.prefs;
        let loc = p.resolved_locale();

        group_title(ui, m.group_navigation);
        let search_at = if p.mobile_search_in_bar { 0 } else { 1 };
        if let Some(i) = connected_card(
            ui,
            "set-search-place",
            (0, 1),
            Icon::Search,
            m.search_placement,
            &[m.search_in_bar, m.search_on_top],
            search_at,
        ) {
            out.push(Command::SetPref(PrefPatch::MobileSearchInBar(i == 0)));
        }

        group_title(ui, m.group_player);
        if let Some(on) = switch_sub(ui, "set-cover-gestures", (0, 8), Icon::Tune, m.cover_gestures_title, m.cover_gestures_sub, p.mobile_cover_gestures) {
            out.push(Command::SetPref(PrefPatch::MobileCoverGestures(on)));
        }
        if let Some(shape) = cover_shape_picker(ui, (1, 8), m.cover_shape, p.cover_shape, loc) {
            push_prefs(p, out, |n| n.cover_shape = shape);
        }
        if let Some(on) = switch(ui, "set-cover-spin", (2, 8), Icon::Refresh, m.cover_spin, p.cover_spin) {
            push_prefs(p, out, |n| n.cover_spin = on);
        }
        if let Some(on) = switch(ui, "set-cover-pulse", (3, 8), Icon::GraphicEq, m.cover_pulse, p.cover_pulse) {
            push_prefs(p, out, |n| n.cover_pulse = on);
        }
        if let Some(on) = switch(ui, "set-cover-pause-morph", (4, 8), Icon::Album, m.cover_pause_morph, p.cover_pause_morph) {
            push_prefs(p, out, |n| n.cover_pause_morph = on);
        }
        if let Some(on) = switch(ui, "set-progress-wave", (5, 8), Icon::Equalizer, m.progress_wave, p.progress_wave) {
            push_prefs(p, out, |n| n.progress_wave = on);
        }
        let amb_choices = settings_choices_in(loc).ambient;
        let amb_modes = [Ambient::Off, Ambient::Glow, Ambient::Reactive];
        let amb_at = amb_modes.iter().position(|&a| a == p.ambient).unwrap_or(2);
        if let Some(i) = connected_card(
            ui,
            "set-ambient",
            (6, 8),
            Icon::AutoAwesome,
            m.ambient_bg,
            &[amb_choices[0].label, amb_choices[1].label, amb_choices[2].label],
            amb_at,
        ) {
            push_prefs(p, out, |n| n.ambient = amb_modes[i]);
        }
        if let Some(on) = switch(ui, "set-show-bitrate", (7, 8), Icon::Info, m.show_bitrate, p.show_bitrate) {
            push_prefs(p, out, |n| n.show_bitrate = on);
        }
    }

    /// Sub-screen: Lyrics highlight style, unit, text scale, timing offset, and visual polish.
    fn sub_lyrics(&mut self, ui: &mut Ui, state: &ViewState, out: &mut Vec<Command>) {
        let m = mobile();
        let p = &state.prefs;

        group_title(ui, m.group_lyrics_style);
        let style_at = (p.lyrics_style as usize).min(2);
        if let Some(i) = connected_card(
            ui,
            "set-lyrics-style",
            (0, 3),
            Icon::Lyrics,
            m.group_lyrics_style,
            &[m.lyrics_style_karaoke, m.lyrics_style_focus, m.lyrics_style_wave],
            style_at,
        ) {
            out.push(Command::SetPref(PrefPatch::LyricsStyle(i as u8)));
        }
        let unit_at = (p.lyrics_unit as usize).min(2);
        if let Some(i) = connected_card(
            ui,
            "set-lyrics-unit",
            (1, 3),
            Icon::Tune,
            m.lyrics_unit,
            &[m.lyrics_unit_letters, m.lyrics_unit_syllables, m.lyrics_unit_words],
            unit_at,
        ) {
            out.push(Command::SetPref(PrefPatch::LyricsUnit(i as u8)));
        }
        if let Some(on) = switch_sub(
            ui,
            "set-lyrics-wave-syl",
            (2, 3),
            Icon::Lyrics,
            m.lyrics_wave_syllables_only,
            m.lyrics_wave_syllables_only_sub,
            p.wave_syllables_only,
        ) {
            out.push(Command::SetPref(PrefPatch::WaveSyllablesOnly(on)));
        }

        group_title(ui, m.group_lyrics_layout);
        if let Some(v) = slider_card(
            ui,
            "set-lyrics-scale",
            (0, 6),
            Icon::Lyrics,
            m.lyrics_scale,
            p.lyrics_scale,
            0.8..=1.4,
            |v| format!("{}%", ((v * 20.0).round() * 5.0).clamp(80.0, 140.0) as u32),
        ) && let Some(scale) = lyrics_scale_edit(p.lyrics_scale, v)
        {
            push_prefs(p, out, |n| n.lyrics_scale = scale);
        }
        if let Some(lead) = lead_stepper_card(ui, "set-lyrics-lead", (1, 6), Icon::Tune, m.lyrics_lead_label, p.lyrics_lead) {
            out.push(Command::SetPref(PrefPatch::LyricsLead(lead)));
        }
        if let Some(on) = switch(ui, "set-lyrics-center", (2, 6), Icon::ViewList, m.lyrics_center, p.lyrics_align_center) {
            out.push(Command::SetPref(PrefPatch::LyricsAlignCenter(on)));
        }
        if let Some(on) = switch(ui, "set-lyrics-soft", (3, 6), Icon::AutoAwesome, m.lyrics_soft_edges, p.lyrics_soft_edges) {
            push_prefs(p, out, |n| n.lyrics_soft_edges = on);
        }
        if let Some(on) = switch(ui, "set-lyrics-glow", (4, 6), Icon::AutoAwesome, m.lyrics_glow, p.lyrics_glow) {
            push_prefs(p, out, |n| n.lyrics_glow = on);
        }
        if let Some(on) = switch(ui, "set-lyrics-cascade", (5, 6), Icon::ViewList, m.lyrics_cascade, p.lyrics_cascade) {
            push_prefs(p, out, |n| n.lyrics_cascade = on);
        }
        let loc = p.resolved_locale();
        let row_labels = settings_row_labels_in(loc);
        let tab_labels = settings_tabs_in(loc);
        group_title(ui, tab_labels.g_lyrics_search);
        if let Some(on) = switch(
            ui,
            "set-lyrics-from-streams",
            (0, 1),
            Icon::Lyrics,
            row_labels.lyrics_from_streams,
            p.lyrics_from_streams,
        ) {
            out.push(Command::SetPref(PrefPatch::LyricsFromStreams(on)));
        }
    }

    /// Sub-screen: Sound & Playback.
    fn sub_sound(&mut self, ui: &mut Ui, state: &ViewState, out: &mut Vec<Command>) {
        let m = mobile();
        let p = &state.prefs;

        group_title(ui, m.group_playback);
        if let Some(on) = switch(ui, "set-gapless", (0, 6), Icon::PlayArrow, m.gapless, p.gapless) {
            push_prefs(p, out, |n| n.gapless = on);
        }
        if let Some(on) = switch(ui, "set-norm", (1, 6), Icon::VolumeUp, m.normalization, p.normalization) {
            push_prefs(p, out, |n| n.normalization = on);
        }
        if let Some(on) = switch(ui, "set-autoplay", (2, 6), Icon::Radio, m.autoplay, p.autoplay) {
            out.push(Command::SetPref(PrefPatch::Autoplay(on)));
        }
        if let Some(on) = switch(ui, "set-eq-on", (3, 6), Icon::Equalizer, m.equalizer, p.eq_on) {
            push_prefs(p, out, |n| n.eq_on = on);
        }
        if let Some(on) = switch(ui, "set-speed-on", (4, 6), Icon::Tune, m.speed_control, p.speed_enabled) {
            push_prefs(p, out, |n| n.speed_enabled = on);
        }
        if let Some(on) = switch(ui, "set-keep-timbre", (5, 6), Icon::GraphicEq, m.keep_timbre, p.keep_timbre) {
            push_prefs(p, out, |n| n.keep_timbre = on);
        }
    }

    /// Sub-screen: Library & Recommendations.
    fn sub_library(&mut self, ui: &mut Ui, state: &ViewState, out: &mut Vec<Command>) {
        let m = mobile();
        let p = &state.prefs;

        group_title(ui, m.cat_library);
        if let Some(on) = switch(ui, "set-mixes-dl", (0, 4), Icon::DownloadDone, m.mixes_downloaded_only, p.mixes_downloaded_only) {
            push_prefs(p, out, |n| n.mixes_downloaded_only = on);
        }
        if let Some(on) = switch(ui, "set-lib-dl", (1, 4), Icon::LibraryMusic, m.library_only_downloaded, p.library_only_downloaded) {
            push_prefs(p, out, |n| n.library_only_downloaded = on);
        }
        if let Some(on) = switch(ui, "set-like-dl", (2, 4), Icon::Download, m.like_downloads, p.like_downloads) {
            push_prefs(p, out, |n| n.like_downloads = on);
        }
        if let Some(on) = switch(ui, "set-push-likes", (3, 4), Icon::Favorite, m.push_likes, p.push_likes) {
            push_prefs(p, out, |n| n.push_likes = on);
        }
    }

    /// Sub-screen: Downloads & Storage.
    fn sub_storage(&mut self, ui: &mut Ui, state: &ViewState, out: &mut Vec<Command>, page: &mut PageOut) {
        let m = mobile();
        let p = &state.prefs;
        let loc = p.resolved_locale();
        let st = &state.downloads.storage;
        let has_flac_action = st.cleaning_lossless
            || (p.phone_opus_only && (st.masters > 0 || st.lossless_bytes > 0));
        let group_n = 6 + usize::from(has_flac_action);

        group_title(ui, m.group_storage);
        let active_profile = (state.mesh.enabled && state.mesh.paired && !state.mesh.this.id.is_empty())
            .then_some((state.mesh.this.id.as_str(), state.mesh.this.profile));
        let used = self.opus_storage_rows(ui, state, out, 0, group_n, active_profile);

        let bitrates = [96u32, 128, 160, 192, 256, 320];
        let br_idx = bitrates.iter().position(|b| *b == p.opus_bitrate).unwrap_or(3);
        let br_labels: Vec<String> = bitrates.iter().map(|&b| mobile::fmt_kbps_in(loc, b)).collect();
        let br_refs: Vec<&str> = br_labels.iter().map(String::as_str).collect();
        if let Some(i) = menu_picker(ui, "set-opus-bitrate", (used, group_n), Icon::Tune, m.opus_bitrate, &br_refs, br_idx) {
            push_prefs(p, out, |n| n.opus_bitrate = bitrates[i]);
        }

        let cache_opts = cache_options_in(loc, p.stream_cache_mb);
        let cache_idx = cache_opts.iter().position(|(mb, _)| *mb == p.stream_cache_mb).unwrap_or(0);
        let cache_labels: Vec<&str> = cache_opts.iter().map(|(_, l)| l.as_str()).collect();
        if let Some(i) = menu_picker(ui, "set-stream-cache", (used + 1, group_n), Icon::Folder, m.stream_cache, &cache_labels, cache_idx) {
            push_prefs(p, out, |n| n.stream_cache_mb = cache_opts[i].0);
        }

        let clear_label = match loc {
            Locale::Ru => "Очистить кэш стримов",
            Locale::En => "Clear stream cache",
        };
        let cache_val = if state.stream_cache_bytes > 0 {
            nikgob_view::size_in(loc, state.stream_cache_bytes)
        } else {
            match loc {
                Locale::Ru => "Пусто".to_owned(),
                Locale::En => "Empty".to_owned(),
            }
        };
        let clear_clicked = ui
            .add_enabled_ui(state.stream_cache_bytes > 0, |ui| {
                link(ui, "set-clear-cache", (used + 2, group_n), Icon::Delete, clear_label, Some(&cache_val))
            })
            .inner;
        if clear_clicked {
            out.push(Command::ClearStreamCache);
        }

        if let Some(on) = switch(ui, "set-download-toasts", (used + 3, group_n), Icon::Info, m.download_toasts, p.download_toasts) {
            out.push(Command::SetPref(PrefPatch::DownloadToasts(on)));
        }

        let yt_title = settings_row_labels_in(loc).youtube_fallback;
        let yt_sub = settings_choices_in(loc).youtube_fallback[usize::from(p.youtube_fallback)].label;
        if let Some(on) = switch_sub(ui, "set-yt-fallback", (used + 4, group_n), Icon::Download, yt_title, yt_sub, p.youtube_fallback) {
            push_prefs(p, out, |n| n.youtube_fallback = on);
        }

        let order = p.source_order();
        let shown: Vec<(SourceKey, bool, Option<&str>)> = order
            .iter()
            .filter_map(|sw| {
                let view = state.downloads.sources.iter().find(|v| v.key == sw.key)?;
                view.available.then_some((sw.key, sw.on, view.status.as_deref()))
            })
            .collect();
        if !shown.is_empty() {
            group_title(ui, settings_tabs_in(loc).g_sources);
            let n = shown.len();
            for (i, (key, on, status)) in shown.into_iter().enumerate() {
                let label = key.display_name_in(loc);
                let salt = ("set-dl-src", key.as_str());
                let flipped = match status {
                    Some(sub) => switch_sub(ui, salt, (i, n), Icon::CloudDownload, label, sub, on),
                    None => switch(ui, salt, (i, n), Icon::CloudDownload, label, on),
                };
                if let Some(next_on) = flipped {
                    push_prefs(p, out, |prefs| {
                        let mut next = prefs.source_order();
                        if let Some(entry) = next.iter_mut().find(|s| s.key == key) {
                            entry.on = next_on;
                        }
                        prefs.download_sources = next;
                    });
                }
            }
        }

        group_title(ui, common().more);
        if link(ui, "set-open-downloads", (0, 2), Icon::Download, m.open_downloads, None) {
            page.nav = Some(Route::Downloads(DownloadsTab::Active));
        }
        if link(ui, "set-open-wishlist", (1, 2), Icon::CloudDownload, downloads_in(loc).tab_wishlist, None) {
            page.nav = Some(Route::Downloads(DownloadsTab::Wishlist));
        }
    }

    /// Sub-screen: Services & Accounts (Spotify up front, followed by YouTube
    /// Music, SoundCloud, and service switches).
    fn sub_services(&mut self, ui: &mut Ui, state: &ViewState, out: &mut Vec<Command>, page: &mut PageOut) {
        let loc = state.prefs.resolved_locale();
        let m = mobile_in(loc);
        let p = &state.prefs;
        self.streaming_account(ui, state, Service::Spotify, out, page);
        self.youtube(ui, state, out);
        self.streaming_account(ui, state, Service::Soundcloud, out, page);
        group_title(ui, m.group_services);
        if let Some(on) = switch(ui, "set-svc-sp", (0, 4), Icon::MusicNote, "Spotify", p.spotify_enabled) {
            push_prefs(p, out, |n| n.spotify_enabled = on);
        }
        if let Some(on) = switch(ui, "set-svc-yt", (1, 4), Icon::PlayArrow, "YouTube Music", p.youtube_enabled) {
            push_prefs(p, out, |n| n.youtube_enabled = on);
        }
        if let Some(on) = switch(ui, "set-svc-sc", (2, 4), Icon::CloudDownload, "SoundCloud", p.soundcloud_enabled) {
            push_prefs(p, out, |n| n.soundcloud_enabled = on);
        }
        if let Some(on) = switch(ui, "set-svc-dz", (3, 4), Icon::Album, "Deezer", p.deezer_enabled) {
            push_prefs(p, out, |n| n.deezer_enabled = on);
        }
    }

    fn is_copied_recently(&self, now: f64, tag: CopiedTag) -> bool {
        self.copied_at.is_some_and(|(at, k)| k == tag && now - at < 2.5)
    }

    fn streaming_account(
        &mut self,
        ui: &mut Ui,
        state: &ViewState,
        service: Service,
        out: &mut Vec<Command>,
        page: &mut PageOut,
    ) {
        use nikgob_core::i18n::{common_in, errors_in, search, settings_tabs};

        let Some(acc) = state.account(service) else { return };
        let loc = state.prefs.resolved_locale();
        let m = mobile_in(loc);
        let tabs = settings_tabs_in(loc);
        let now = anim::now(ui.ctx());
        let spotify = service == Service::Spotify;
        let key = service.as_str();
        let label = service.display_name();
        group_title(ui, label);
        if !acc.registered {
            parts::error(ui, tabs.not_in_this_build);
            return;
        }
        if acc.busy || matches!(acc.account, Account::LoggingIn(_)) {
            let (r, _) = group_row(ui, Id::new(("set-wait", key)), 0, 1, Sense::hover());
            parts::put(ui, Rect::from_center_size(r.center(), vec2(32.0, 32.0)), LoadingIndicator::new().size(32.0));
            if let Account::LoggingIn(Some(prompt)) = &acc.account {
                let hint = match prompt {
                    nikgob_view::LoginPrompt::OpenUrl(_) => tabs.finish_in_browser,
                    nikgob_view::LoginPrompt::Window(hint) => hint.as_str(),
                    _ => tabs.finish_in_window,
                };
                Self::service_note(ui, hint);
                let login_url = match prompt {
                    nikgob_view::LoginPrompt::OpenUrl(url) => Some(url.as_str()),
                    _ => None,
                };
                let n_actions = 1 + if login_url.is_some() { 2 } else { 0 };
                let mut row_i = 0;
                if let Some(url) = login_url {
                    let reopen_lbl = match loc {
                        Locale::Ru => "Открыть браузер снова",
                        Locale::En => "Open browser again",
                    };
                    if link(ui, &format!("set-{key}-reopen"), (row_i, n_actions), Icon::OpenInNew, reopen_lbl, None) {
                        page.open_url = Some(url.to_owned());
                    }
                    row_i += 1;
                    let copied = self.is_copied_recently(now, CopiedTag::LoginUrl);
                    let copy_lbl = match loc {
                        Locale::Ru => "Скопировать ссылку входа",
                        Locale::En => "Copy sign-in link",
                    };
                    let copy_val = copied.then_some(match loc {
                        Locale::Ru => "Скопировано",
                        Locale::En => "Copied",
                    });
                    if link(ui, &format!("set-{key}-copy-url"), (row_i, n_actions), Icon::ContentCopy, copy_lbl, copy_val) {
                        page.copy_text = Some(url.to_owned());
                        self.copied_at = Some((now, CopiedTag::LoginUrl));
                    }
                    row_i += 1;
                }
                // A Spotify logout also revokes an existing library grant during playback setup.
                let (id, action) =
                    if spotify { ("set-sp-stop", m.sign_out) } else { ("set-sc-cancel", common_in(loc).cancel) };
                if link(ui, id, (row_i, n_actions), Icon::Logout, action, None) {
                    out.push(Command::StreamLogout(service));
                }
            }
            return;
        }

        if let Account::LoggedIn { name, audio, .. } = &acc.account {
            self.spotify_edit_id = false;
            let needs_audio = spotify && !audio;
            let has_retry_audio = spotify && acc.audio_refused_until_hm.is_some();
            let total_rows = 2 + usize::from(needs_audio) + usize::from(has_retry_audio);
            let mut row_i = 0;
            if link(
                ui,
                &format!("set-{key}-out"),
                (row_i, total_rows),
                Icon::Logout,
                name,
                Some(m.sign_out),
            ) {
                out.push(Command::StreamLogout(service));
            }
            row_i += 1;
            if needs_audio {
                if link(ui, "set-sp-audio", (row_i, total_rows), Icon::VolumeUp, tabs.enable_sound, None) {
                    out.push(Command::StreamLogin { service, input: LoginInput::Playback });
                }
                row_i += 1;
            }
            if has_retry_audio {
                let retry_lbl = match loc {
                    Locale::Ru => "Попробовать звук снова",
                    Locale::En => "Retry Spotify audio",
                };
                if link(ui, "set-sp-retry-audio", (row_i, total_rows), Icon::Refresh, retry_lbl, None) {
                    out.push(Command::RetryStreamAudio(service));
                }
                row_i += 1;
            }
            let import_lbl = match loc {
                Locale::Ru => format!("Импортировать из {label}"),
                Locale::En => format!("Import from {label}"),
            };
            if link(ui, &format!("set-{key}-import"), (row_i, total_rows), Icon::CloudDownload, &import_lbl, None) {
                out.push(Command::ImportFromService(service));
            }
            if let Some(hm) = &acc.audio_refused_until_hm {
                parts::error(ui, &settings_tabs::fmt_no_audio_until_in(loc, label, hm));
            }
            if spotify && (needs_audio || acc.audio_refused_until_hm.is_some()) && state.prefs.youtube_enabled {
                Self::service_note(ui, m.spotify_fallback);
            }
        } else {
            let mut input = Some(LoginInput::Browser);
            if spotify {
                let saved = state.prefs.spotify_personal_app;
                let show_setup = !saved || self.spotify_edit_id;
                if show_setup {
                    let guide_intro = match loc {
                        Locale::Ru => "Нужен Spotify Premium. Быстрая настройка в 3 шага (Web API + Web Playback SDK):",
                        Locale::En => "Spotify Premium required. Quick 3-step setup (Web API + Web Playback SDK):",
                    };
                    Self::service_note(ui, guide_intro);
                    let dash_lbl = match loc {
                        Locale::Ru => "1. Открыть Spotify Dashboard",
                        Locale::En => "1. Open Spotify Dashboard",
                    };
                    if link(ui, "set-sp-dash", (0, 2), Icon::OpenInNew, dash_lbl, None) {
                        page.open_url = Some(SPOTIFY_DASHBOARD_URL.to_owned());
                    }
                    let copied = self.is_copied_recently(now, CopiedTag::RedirectUri);
                    let uri_lbl = match loc {
                        Locale::Ru => "2. Redirect URI",
                        Locale::En => "2. Redirect URI",
                    };
                    let uri_val = if copied {
                        match loc {
                            Locale::Ru => "Скопировано",
                            Locale::En => "Copied",
                        }
                    } else {
                        "127.0.0.1:8989/login"
                    };
                    if link(ui, "set-sp-copy-uri", (1, 2), Icon::ContentCopy, uri_lbl, Some(uri_val)) {
                        page.copy_text = Some(SPOTIFY_REDIRECT_URI.to_owned());
                        self.copied_at = Some((now, CopiedTag::RedirectUri));
                    }
                    ui.add_space(6.0);
                    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 64.0), Sense::hover());
                    let mut field = ui.new_child(UiBuilder::new().max_rect(r.shrink2(vec2(16.0, 0.0))));
                    TextField::new(&mut self.spotify_client_id, "3. Client ID")
                        .placeholder(if saved { tabs.saved } else { tabs.chars32 })
                        .width(r.width() - 32.0)
                        .id_salt("set-sp-client")
                        .show(&mut field);
                    let id = self.spotify_client_id.trim();
                    if !id.is_empty() || !saved {
                        input = is_valid_spotify_client_id(id)
                            .then(|| LoginInput::PersonalApp { client_id: id.to_owned() });
                        if input.is_none() && !id.is_empty() {
                            Self::service_note(ui, tabs.chars32);
                        }
                    }
                }
            }
            // The desktop phone preview has no Android sign-in window.
            #[cfg(not(target_os = "android"))]
            if service == Service::Soundcloud {
                let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 64.0), Sense::hover());
                let mut field = ui.new_child(UiBuilder::new().max_rect(r.shrink2(vec2(16.0, 0.0))));
                TextField::new(&mut self.soundcloud_token, "oauth_token")
                    .password(true)
                    .placeholder(tabs.paste_token)
                    .width(r.width() - 32.0)
                    .id_salt("set-sc-token")
                    .show(&mut field);
                if self.soundcloud_token.trim().is_empty() {
                    input = None;
                }
            }
            let show_change_id = spotify && state.prefs.spotify_personal_app && !self.spotify_edit_id;
            let n_rows = 1 + usize::from(show_change_id);
            let clicked = ui
                .add_enabled_ui(input.is_some(), |ui| {
                    link(ui, &format!("set-{key}-in"), (0, n_rows), Icon::Login, errors_in(loc).sign_in, None)
                })
                .inner;
            if clicked && let Some(input) = input {
                #[cfg(not(target_os = "android"))]
                let input = if service == Service::Soundcloud {
                    LoginInput::Cookies(std::mem::take(&mut self.soundcloud_token))
                } else {
                    input
                };
                out.push(Command::StreamLogin { service, input });
            }
            if show_change_id {
                let change_lbl = match loc {
                    Locale::Ru => "Сменить Client ID",
                    Locale::En => "Change Client ID",
                };
                if link(ui, "set-sp-change-id", (1, n_rows), Icon::Edit, change_lbl, Some(tabs.saved)) {
                    self.spotify_edit_id = true;
                }
            }
        }
        if let Account::Failed(why) = &acc.account {
            parts::error(ui, why);
        } else if let Some(error) = &acc.error {
            parts::error(ui, error);
        }
        if let Some(hm) = &acc.paused_until_hm {
            Self::service_note(ui, &search::fmt_paused_until_in(loc, label, hm));
        }
    }

    fn service_note(ui: &mut Ui, note: &str) {
        let color = Theme::get(ui.ctx()).scheme.on_surface_variant;
        let g = text::centred(ui, note, TypeRole::BodyMedium.style(), color, ui.available_width() - 40.0, 10);
        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), g.size().y + 16.0), Sense::hover());
        ui.painter().galley(pos2(r.center().x, r.top() + 8.0), g, color);
    }

    /// Sub-screen: About, Updates & Mobile-only Advanced Controls (zero desktop
    /// settings and zero duplicates of Root's Language / Data Saver toggles).
    fn sub_system(&mut self, ui: &mut Ui, body: Rect, state: &ViewState, out: &mut Vec<Command>, _page: &mut PageOut) {
        let p = &state.prefs;
        let loc = p.resolved_locale();
        let m = mobile_in(loc);
        let u = update_in(loc);

        group_title(ui, m.cat_system);
        let up = &state.update;
        let ver = format!("v{}", up.current_version);
        let (up_label, up_val, up_cmd) = match &up.status {
            UpdateStatus::Checking => (u.checking, ver, None),
            UpdateStatus::Downloading { version, received, total } => {
                let pct = total
                    .filter(|t| *t > 0)
                    .map(|t| format!(" {}%", (received.saturating_mul(100) / t).min(100)))
                    .unwrap_or_default();
                (u.downloading, format!("v{version}{pct}"), None)
            }
            UpdateStatus::Available(offer) => (
                if offer.can_auto_install { u.download_btn } else { u.open_release_btn },
                format!("{ver} → v{}", offer.version),
                Some(Command::StartUpdateDownload),
            ),
            UpdateStatus::ReadyToInstall { version, .. } => (
                u.install_apk_btn,
                format!("v{version}"),
                Some(Command::InstallReadyUpdate),
            ),
            UpdateStatus::UpToDate => (u.check_now_btn, format!("{ver} · {}", u.up_to_date), Some(Command::CheckForUpdates { manual: true })),
            UpdateStatus::Error(_) => (u.retry_btn, u.failed_prefix.to_owned(), Some(Command::CheckForUpdates { manual: true })),
            UpdateStatus::Idle => (u.check_now_btn, ver, Some(Command::CheckForUpdates { manual: true })),
        };
        if link(ui, "set-sys-update", (0, 2), Icon::Download, up_label, Some(&up_val))
            && let Some(cmd) = up_cmd
        {
            out.push(cmd);
        }
        let onb_label = match loc {
            Locale::Ru => "Мастер первого запуска",
            Locale::En => "Run setup wizard again",
        };
        if link(ui, "set-sys-onboarding", (1, 2), Icon::AutoAwesome, onb_label, None) {
            out.push(Command::SetPref(PrefPatch::FirstRun(true)));
        }

        let adv_group = match loc {
            Locale::Ru => "Расширенные",
            Locale::En => "Advanced",
        };
        group_title(ui, adv_group);
        let toggle_icon = if self.advanced_open { Icon::ExpandLess } else { Icon::ExpandMore };
        let toggle_lbl = match (loc, self.advanced_open) {
            (Locale::Ru, false) => "Показать расширенные параметры",
            (Locale::Ru, true) => "Скрыть расширенные параметры",
            (Locale::En, false) => "Show advanced options",
            (Locale::En, true) => "Hide advanced options",
        };
        let adv_rows = if self.advanced_open {
            if p.low_bandwidth { 2 } else { 6 }
        } else {
            1
        };
        if link(ui, "set-sys-adv-toggle", (0, adv_rows), toggle_icon, toggle_lbl, None) {
            self.advanced_open = !self.advanced_open;
        }
        if self.advanced_open {
            if let Some(on) = switch(ui, "set-sys-reduced-motion", (1, adv_rows), Icon::Tune, m.reduced_motion, p.reduced_motion) {
                push_prefs(p, out, |n| n.reduced_motion = on);
            }
            if !p.low_bandwidth {
                let (bg_recs, bg_enrich, bg_up, bg_prev) = match loc {
                    Locale::Ru => (
                        "Фоновые рекомендации",
                        "Фоновые обложки и тексты",
                        "Фоновое улучшение качества",
                        "Фоновые превью треков",
                    ),
                    Locale::En => (
                        "Background recommendations",
                        "Background covers & lyrics",
                        "Background quality upgrades",
                        "Background track previews",
                    ),
                };
                if let Some(on) = switch(ui, "set-sys-bg-recs", (2, adv_rows), Icon::Radio, bg_recs, p.net_bg_recs) {
                    out.push(Command::SetPref(PrefPatch::NetBgRecs(on)));
                }
                if let Some(on) = switch(ui, "set-sys-bg-enrich", (3, adv_rows), Icon::AutoAwesome, bg_enrich, p.net_bg_enrichment) {
                    out.push(Command::SetPref(PrefPatch::NetBgEnrichment(on)));
                }
                if let Some(on) = switch(ui, "set-sys-bg-upgrades", (4, adv_rows), Icon::Download, bg_up, p.net_bg_upgrades) {
                    out.push(Command::SetPref(PrefPatch::NetBgUpgrades(on)));
                }
                if let Some(on) = switch(ui, "set-sys-bg-previews", (5, adv_rows), Icon::PlayArrow, bg_prev, p.net_bg_previews) {
                    out.push(Command::SetPref(PrefPatch::NetBgPreviews(on)));
                }
            }
        }
        ui.add_space(16.0);
        nikgob_md3e::screens::brand::made_by(ui, body.x_range());
    }

    fn youtube(&mut self, ui: &mut Ui, state: &ViewState, out: &mut Vec<Command>) {
        let Some(acc) = state.account(Service::Youtube) else { return };
        let loc = state.prefs.resolved_locale();
        group_title(ui, "YouTube Music");
        match &acc.account {
            Account::LoggedIn { name, .. } => {
                if link(ui, "set-yt-out", (0, 2), Icon::Logout, name, Some(mobile_in(loc).sign_out)) {
                    out.push(Command::StreamLogout(Service::Youtube));
                }
                let imp = match loc {
                    Locale::Ru => "Импортировать из YouTube Music",
                    Locale::En => "Import from YouTube Music",
                };
                if link(ui, "set-yt-import", (1, 2), Icon::CloudDownload, imp, None) {
                    out.push(Command::ImportFromService(Service::Youtube));
                }
            }
            Account::LoggingIn(_) => {
                let (r, _) = group_row(ui, Id::new("set-yt-wait"), 0, 1, Sense::hover());
                crate::parts::put(ui, Rect::from_center_size(r.center(), vec2(32.0, 32.0)), LoadingIndicator::new().size(32.0));
            }
            _ => {
                if link(ui, "set-yt-in", (0, 1), Icon::Login, errors().sign_in, None) {
                    out.push(Command::StreamLogin { service: Service::Youtube, input: LoginInput::Browser });
                }
            }
        }
        if let Some(e) = &acc.error {
            parts::error(ui, e);
        }
    }

    fn mesh(&mut self, ui: &mut Ui, state: &ViewState, out: &mut Vec<Command>, page: &mut PageOut) {
        let m = &state.mesh;
        let loc = state.prefs.resolved_locale();
        let st = &state.downloads.storage;
        group_title(ui, mobile().group_mesh);
        let show_profile = m.enabled && m.paired && !m.this.id.is_empty();
        let n = if !m.enabled {
            1
        } else if m.paired {
            2 + usize::from(show_profile) + m.nodes.len()
        } else {
            2
        };
        if let Some(on) = switch(ui, "set-mesh", (0, n), Icon::Sync, mobile().my_devices, m.enabled) {
            out.push(Command::MeshSetEnabled(on));
        }
        if m.enabled {
            let theme = Theme::get(ui.ctx());
            let s = theme.scheme;
            let ts = TypeRole::BodyLarge.style();
            let ss = TypeRole::BodySmall.style();
            let transfer = m.this.transfer;
            let (r, resp) = group_row(ui, Id::new("set-this"), 1, n, if transfer.is_some() { Sense::click() } else { Sense::hover() });
            let c = pos2(r.left() + 12.0 + 20.0, r.center().y);
            phone::device_avatar(ui, c, 40.0, "set-this", m.this.kind, true, state.player.status == nikgob_view::Status::Playing);
            let name = if m.this.name.is_empty() { kind_label(m.this.kind).to_owned() } else { m.this.name.clone() };
            let sub = this_mesh_subtitle(m, loc);
            let right_pad = if transfer.is_some() { 52.0 } else { 16.0 };
            let tw = (r.right() - right_pad - (c.x + 36.0)).max(24.0);
            if let Some(sub) = sub {
                let y = r.center().y - (ts.line_height + ss.line_height) * 0.5;
                text::paint_line(ui, pos2(c.x + 36.0, y), name, ts, s.on_surface, tw);
                text::paint_line(ui, pos2(c.x + 36.0, y + ts.line_height), sub, ss, s.on_surface_variant, tw);
            } else {
                text::paint_line(ui, pos2(c.x + 36.0, r.center().y - ts.line_height * 0.5), name, ts, s.on_surface, tw);
            }
            if let Some(t) = transfer {
                let icon = if t.paused { Icon::PlayArrow } else { Icon::Pause };
                let ic = Rect::from_center_size(pos2(r.right() - 26.0, r.center().y), vec2(22.0, 22.0));
                icon.widget(true, s.primary, 22.0).paint_at(ui, ic);
                let frac = if t.total > 0 { (t.done as f64 / t.total as f64).clamp(0.0, 1.0) as f32 } else { 0.0 };
                let (x0, x1, y) = (r.left() + 14.0, r.right() - 14.0, r.bottom() - 3.0);
                ui.painter().line_segment([pos2(x0, y), pos2(x1, y)], Stroke::new(2.5, s.secondary_container));
                if frac > 0.001 {
                    ui.painter().line_segment([pos2(x0, y), pos2(x0 + (x1 - x0) * frac, y)], Stroke::new(2.5, s.primary));
                }
                if resp.clicked() {
                    out.push(Command::MeshPauseTransfer { node_id: m.this.id.clone(), paused: !t.paused });
                }
            }
            let mut row_i = 2;
            if show_profile {
                if let Some(next_profile) = profile_picker(ui, (row_i, n), m.this.profile) {
                    out.push(Command::MeshSetProfile { node_id: m.this.id.clone(), profile: next_profile });
                    if next_profile == MeshProfile::Full && state.prefs.phone_opus_only {
                        out.push(Command::SetPref(PrefPatch::PhoneOpusOnly(false)));
                    } else if profile_rank(next_profile) < profile_rank(m.this.profile) {
                        self.maybe_ask_purge(st, matches!(m.this.profile, MeshProfile::Full) || state.prefs.phone_opus_only);
                    }
                }
                row_i += 1;
            }
            if m.paired {
                for (k, node) in m.nodes.iter().enumerate() {
                    let (r, resp) = group_row(ui, Id::new(("set-node", node.id.as_str())), row_i + k, n, Sense::click());
                    let c = pos2(r.left() + 12.0 + 20.0, r.center().y);
                    let playing = node.online && node.playing.as_ref().is_some_and(|p| !p.paused);
                    phone::device_avatar(ui, c, 40.0, &format!("set-node-{}", node.id), node.kind, node.online, playing);
                    let alpha = if node.online { 1.0 } else { 0.55 };
                    let status = if node.online {
                        let online_str = match loc {
                            Locale::Ru => "В сети",
                            Locale::En => "Online",
                        };
                        format!("{online_str} · {}", node.profile.label())
                    } else {
                        match loc {
                            Locale::Ru => "Не в сети".to_owned(),
                            Locale::En => "Offline".to_owned(),
                        }
                    };
                    let tw = (r.right() - 16.0 - (c.x + 36.0)).max(24.0);
                    let y = r.center().y - (ts.line_height + ss.line_height) * 0.5;
                    text::paint_line(ui, pos2(c.x + 36.0, y), node.name.clone(), ts, s.on_surface.gamma_multiply(alpha), tw);
                    text::paint_line(ui, pos2(c.x + 36.0, y + ts.line_height), status, ss, s.on_surface_variant.gamma_multiply(alpha), tw);
                    if resp.clicked() {
                        page.nav = Some(Route::Devices);
                    }
                }
            }
        }
        if let Some(e) = &m.error {
            parts::error(ui, &e.text_in(nikgob_core::i18n::locale()));
        }
        // Quick Connect TV pairing row (works independently of Mesh pairing state).
        let mesh_i18n = nikgob_core::i18n::mesh_in(loc);
        group_title(ui, mesh_i18n.kind_tv);
        if category_row(ui, "set-connect-tv", (0, 1), Icon::Tv, mesh_i18n.connect_tv, mesh_i18n.tv_pair_mobile_sub) {
            nikgob_md3e::screens::tv_pair_dialog::request_open(ui.ctx());
        }
        if !m.enabled {
            return;
        }
        if !m.paired {
            self.pairing(ui, state, out);
            return;
        }
        if matches!(m.this.profile, MeshProfile::Favorites { .. }) {
            group_title(ui, mobile().group_favorites);
            let pins = &m.this.pins;
            let kept: Vec<&nikgob_view::PlaylistCard> = state.library.playlists.iter().filter(|p| p.id != LIKED_PLAYLIST && !p.pinned).collect();
            let n = 1 + kept.len();
            if let Some(on) = switch(ui, "set-pin-liked", (0, n), Icon::Favorite, nav().liked, pins.liked) {
                let mut p = pins.clone();
                p.liked = on;
                out.push(Command::MeshSetPins { node_id: m.this.id.clone(), pins: p });
            }
            for (k, pl) in kept.into_iter().enumerate() {
                let on = pins.playlists.contains(&pl.id);
                if switch(ui, ("set-pin", pl.id), (1 + k, n), Icon::QueueMusic, &pl.name, on).is_some() {
                    out.push(Command::MeshSetPins { node_id: m.this.id.clone(), pins: detail::toggle_pin(pins, pl.id) });
                }
            }
        }
    }

    /// In no ring yet: this phone's code for «Подключить» on the computer,
    /// or the computer's invitation pasted here.
    fn pairing(&mut self, ui: &mut Ui, state: &ViewState, out: &mut Vec<Command>) {
        let m = &state.mesh;
        let theme = Theme::get(ui.ctx());
        let s = theme.scheme;
        if let Some(code) = &m.code {
            let spaced: String = code.chars().map(|c| c.to_string()).collect::<Vec<_>>().join(" ");
            let g = text::centred(ui, spaced, TypeRole::DisplaySmall.style(), s.primary, ui.available_width() - 32.0, 1);
            let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), g.size().y + 24.0), Sense::hover());
            let card = r.shrink2(vec2(16.0, 0.0));
            paint::container(ui.painter(), card, Radii::all(24.0), s.surface_container_high, Stroke::NONE);
            ui.painter().galley(pos2(card.center().x, card.top() + 12.0), g, s.primary);
            ui.add_space(12.0);
        }
        match &m.pairing {
            MeshPairing::Working => {
                let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::hover());
                crate::parts::put(ui, Rect::from_center_size(r.center(), vec2(32.0, 32.0)), LoadingIndicator::new().size(32.0));
                return;
            }
            MeshPairing::Failed(why) => parts::error(ui, &why.text_in(nikgob_core::i18n::locale())),
            _ => {}
        }
        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 64.0), Sense::hover());
        let mut fui = ui.new_child(UiBuilder::new().max_rect(r.shrink2(vec2(16.0, 0.0))));
        TextField::new(&mut self.ticket, mobile().invitation).leading_icon(Icon::Link).width(r.width() - 32.0).id_salt("set-ticket").show(&mut fui);
        let ticket = ticket_of(&self.ticket);
        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::hover());
        let mut bui = ui.new_child(UiBuilder::new().max_rect(r.shrink2(vec2(16.0, 0.0))).layout(egui::Layout::right_to_left(egui::Align::Center)));
        if bui.add(Button::new(mobile().connect).icon(Icon::Link).style(Style::Filled).size(Size::S).enabled(ticket.is_some()).id_salt("set-join")).clicked()
            && let Some(t) = ticket
        {
            out.push(Command::MeshJoin { ticket: t });
            self.ticket.clear();
        }
    }

    fn opus_storage_rows(
        &mut self,
        ui: &mut Ui,
        state: &ViewState,
        out: &mut Vec<Command>,
        start_row: usize,
        group_n: usize,
        active_profile: Option<(&str, MeshProfile)>,
    ) -> usize {
        let loc = state.prefs.resolved_locale();
        let st = &state.downloads.storage;
        let m = mobile_in(loc);
        let label = m.opus_only;
        let mut used = 1;
        if let Some(on) = switch(ui, "set-opus-only", (start_row, group_n), Icon::GraphicEq, label, state.prefs.phone_opus_only) {
            out.push(Command::SetPref(PrefPatch::PhoneOpusOnly(on)));
            if on {
                if let Some((node_id, MeshProfile::Full)) = active_profile {
                    out.push(Command::MeshSetProfile {
                        node_id: node_id.to_owned(),
                        profile: MeshProfile::Library,
                    });
                }
                self.maybe_ask_purge(st, true);
            }
        }
        if st.cleaning_lossless {
            let theme = Theme::get(ui.ctx());
            let s = theme.scheme;
            let (r, _) = group_row(ui, Id::new("set-opus-cleaning"), start_row + 1, group_n, Sense::hover());
            let spin = Rect::from_center_size(pos2(r.left() + 16.0 + 12.0, r.center().y), vec2(24.0, 24.0));
            crate::parts::put(ui, spin, LoadingIndicator::new().size(24.0));
            let msg = mobile_in(loc).removing_flac;
            let ts = TypeRole::BodyLarge.style();
            text::paint_line(ui, pos2(r.left() + 56.0, r.center().y - ts.line_height * 0.5), msg, ts, s.on_surface_variant, r.width() - 72.0);
            used += 1;
        } else if state.prefs.phone_opus_only && (st.masters > 0 || st.lossless_bytes > 0) {
            let total = st.masters.saturating_add(st.lossless_bytes);
            let val = nikgob_view::size_in(loc, total);
            let rm_label = mobile_in(loc).remove_flac;
            if link(ui, "set-opus-purge", (start_row + 1, group_n), Icon::Delete, rm_label, Some(&val)) {
                self.purge_ask = Some(PurgeAsk {
                    masters: st.masters > 0,
                    convert_tracks: st.lossless_tracks > 0,
                });
            }
            used += 1;
        }
        used
    }

    fn maybe_ask_purge(&mut self, st: &StorageView, include_tracks_if_unknown: bool) {
        if st.cleaning_lossless {
            return;
        }
        if st.known {
            if st.masters > 0 || st.lossless_bytes > 0 {
                self.purge_ask = Some(PurgeAsk {
                    masters: st.masters > 0,
                    convert_tracks: st.lossless_tracks > 0,
                });
            }
        } else if include_tracks_if_unknown {
            self.purge_ask = Some(PurgeAsk {
                masters: true,
                convert_tracks: true,
            });
        }
    }

    fn show_purge_dialog(&mut self, ctx: &egui::Context, state: &ViewState, out: &mut Vec<Command>) {
        let Some(ask) = self.purge_ask else { return };
        let loc = state.prefs.resolved_locale();
        let st = &state.downloads.storage;
        let (title, cancel, confirm) = match loc {
            Locale::Ru => ("Удалить FLAC с телефона?", "Оставить", "Удалить FLAC"),
            Locale::En => ("Remove FLAC from phone?", "Keep", "Remove FLAC"),
        };
        let body = purge_dialog_body(loc, st, ask);
        let mut open = true;
        let res = Dialog::new("phone-purge-flac", title)
            .icon(Icon::Delete)
            .supporting(body)
            .action(cancel)
            .action(confirm)
            .show(ctx, &mut open);
        if res.action == Some(1) {
            out.push(Command::PurgeLossless {
                masters: ask.masters,
                convert_tracks: ask.convert_tracks,
            });
            self.purge_ask = None;
        } else if res.action == Some(0) || res.dismissed || !open {
            self.purge_ask = None;
        }
    }
}

/// Category navigation card with crisp unboxed 24 dp icon, title, subtitle, and chevron.
fn category_row(
    ui: &mut Ui,
    salt: &str,
    pos: (usize, usize),
    icon: Icon,
    title: &str,
    subtitle: &str,
) -> bool {
    let s = Theme::get(ui.ctx()).scheme;
    let id = Id::new(salt);
    let (r, resp) = group_row_h(ui, id, pos.0, pos.1, CAT_ROW_H, Sense::click());
    icon.widget(false, s.on_surface_variant, 24.0)
        .paint_at(ui, Rect::from_center_size(pos2(r.left() + 16.0 + 12.0, r.center().y), vec2(24.0, 24.0)));
    let chev = Rect::from_center_size(pos2(r.right() - 16.0 - 10.0, r.center().y), vec2(20.0, 20.0));
    Icon::ChevronRight.widget(false, s.on_surface_variant, 20.0).paint_at(ui, chev);
    let tx = r.left() + 56.0;
    let tw = (chev.left() - 8.0 - tx).max(24.0);
    let ts = TypeRole::BodyLarge.emphasized();
    let ss = TypeRole::BodySmall.style();
    let y = r.center().y - (ts.line_height + ss.line_height + 2.0) * 0.5;
    text::paint_line(ui, pos2(tx, y), title, ts, s.on_surface, tw);
    text::paint_line(ui, pos2(tx, y + ts.line_height + 2.0), subtitle, ss, s.on_surface_variant, tw);
    resp.clicked()
}

/// Grouped row containing a label over a full-width [`segmented_bar`].
fn connected_card(
    ui: &mut Ui,
    salt: &str,
    pos: (usize, usize),
    icon: Icon,
    label: &str,
    options: &[&str],
    selected: usize,
) -> Option<usize> {
    let s = Theme::get(ui.ctx()).scheme;
    let id = Id::new(salt);
    let (r, _) = group_row_h(ui, id, pos.0, pos.1, 96.0, Sense::hover());
    icon.widget(false, s.on_surface_variant, 20.0)
        .paint_at(ui, Rect::from_center_size(pos2(r.left() + 16.0 + 10.0, r.top() + 22.0), vec2(20.0, 20.0)));
    let ts = TypeRole::BodyMedium.emphasized();
    text::paint_line(ui, pos2(r.left() + 46.0, r.top() + 22.0 - ts.line_height * 0.5), label, ts, s.on_surface, r.width() - 62.0);
    // 48 dp tall segmented bar for comfortable thumb tapping.
    let bar = Rect::from_min_max(pos2(r.left() + 10.0, r.top() + 42.0), pos2(r.right() - 10.0, r.bottom() - 6.0));
    segmented_bar(ui, salt, bar, options, selected)
}

/// Width of a segment's own side padding. Two segments' padding and the
/// label of a phone's card («По буквам», "By syllables") must fit three to
/// a card 328 dp wide, so it is half of a button's 16 dp.
const SEG_PAD: f32 = 8.0;

/// A single-select segmented bar that always fits `rect`: its options cut
/// into equal slices of it (2 dp apart), each label one line cut with «…»
/// inside its own padding. The selected slice is the full-secondary pill
/// MD3E's connected group paints, its neighbours' inner corners small.
///
/// The bar is drawn here rather than with [`ConnectedGroup`] because that
/// sizes its members to their labels' natural width (+ 32 dp of padding
/// each), which runs three Russian options past the card's right edge on a
/// 360 dp phone.
pub(crate) fn segmented_bar(ui: &mut Ui, salt: impl std::hash::Hash + std::fmt::Debug, rect: Rect, options: &[&str], selected: usize) -> Option<usize> {
    let n = options.len();
    if n == 0 || rect.width() < 1.0 {
        return None;
    }
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let inner_r = Size::S.connected_inner();
    let full = rect.height() * 0.5;
    let gap = 2.0;
    let w = ((rect.width() - gap * (n as f32 - 1.0)) / n as f32).max(1.0);
    let id = Id::new(("seg", salt));
    let ts = TypeRole::LabelLarge.emphasized();
    let mut picked = None;
    for (i, label) in options.iter().enumerate() {
        let sel = i == selected;
        let slice = Rect::from_min_size(pos2(rect.left() + i as f32 * (w + gap), rect.top()), vec2(w, rect.height()));
        let resp = ui.interact(slice, id.with(i), Sense::click());
        let radii = Radii::sides(if i == 0 || sel { full } else { inner_r }, if i + 1 == n || sel { full } else { inner_r });
        let (bg, fg) = if sel {
            (s.secondary, s.on_secondary)
        } else {
            (s.secondary_container, s.on_secondary_container)
        };
        let bg = anim::color(ui.ctx(), id.with((i, "bg")), bg, theme.motion.fast_effects);
        let fg = anim::color(ui.ctx(), id.with((i, "fg")), fg, theme.motion.fast_effects);
        paint::container(ui.painter(), slice, radii, bg, Stroke::NONE);
        let layer = anim::fraction(ui.ctx(), id.with((i, "l")), if resp.is_pointer_button_down_on() { 0.10 } else { 0.0 }, theme.motion.fast_effects);
        paint::state_layer(ui.painter(), slice, radii, fg, layer);
        let g = text::line(ui, *label, ts, fg, (w - 2.0 * SEG_PAD).max(1.0));
        ui.painter().galley(pos2(slice.center().x - g.size().x * 0.5, slice.center().y - g.size().y * 0.5), g, fg);
        if resp.clicked() && !sel {
            picked = Some(i);
        }
    }
    picked
}

/// Paints the right-aligned slider value readout, lifting it into a crisp
/// primary-container pill while the user is actively dragging the thumb.
fn paint_slider_readout(ui: &Ui, card: Rect, text_val: String, active: bool) {
    let s = Theme::get(ui.ctx()).scheme;
    let ink = if active { s.on_primary_container } else { s.primary };
    let vg = text::line(ui, text_val, TypeRole::LabelLarge.emphasized(), ink, 96.0);
    let cy = card.top() + 22.0;
    if active {
        let pad_x = 10.0;
        let pill_h = (vg.size().y + 6.0).max(24.0);
        let pill_w = vg.size().x + pad_x * 2.0;
        let pill = Rect::from_min_size(pos2(card.right() - 12.0 - pill_w, cy - pill_h * 0.5), vec2(pill_w, pill_h));
        paint::container(ui.painter(), pill, Radii::all(pill_h * 0.5), s.primary_container, Stroke::NONE);
        ui.painter().galley(pos2(pill.center().x - vg.size().x * 0.5, pill.center().y - vg.size().y * 0.5), vg, ink);
    } else {
        ui.painter().galley(pos2(card.right() - 16.0 - vg.size().x, cy - vg.size().y * 0.5), vg, ink);
    }
}

/// Grouped row with title, live formatted readout (updates every frame while
/// dragging!), and an MD3E `Slider`.
#[allow(clippy::too_many_arguments)]
fn slider_card(
    ui: &mut Ui,
    salt: &str,
    pos: (usize, usize),
    icon: Icon,
    label: &str,
    value: f32,
    range: std::ops::RangeInclusive<f32>,
    format_val: impl Fn(f32) -> String,
) -> Option<f32> {
    let s = Theme::get(ui.ctx()).scheme;
    let id = Id::new(salt);
    let (r, _) = group_row_h(ui, id, pos.0, pos.1, 88.0, Sense::hover());
    let lo = *range.start();
    let hi = *range.end();
    let span = (hi - lo).max(1e-4);
    let norm = ((value - lo) / span).clamp(0.0, 1.0);

    // Run the slider BEFORE painting the header readout so `so.dragging` drives
    // live numeric feedback on every frame while the finger moves.
    let srect = Rect::from_min_max(pos2(r.left() + 14.0, r.top() + 38.0), pos2(r.right() - 14.0, r.bottom() - 4.0));
    let mut sui = ui.new_child(UiBuilder::new().max_rect(srect).id_salt((salt, "slider")));
    let so = Slider::new((salt, "sl"), norm).width(srect.width()).show(&mut sui);

    let live_value = so.dragging.or(so.committed).map(|t| lo + t * span).unwrap_or(value);
    icon.widget(false, s.on_surface_variant, 20.0)
        .paint_at(ui, Rect::from_center_size(pos2(r.left() + 16.0 + 10.0, r.top() + 22.0), vec2(20.0, 20.0)));
    paint_slider_readout(ui, r, format_val(live_value), so.dragging.is_some());
    let ts = TypeRole::BodyMedium.emphasized();
    text::paint_line(ui, pos2(r.left() + 46.0, r.top() + 22.0 - ts.line_height * 0.5), label, ts, s.on_surface, (r.width() - 150.0).max(48.0));

    // Only the frame the finger lets go of the slider (or a tap on it) is a
    // value the user chose: a held slider sends no pref per frame, so the
    // runtime writes the prefs file once per change instead of 60 times a
    // second.
    so.committed.map(|t| lo + t * span)
}

/// The lyrics scale a released slider commits: 5 % steps (0.8–1.4), or
/// nothing when that is the scale the prefs already have.
fn lyrics_scale_edit(current: f32, raw: f32) -> Option<f32> {
    let snapped = ((raw * 20.0).round() / 20.0).clamp(0.8, 1.4);
    ((snapped - current).abs() > 1e-4).then_some(snapped)
}

const LEAD_MIN: f32 = -0.5;
const LEAD_MAX: f32 = 0.5;

fn snap_lyrics_lead(raw: f32) -> f32 {
    let snapped = ((raw * 20.0).round() / 20.0).clamp(LEAD_MIN, LEAD_MAX);
    if snapped.abs() < 1e-4 { 0.0 } else { snapped }
}

fn step_lyrics_lead(current: f32, delta_steps: i32) -> Option<f32> {
    let steps = (current.clamp(LEAD_MIN, LEAD_MAX) * 20.0).round() as i32;
    let next_steps = (steps + delta_steps).clamp(-10, 10);
    let next = if next_steps == 0 { 0.0 } else { next_steps as f32 * 0.05 };
    ((next - current).abs() > 1e-4).then_some(next)
}

fn format_lyrics_lead(v: f32) -> String {
    let snapped = snap_lyrics_lead(v);
    if snapped.abs() < 0.005 {
        "0.00 s".to_owned()
    } else if snapped > 0.0 {
        format!("+{snapped:.2} s")
    } else {
        format!("−{:.2} s", snapped.abs())
    }
}

/// Compact timing offset card (`-0.50 s .. +0.50 s` in `0.05 s` steps) with
/// − / + stepper buttons flanking an MD3E slider and live readout while dragging.
fn lead_stepper_card(
    ui: &mut Ui,
    salt: &str,
    pos: (usize, usize),
    icon: Icon,
    label: &str,
    value: f32,
) -> Option<f32> {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let id = Id::new(salt);
    let (r, _) = group_row_h(ui, id, pos.0, pos.1, 88.0, Sense::hover());

    let cy = r.bottom() - 24.0;
    const BTN: f32 = 34.0;
    let minus_r = Rect::from_center_size(pos2(r.left() + 14.0 + BTN * 0.5, cy), vec2(BTN, BTN));
    let plus_r = Rect::from_center_size(pos2(r.right() - 14.0 - BTN * 0.5, cy), vec2(BTN, BTN));
    let can_minus = value > LEAD_MIN + 1e-3;
    let can_plus = value < LEAD_MAX - 1e-3;
    let mut next = None;

    for (rect, glyph, enabled, delta, tag) in [
        (minus_r, "−", can_minus, -1, "minus"),
        (plus_r, "+", can_plus, 1, "plus"),
    ] {
        let bid = id.with(tag);
        let hit = Rect::from_center_size(rect.center(), vec2(48.0, 48.0));
        let resp = ui.interact(hit, bid, if enabled { Sense::click() } else { Sense::hover() });
        let a = if enabled { 1.0 } else { 0.38 };
        let radii = Radii::all(BTN * 0.5);
        paint::container(ui.painter(), rect, radii, s.secondary_container.gamma_multiply(a), Stroke::NONE);
        if enabled {
            let layer = anim::fraction(
                ui.ctx(),
                bid.with("l"),
                if resp.is_pointer_button_down_on() { 0.12 } else { 0.0 },
                theme.motion.fast_effects,
            );
            paint::state_layer(ui.painter(), rect, radii, s.on_secondary_container, layer);
        }
        let fg = s.on_secondary_container.gamma_multiply(a);
        let g = text::line(ui, glyph, TypeRole::TitleMedium.emphasized(), fg, BTN);
        ui.painter().galley(pos2(rect.center().x - g.size().x * 0.5, rect.center().y - g.size().y * 0.5), g, fg);
        if enabled && resp.clicked() {
            next = step_lyrics_lead(value, delta);
        }
    }

    let span = LEAD_MAX - LEAD_MIN;
    let norm = ((value - LEAD_MIN) / span).clamp(0.0, 1.0);
    let mut live_val = next.unwrap_or(value);
    let mut dragging = false;
    let srect = Rect::from_min_max(pos2(minus_r.right() + 8.0, r.top() + 38.0), pos2(plus_r.left() - 8.0, r.bottom() - 4.0));
    if srect.width() > 24.0 {
        let mut sui = ui.new_child(UiBuilder::new().max_rect(srect).id_salt((salt, "slider")));
        let so = Slider::new((salt, "sl"), norm).width(srect.width()).show(&mut sui);
        if let Some(t) = so.dragging {
            dragging = true;
            live_val = snap_lyrics_lead(LEAD_MIN + t * span);
        }
        if let Some(t) = so.committed {
            let snapped = snap_lyrics_lead(LEAD_MIN + t * span);
            live_val = snapped;
            if (snapped - value).abs() > 1e-4 {
                next = Some(snapped);
            }
        }
    }

    icon.widget(false, s.on_surface_variant, 20.0)
        .paint_at(ui, Rect::from_center_size(pos2(r.left() + 16.0 + 10.0, r.top() + 22.0), vec2(20.0, 20.0)));
    paint_slider_readout(ui, r, format_lyrics_lead(live_val), dragging);
    let ts = TypeRole::BodyMedium.emphasized();
    text::paint_line(ui, pos2(r.left() + 46.0, r.top() + 22.0 - ts.line_height * 0.5), label, ts, s.on_surface, (r.width() - 150.0).max(48.0));
    next
}

/// The stream-cache sizes the phone offers, with the sizes of the prefs it
/// writes itself: «Выкл», then 256 MB to 2 GB. A size stored from another
/// screen (the desktop's slider sets any 100 MB step) is added in its place
/// rather than shown as its neighbour, so its own row is the one selected
/// and every other row stays pickable.
fn cache_options_in(loc: Locale, current: u32) -> Vec<(u32, String)> {
    const SIZES: [u32; 5] = [256, 500, 700, 1024, 2048];
    let mut sizes = SIZES.to_vec();
    if current != 0 && !sizes.contains(&current) {
        sizes.push(current);
        sizes.sort_unstable();
    }
    let mut opts = Vec::with_capacity(sizes.len() + 1);
    opts.push((0, mobile::fmt_cache_in(loc, 0)));
    opts.extend(sizes.into_iter().map(|mb| (mb, mobile::fmt_cache_in(loc, mb))));
    opts
}

/// Generic grouped menu picker row showing current value + chevron.
fn menu_picker(
    ui: &mut Ui,
    salt: &str,
    pos: (usize, usize),
    icon: Icon,
    label: &str,
    options: &[&str],
    selected: usize,
) -> Option<usize> {
    let s = Theme::get(ui.ctx()).scheme;
    let id = Id::new((salt, "row"));
    let (r, resp) = group_row(ui, id, pos.0, pos.1, Sense::click());
    icon.widget(false, s.on_surface_variant, 24.0)
        .paint_at(ui, Rect::from_center_size(pos2(r.left() + 16.0 + 12.0, r.center().y), vec2(24.0, 24.0)));
    let ts = TypeRole::BodyLarge.style();
    let chevron = Rect::from_center_size(pos2(r.right() - 16.0 - 9.0, r.center().y), vec2(18.0, 18.0));
    Icon::ExpandMore.widget(false, s.on_surface_variant, 18.0).paint_at(ui, chevron);
    let cur = options.get(selected).copied().unwrap_or("");
    let g = text::line(ui, cur, TypeRole::LabelLarge.style(), s.primary, 150.0);
    let val_x = chevron.left() - 6.0 - g.size().x;
    ui.painter().galley(pos2(val_x, r.center().y - g.size().y * 0.5), g, s.primary);
    text::paint_line(ui, pos2(r.left() + 56.0, r.center().y - ts.line_height * 0.5), label, ts, s.on_surface, (val_x - 12.0 - (r.left() + 56.0)).max(24.0));
    let mut menu = Menu::new((salt, "menu")).align_right(true);
    for (i, opt) in options.iter().enumerate() {
        menu = menu.item(MenuItem::new(*opt).selected(i == selected));
    }
    menu.attach(&resp).filter(|&i| i != selected)
}

/// Cover shape picker row over [`CoverShape::ALL`].
fn cover_shape_picker(ui: &mut Ui, pos: (usize, usize), label: &str, current: CoverShape, loc: Locale) -> Option<CoverShape> {
    let labels: Vec<&str> = CoverShape::ALL.iter().map(|s| s.label_in(loc)).collect();
    let selected = CoverShape::ALL.iter().position(|&s| s == current).unwrap_or(0);
    menu_picker(ui, "set-cover-shape", pos, Icon::AutoAwesome, label, &labels, selected).map(|i| CoverShape::ALL[i])
}

/// A two-line switch row (title + descriptive subtitle + toggle).
fn switch_sub(
    ui: &mut Ui,
    salt: impl std::hash::Hash + std::fmt::Debug,
    pos: (usize, usize),
    icon: Icon,
    label: &str,
    subtitle: &str,
    value: bool,
) -> Option<bool> {
    let s = Theme::get(ui.ctx()).scheme;
    let id = Id::new(&salt);
    let (r, resp) = group_row_h(ui, id, pos.0, pos.1, SUB_ROW_H, Sense::click());
    icon.widget(false, s.on_surface_variant, 24.0)
        .paint_at(ui, Rect::from_center_size(pos2(r.left() + 16.0 + 12.0, r.center().y), vec2(24.0, 24.0)));
    let ts = TypeRole::BodyLarge.style();
    let ss = TypeRole::BodySmall.style();
    let tw = (r.width() - 56.0 - 80.0).max(24.0);
    let y = r.center().y - (ts.line_height + ss.line_height + 2.0) * 0.5;
    text::paint_line(ui, pos2(r.left() + 56.0, y), label, ts, s.on_surface, tw);
    text::paint_line(ui, pos2(r.left() + 56.0, y + ts.line_height + 2.0), subtitle, ss, s.on_surface_variant, tw);
    let mut v = value;
    let sw = Rect::from_min_size(pos2(r.right() - 16.0 - 52.0, r.center().y - 16.0), vec2(52.0, 32.0));
    crate::parts::put(ui, sw, Switch::new(&mut v).id_salt(id.with("sw")));
    if v != value {
        Some(v)
    } else if resp.clicked() {
        Some(!value)
    } else {
        None
    }
}

fn profile_rank(p: MeshProfile) -> u8 {
    match p {
        MeshProfile::Full => 3,
        MeshProfile::Library => 2,
        MeshProfile::Favorites { .. } => 1,
        MeshProfile::SoundOnly => 0,
    }
}

fn purge_dialog_body(loc: Locale, st: &StorageView, ask: PurgeAsk) -> String {
    if !st.known {
        return match loc {
            Locale::Ru => "Удалить сохранённые на телефоне FLAC-оригиналы и перевести FLAC-треки в Opus? На ПК и Raspberry Pi оригиналы не трогаются.".to_owned(),
            Locale::En => "Remove FLAC masters saved on this phone and convert FLAC tracks to Opus? Originals on your PC and Raspberry Pi stay untouched.".to_owned(),
        };
    }
    let m_sz = nikgob_view::size_in(loc, st.masters);
    let t_sz = nikgob_view::size_in(loc, st.lossless_bytes);
    let n = st.lossless_tracks;
    match (loc, ask.masters && st.masters > 0, ask.convert_tracks && st.lossless_tracks > 0) {
        (Locale::Ru, true, true) => format!(
            "На телефоне лежит {m_sz} оригиналов и {t_sz} треков в FLAC ({n} шт.). Оригиналы удалятся, а FLAC-треки переведутся в Opus. На ПК и Raspberry Pi всё останется."
        ),
        (Locale::Ru, true, false) => format!(
            "На телефоне лежит {m_sz} FLAC-оригиналов. Удалить их с телефона, чтобы освободить место? На ПК и Raspberry Pi оригиналы останутся."
        ),
        (Locale::Ru, false, true) => format!(
            "На телефоне найдено {n} треков в FLAC ({t_sz}). Перевести их в Opus и удалить FLAC с телефона? На ПК и Raspberry Pi всё останется."
        ),
        (Locale::En, true, true) => format!(
            "This phone holds {m_sz} of FLAC masters and {t_sz} of FLAC tracks ({n}). Masters will be removed and FLAC tracks converted to Opus. Your PC and Raspberry Pi stay untouched."
        ),
        (Locale::En, true, false) => format!(
            "This phone holds {m_sz} of FLAC masters. Delete them from this phone to free space? Originals on your PC and Raspberry Pi stay untouched."
        ),
        (Locale::En, false, true) => format!(
            "Found {n} FLAC tracks ({t_sz}) on this phone. Convert them to Opus and remove the FLAC files locally? Your PC and Raspberry Pi stay untouched."
        ),
        (Locale::Ru, false, false) => "Удалить сохранённые FLAC-файлы с телефона? На ПК и Raspberry Pi всё останется.".to_owned(),
        (Locale::En, false, false) => "Remove saved FLAC files from this phone? Your PC and Raspberry Pi stay untouched.".to_owned(),
    }
}

/// A row of a group (`pos`: its place and the group's length) with a switch
/// at its end; the new value when it was flipped.
fn switch(ui: &mut Ui, salt: impl std::hash::Hash + std::fmt::Debug, pos: (usize, usize), icon: Icon, label: &str, value: bool) -> Option<bool> {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let id = Id::new(&salt);
    let (r, resp) = group_row(ui, id, pos.0, pos.1, Sense::click());
    icon.widget(false, s.on_surface_variant, 24.0).paint_at(ui, Rect::from_center_size(pos2(r.left() + 16.0 + 12.0, r.center().y), vec2(24.0, 24.0)));
    let ts = TypeRole::BodyLarge.style();
    text::paint_line(ui, pos2(r.left() + 56.0, r.center().y - ts.line_height * 0.5), label, ts, s.on_surface, r.width() - 56.0 - 80.0);
    let mut v = value;
    let sw = Rect::from_min_size(pos2(r.right() - 16.0 - 52.0, r.center().y - 16.0), vec2(52.0, 32.0));
    crate::parts::put(ui, sw, Switch::new(&mut v).id_salt(id.with("sw")));
    let flipped = v != value;
    if flipped {
        Some(v)
    } else if resp.clicked() {
        Some(!value)
    } else {
        None
    }
}

/// Subtitle under this phone's row in Межсеть: live transfer progress + speed,
/// copy completion, or its active storage profile.
fn this_mesh_subtitle(m: &nikgob_view::MeshView, loc: Locale) -> Option<String> {
    if let Some(t) = m.this.transfer {
        return Some(format_transfer_line(t, loc));
    }
    if let Some(c) = m.this.copy
        && c.goal > 0
    {
        let done = nikgob_view::size_in(loc, c.done);
        let goal = nikgob_view::size_in(loc, c.goal);
        if c.done >= c.goal {
            return Some(format!("{} · {goal}", m.this.profile.label()));
        }
        let of = nikgob_core::i18n::mesh_in(loc).size_of;
        return Some(format!("{done} {of} {goal}"));
    }
    if m.paired {
        Some(m.this.profile.label().to_owned())
    } else {
        None
    }
}

fn format_transfer_line(t: MeshTransfer, loc: Locale) -> String {
    let done = nikgob_view::size_in(loc, t.done);
    let total = nikgob_view::size_in(loc, t.total);
    let of = nikgob_core::i18n::mesh_in(loc).size_of;
    if t.paused {
        let paused = match loc {
            Locale::Ru => "Пауза",
            Locale::En => "Paused",
        };
        format!("{paused} · {done} {of} {total}")
    } else if t.speed > 0 {
        let spd = nikgob_view::size_in(loc, t.speed);
        let per_s = match loc {
            Locale::Ru => "с",
            Locale::En => "s",
        };
        format!("{done} {of} {total} · {spd}/{per_s}")
    } else {
        format!("{done} {of} {total}")
    }
}

/// Storage profile selector row for this phone (Full / Library / Favorites / Sound only).
fn profile_picker(ui: &mut Ui, pos: (usize, usize), current: MeshProfile) -> Option<MeshProfile> {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let id = Id::new("set-mesh-profile-row");
    let (r, resp) = group_row(ui, id, pos.0, pos.1, Sense::click());
    Icon::Download.widget(false, s.on_surface_variant, 24.0).paint_at(ui, Rect::from_center_size(pos2(r.left() + 16.0 + 12.0, r.center().y), vec2(24.0, 24.0)));
    let ts = TypeRole::BodyLarge.style();
    let chevron = Rect::from_center_size(pos2(r.right() - 16.0 - 9.0, r.center().y), vec2(18.0, 18.0));
    Icon::ExpandMore.widget(false, s.on_surface_variant, 18.0).paint_at(ui, chevron);
    let ls = TypeRole::LabelLarge.style();
    let g = text::line(ui, current.label(), ls, s.primary, 160.0);
    let val_x = chevron.left() - 6.0 - g.size().x;
    ui.painter().galley(pos2(val_x, r.center().y - g.size().y * 0.5), g, s.primary);
    let right = val_x - 12.0;
    text::paint_line(ui, pos2(r.left() + 56.0, r.center().y - ts.line_height * 0.5), i18n_mesh().stores, ts, s.on_surface, right - r.left() - 56.0);
    let fav_cap = match current {
        MeshProfile::Favorites { cap_bytes } => cap_bytes,
        _ => 16u64 << 30,
    };
    let opts = [
        MeshProfile::Full,
        MeshProfile::Library,
        MeshProfile::Favorites { cap_bytes: fav_cap },
        MeshProfile::SoundOnly,
    ];
    let mut menu = Menu::new("set-mesh-profile-menu").align_right(true);
    for opt in opts {
        let sel = std::mem::discriminant(&opt) == std::mem::discriminant(&current);
        menu = menu.item(MenuItem::new(opt.label()).selected(sel));
    }
    menu.attach(&resp).and_then(|i| opts.get(i).copied()).filter(|&p| p != current)
}

/// Root language picker preserving the `"set-lang-row"` / `"set-lang-menu"` IDs.
fn language_picker(ui: &mut Ui, pos: (usize, usize), icon: Icon, label: &str, current: LangPref, loc: Locale) -> Option<LangPref> {
    language_picker_ids(ui, "set-lang-row", "set-lang-menu", pos, icon, label, current, loc)
}

#[allow(clippy::too_many_arguments)]
fn language_picker_ids(
    ui: &mut Ui,
    row_salt: impl egui::AsId,
    menu_salt: impl egui::AsId,
    pos: (usize, usize),
    icon: Icon,
    label: &str,
    current: LangPref,
    loc: Locale,
) -> Option<LangPref> {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let id = Id::new(row_salt);
    let (r, resp) = group_row(ui, id, pos.0, pos.1, Sense::click());
    icon.widget(false, s.on_surface_variant, 24.0)
        .paint_at(ui, Rect::from_center_size(pos2(r.left() + 16.0 + 12.0, r.center().y), vec2(24.0, 24.0)));
    let ts = TypeRole::BodyLarge.style();
    let chevron = Rect::from_center_size(pos2(r.right() - 16.0 - 9.0, r.center().y), vec2(18.0, 18.0));
    Icon::ExpandMore.widget(false, s.on_surface_variant, 18.0).paint_at(ui, chevron);
    let ls = TypeRole::LabelLarge.style();
    let g = text::line(ui, current.label_in(loc), ls, s.primary, 140.0);
    let val_x = chevron.left() - 6.0 - g.size().x;
    ui.painter().galley(pos2(val_x, r.center().y - g.size().y * 0.5), g, s.primary);
    let right = val_x - 12.0;
    text::paint_line(ui, pos2(r.left() + 56.0, r.center().y - ts.line_height * 0.5), label, ts, s.on_surface, right - r.left() - 56.0);
    let mut menu = Menu::new(menu_salt).align_right(true);
    for &opt in &LangPref::ALL {
        menu = menu.item(MenuItem::new(opt.label_in(loc)).selected(opt == current));
    }
    menu.attach(&resp).and_then(|i| LangPref::ALL.get(i).copied()).filter(|&lang| lang != current)
}

/// A row of a group that leads somewhere (or does something): its icon,
/// its name, a value at its end. True when tapped.
fn link(ui: &mut Ui, salt: &str, pos: (usize, usize), icon: Icon, label: &str, value: Option<&str>) -> bool {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let id = Id::new(salt);
    let (r, resp) = group_row(ui, id, pos.0, pos.1, Sense::click());
    icon.widget(false, s.on_surface_variant, 24.0).paint_at(ui, Rect::from_center_size(pos2(r.left() + 16.0 + 12.0, r.center().y), vec2(24.0, 24.0)));
    let ts = TypeRole::BodyLarge.style();
    let mut right = r.right() - 16.0;
    if let Some(v) = value {
        let ls = TypeRole::LabelLarge.style();
        let g = text::line(ui, v, ls, s.primary, 140.0);
        right -= g.size().x;
        ui.painter().galley(pos2(right, r.center().y - g.size().y * 0.5), g, s.primary);
        right -= 12.0;
    }
    text::paint_line(ui, pos2(r.left() + 56.0, r.center().y - ts.line_height * 0.5), label, ts, s.on_surface, right - r.left() - 56.0);
    resp.clicked()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn services_dispatch_logins_toggles_audio_and_logout_from_phone_rows() {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        nikgob_md3e::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        nikgob_md3e::icons::install(&ctx);
        Theme::default().install(&ctx);
        let mut state = ViewState::default();
        state.accounts = [Service::Spotify, Service::Soundcloud]
            .into_iter()
            .map(|service| nikgob_view::AccountView {
                service,
                registered: true,
                enabled: true,
                account: Account::LoggedOut,
                usable: false,
                busy: false,
                error: None,
                audio: false,
                audio_refused_until_hm: None,
                paused_until: None,
                paused_until_hm: None,
                suggestions: None,
                suggestions_note: None,
                soloist: None,
            })
            .collect();
        state.prefs.spotify_personal_app = true;
        let mut settings = Settings::default();
        let mut time = 0.0;
        let mut tap = |row: &str, settings: &mut Settings, state: &ViewState| {
            let mut out = Vec::new();
            let mut frame = |events| {
                time += 0.05;
                let mut done = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(390.0, 1200.0))),
                        time: Some(time),
                        events,
                        ..Default::default()
                    },
                    |root| {
                        let mut page = PageOut::default();
                        egui::CentralPanel::default().show(root, |ui| settings.sub_services(ui, state, &mut out, &mut page));
                    },
                );
                done.textures_delta.clear();
            };
            frame(Vec::new());
            let pos = ctx.read_response(Id::new(row)).expect("service row").rect.center();
            frame(vec![egui::Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                frame(vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                }]);
            }
            out
        };
        for (service, toggle) in [(Service::Spotify, "set-svc-sp"), (Service::Soundcloud, "set-svc-sc")] {
            let row = format!("set-{}-in", service.as_str());
            let input = LoginInput::Browser;
            #[cfg(not(target_os = "android"))]
            let input = if service == Service::Soundcloud {
                assert!(tap(&row, &mut settings, &state).is_empty());
                settings.soundcloud_token = "example".into();
                LoginInput::Cookies("example".into())
            } else {
                input
            };
            assert_eq!(tap(&row, &mut settings, &state), vec![Command::StreamLogin { service, input }]);
            #[cfg(not(target_os = "android"))]
            assert!(settings.soundcloud_token.is_empty());
            let commands = tap(toggle, &mut settings, &state);
            let [Command::SetPref(PrefPatch::Edit { before, after })] = commands.as_slice() else {
                panic!("unexpected toggle commands: {commands:?}");
            };
            for &kind in Service::ALL {
                assert_eq!(after.service_enabled(kind), before.service_enabled(kind) ^ (kind == service));
            }
        }
        state.prefs.spotify_personal_app = false;
        assert!(tap("set-spotify-in", &mut settings, &state).is_empty());
        settings.spotify_client_id = "a".repeat(32);
        assert_eq!(
            tap("set-spotify-in", &mut settings, &state),
            vec![Command::StreamLogin {
                service: Service::Spotify,
                input: LoginInput::PersonalApp { client_id: "a".repeat(32) },
            }]
        );
        for a in &mut state.accounts {
            a.account = Account::LoggedIn { name: "Listener".into(), audio: false, premium: Some(true) };
        }
        assert_eq!(
            tap("set-sp-audio", &mut settings, &state),
            vec![Command::StreamLogin { service: Service::Spotify, input: LoginInput::Playback }]
        );
        for service in [Service::Spotify, Service::Soundcloud] {
            let row = format!("set-{}-out", service.as_str());
            assert_eq!(tap(&row, &mut settings, &state), vec![Command::StreamLogout(service)]);
        }
        state.accounts[0].account = Account::Failed("Premium".into());
        state.accounts[0].paused_until_hm = Some("14:05".into());
        state.accounts[1].account = Account::LoggingIn(Some(nikgob_view::LoginPrompt::Window("Sign in".into())));
        assert_eq!(tap("set-sc-cancel", &mut settings, &state), vec![Command::StreamLogout(Service::Soundcloud)]);
    }

    #[test]
    fn a_group_is_round_at_its_ends() {
        assert_eq!(row_radii(0, 3).0, [GROUP_END, GROUP_END, GROUP_INNER, GROUP_INNER]);
        assert_eq!(row_radii(1, 3).0, [GROUP_INNER; 4]);
        assert_eq!(row_radii(2, 3).0, [GROUP_INNER, GROUP_INNER, GROUP_END, GROUP_END]);
        assert_eq!(row_radii(0, 2).0, [GROUP_END, GROUP_END, GROUP_INNER, GROUP_INNER]);
        assert_eq!(row_radii(1, 2).0, [GROUP_INNER, GROUP_INNER, GROUP_END, GROUP_END]);
        assert_eq!(row_radii(0, 1).0, [GROUP_END; 4]);
    }

    #[test]
    fn language_picker_opens_menu_and_emits_patch() {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        nikgob_md3e::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        nikgob_md3e::icons::install(&ctx);
        Theme::default().install(&ctx);

        let mut settings = Settings::default();
        let mut state = ViewState::default();
        state.prefs.language = LangPref::Ru;
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 800.0));
        let frame = PageFrame { rect: screen, top: 0.0, bottom_pad: 0.0, reset: false };
        let mut t = 0.0;
        let mut step = |events: Vec<egui::Event>, state: &ViewState| -> (Vec<Command>, Option<Vec<Rect>>) {
            t += 0.1;
            let mut out = Vec::new();
            let mut rects = None;
            let mut done = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), time: Some(t), events, ..Default::default() },
                |root| {
                    egui::CentralPanel::default().show(root, |ui| {
                        settings.show(ui, frame, state, &mut out);
                    });
                    rects = Menu::item_rects(root, "set-lang-menu");
                },
            );
            done.textures_delta.clear();
            (out, rects)
        };

        step(Vec::new(), &state);
        let row_rect = ctx.read_response(Id::new("set-lang-row")).expect("language row").rect;
        let tap_row = row_rect.center();
        let click = |pos: egui::Pos2, pressed: bool| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        step(vec![egui::Event::PointerMoved(tap_row)], &state);
        step(Vec::new(), &state);
        step(vec![click(tap_row, true)], &state);
        step(vec![click(tap_row, false)], &state);
        let (_, rects) = step(Vec::new(), &state);
        let item_rects = rects.expect("open language menu");
        assert_eq!(item_rects.len(), LangPref::ALL.len());
        let en_idx = LangPref::ALL.iter().position(|l| *l == LangPref::En).expect("En option");
        let pick_pos = item_rects[en_idx].center();
        step(vec![egui::Event::PointerMoved(pick_pos)], &state);
        step(Vec::new(), &state);
        let (mut out, _) = step(vec![click(pick_pos, true)], &state);
        out.extend(step(vec![click(pick_pos, false)], &state).0);
        out.extend(step(Vec::new(), &state).0);
        assert!(out.contains(&Command::SetPref(PrefPatch::Language(LangPref::En))), "{out:?}");
    }

    /// A row that changes one field sends that field, not the whole copy —
    /// and a row that changes nothing sends nothing (no command, no write).
    #[test]
    fn a_row_sends_only_what_it_changed() {
        let p = Prefs::default();
        let mut out = Vec::new();
        push_prefs(&p, &mut out, |_| {});
        push_prefs(&p, &mut out, |n| n.lyrics_scale = p.lyrics_scale);
        assert!(out.is_empty(), "{out:?}");
        push_prefs(&p, &mut out, |n| n.lyrics_scale = 1.25);
        assert_eq!(out.len(), 1, "{out:?}");
        let Command::SetPref(PrefPatch::Edit { before, after }) = &out[0] else {
            panic!("a diff patch, not the whole prefs: {:?}", out[0]);
        };
        assert_eq!(before.lyrics_scale, p.lyrics_scale);
        assert_eq!(after.lyrics_scale, 1.25);
        assert_eq!(after.theme, p.theme);
    }

    /// A held slider only commits the value it was let go of; a scale that
    /// rounds to the one the prefs have sends nothing.
    #[test]
    fn a_held_lyrics_slider_sends_one_change() {
        assert_eq!(lyrics_scale_edit(1.0, 1.0), None);
        assert_eq!(lyrics_scale_edit(1.0, 1.02), None, "rounds to 1.00");
        assert_eq!(lyrics_scale_edit(1.0, 1.06), Some(1.05));
        assert_eq!(lyrics_scale_edit(1.35, 1.37), None, "1.37 snaps back to the stored 1.35");
        assert_eq!(lyrics_scale_edit(0.85, 0.01), Some(0.8), "clamped to the slider's range");
        assert_eq!(lyrics_scale_edit(1.2, 2.0), Some(1.4));
    }

    #[test]
    fn lyrics_lead_steps_cleanly_within_range() {
        assert_eq!(step_lyrics_lead(0.20, 1), Some(0.25));
        assert_eq!(step_lyrics_lead(0.20, -1), Some(0.15));
        assert_eq!(step_lyrics_lead(0.05, -1), Some(0.0));
        assert_eq!(step_lyrics_lead(0.50, 1), None);
        assert_eq!(step_lyrics_lead(-0.50, -1), None);
        assert_eq!(format_lyrics_lead(0.0), "0.00 s");
        assert_eq!(format_lyrics_lead(0.20), "+0.20 s");
        assert_eq!(format_lyrics_lead(-0.15), "−0.15 s");
    }

    /// Both cache sizes the prefs are created with are on the phone's list,
    /// and a size set elsewhere keeps a row of its own.
    #[test]
    fn the_cache_picker_holds_every_size_it_may_show() {
        for loc in Locale::ALL {
            let opts = cache_options_in(loc, Prefs::default().stream_cache_mb);
            assert!(opts.iter().any(|(mb, _)| *mb == 500), "{loc:?}: {opts:?}");
            let opts = cache_options_in(loc, Prefs::first_start().stream_cache_mb);
            assert!(opts.iter().any(|(mb, _)| *mb == 700), "{loc:?}: {opts:?}");
            assert_eq!(opts[0].0, 0, "«Выкл» first");
            // A size the list does not know is added where it belongs and
            // is the row the picker shows as current.
            let opts = cache_options_in(loc, 640);
            let i = opts.iter().position(|(mb, _)| *mb == 640).expect("640 MB has a row");
            assert!(opts[i - 1].0 < 640 && opts[i + 1].0 > 640, "{opts:?}");
            assert_eq!(opts[i].1, mobile::fmt_cache_in(loc, 640));
            // Every row is a size of its own, so every menu entry picks.
            let mut sizes: Vec<u32> = opts.iter().map(|(mb, _)| *mb).collect();
            let n = sizes.len();
            sizes.sort_unstable();
            sizes.dedup();
            assert_eq!(sizes.len(), n);
        }
    }

    #[test]
    fn subpage_opens_and_unwinds_cleanly() {
        let mut settings = Settings::default();
        assert!(!settings.is_subpage());
        settings.open_sub(SubPage::Lyrics);
        assert!(settings.is_subpage());
        assert!(settings.close_sub());
        assert!(!settings.is_subpage());
        assert!(!settings.close_sub());
    }

    #[test]
    fn the_ticket_is_found_in_what_was_pasted() {
        assert_eq!(ticket_of("nkm1ABCDEFGH"), Some("nkm1ABCDEFGH".to_owned()));
        assert_eq!(ticket_of("curl … | sh -s -- nkm1QWERTYUI12 "), Some("nkm1QWERTYUI12".to_owned()));
        assert_eq!(ticket_of("\"nkm1ZZZZZZZZZ\""), Some("nkm1ZZZZZZZZZ".to_owned()));
        assert_eq!(ticket_of("hello"), None);
        assert_eq!(ticket_of("nkm1"), None);
    }

    #[test]
    fn opus_only_toggle_prompts_purge_when_flac_present() {
        let mut settings = Settings::default();
        let st = StorageView {
            known: true,
            library: 5 << 30,
            masters: 14 << 30,
            lossless_tracks: 50,
            lossless_bytes: 1 << 30,
            cleaning_lossless: false,
            disks: Vec::new(),
        };
        settings.maybe_ask_purge(&st, true);
        assert_eq!(settings.purge_ask, Some(PurgeAsk { masters: true, convert_tracks: true }));
        assert!(settings.has_dialog());
        let body = purge_dialog_body(Locale::Ru, &st, settings.purge_ask.unwrap());
        assert!(body.contains("50"), "{body}");
        assert!(body.contains("Raspberry Pi"), "{body}");
        settings.close_dialog();
        assert!(!settings.has_dialog());
    }

    #[test]
    fn lyrics_sliders_update_displayed_value_live_while_dragging() {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        nikgob_md3e::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        nikgob_md3e::icons::install(&ctx);
        Theme::default().install(&ctx);

        let mut settings = Settings::default();
        settings.open_sub(SubPage::Lyrics);
        let mut state = ViewState::default();
        state.prefs.lyrics_scale = 1.0;
        state.prefs.lyrics_lead = 0.0;

        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(392.0, 1200.0));
        let frame = PageFrame { rect: screen, top: 0.0, bottom_pad: 0.0, reset: false };
        let mut t = 0.0;
        let mut step = |events: Vec<egui::Event>| -> (Vec<Command>, Vec<String>) {
            t += 0.05;
            let mut out = Vec::new();
            let mut done = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), time: Some(t), events, ..Default::default() },
                |root| {
                    egui::CentralPanel::default().frame(egui::Frame::NONE).show(root, |ui| {
                        settings.show(ui, frame, &state, &mut out);
                    });
                },
            );
            done.textures_delta.clear();
            let texts: Vec<String> = done
                .shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Text(txt) => Some(txt.galley.text().to_owned()),
                    _ => None,
                })
                .collect();
            (out, texts)
        };

        let (_, initial_texts) = step(Vec::new());
        assert!(initial_texts.iter().any(|s| s == "100%"), "initial scale 100%: {initial_texts:?}");
        assert!(initial_texts.iter().any(|s| s == "0.00 s"), "initial lead 0.00 s: {initial_texts:?}");

        // Drag the lyrics scale slider toward the right edge WITHOUT releasing.
        let scale_card = ctx.read_response(Id::new("set-lyrics-scale")).expect("lyrics scale card").rect;
        let drag_start = pos2(scale_card.center().x, scale_card.bottom() - 24.0);
        let drag_to = pos2(scale_card.right() - 24.0, scale_card.bottom() - 24.0);
        step(vec![egui::Event::PointerMoved(drag_start)]);
        step(vec![egui::Event::PointerButton {
            pos: drag_start,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        }]);
        let (cmds_dragging, drag_texts) = step(vec![egui::Event::PointerMoved(drag_to)]);
        assert!(cmds_dragging.is_empty(), "prefs must not spam writes while dragging: {cmds_dragging:?}");
        assert!(
            drag_texts.iter().any(|s| s == "135%" || s == "140%"),
            "displayed scale must update live during drag, got: {drag_texts:?}"
        );
        // Release commits once.
        let (cmds_release, _) = step(vec![egui::Event::PointerButton {
            pos: drag_to,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        }]);
        assert_eq!(cmds_release.len(), 1, "release commits one pref edit: {cmds_release:?}");

        // Drag the lyrics timing offset slider toward the right WITHOUT releasing.
        let lead_card = ctx.read_response(Id::new("set-lyrics-lead")).expect("lyrics lead card").rect;
        let l_start = pos2(lead_card.center().x, lead_card.bottom() - 24.0);
        let l_to = pos2(lead_card.right() - 72.0, lead_card.bottom() - 24.0);
        step(vec![egui::Event::PointerMoved(l_start)]);
        step(vec![egui::Event::PointerButton {
            pos: l_start,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        }]);
        let (lead_drag_cmds, lead_drag_texts) = step(vec![egui::Event::PointerMoved(l_to)]);
        assert!(lead_drag_cmds.is_empty(), "lead slider must not spam writes while dragging: {lead_drag_cmds:?}");
        assert!(
            lead_drag_texts.iter().any(|s| s.starts_with('+') && s.ends_with(" s")),
            "displayed timing offset must update live during drag, got: {lead_drag_texts:?}"
        );
    }

    #[test]
    fn mobile_system_settings_never_exposes_desktop_settings_fallback() {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        nikgob_md3e::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        nikgob_md3e::icons::install(&ctx);
        Theme::default().install(&ctx);

        let mut settings = Settings::default();
        settings.open_sub(SubPage::System);
        let state = ViewState::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(392.0, 900.0));
        let frame = PageFrame { rect: screen, top: 0.0, bottom_pad: 0.0, reset: false };
        let mut out = Vec::new();
        let mut done = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), time: Some(0.1), ..Default::default() },
            |root| {
                egui::CentralPanel::default().frame(egui::Frame::NONE).show(root, |ui| {
                    settings.show(ui, frame, &state, &mut out);
                });
            },
        );
        done.textures_delta.clear();
        assert!(ctx.read_response(Id::new("set-all")).is_none(), "full desktop settings link must be removed on mobile");
        assert!(ctx.read_response(Id::new("set-sys-lang")).is_none(), "duplicate language picker must be removed from System");
        assert!(ctx.read_response(Id::new("set-sys-low-bw")).is_none(), "duplicate data saver must be removed from System");
        assert!(ctx.read_response(Id::new("set-sys-onboarding")).is_some(), "onboarding restart link should be present");
    }

    #[test]
    fn mobile_root_merges_services_and_system_shows_live_update_pct() {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        nikgob_md3e::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        nikgob_md3e::icons::install(&ctx);
        Theme::default().install(&ctx);

        let mut settings = Settings::default();
        let mut state = ViewState::default();
        state.update.current_version = "0.2.1".into();
        state.update.status = UpdateStatus::Downloading {
            version: "0.2.2".into(),
            received: 42,
            total: Some(100),
        };
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(392.0, 1200.0));
        let frame = PageFrame { rect: screen, top: 0.0, bottom_pad: 0.0, reset: false };
        let mut out = Vec::new();
        let mut done = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), time: Some(0.1), ..Default::default() },
            |root| {
                egui::CentralPanel::default().frame(egui::Frame::NONE).show(root, |ui| {
                    settings.show(ui, frame, &state, &mut out);
                });
            },
        );
        done.textures_delta.clear();
        assert!(ctx.read_response(Id::new("set-cat-spotify")).is_none(), "duplicate Spotify root row removed");
        assert!(ctx.read_response(Id::new("set-cat-services")).is_some(), "single Services root row present");

        settings.open_sub(SubPage::System);
        let mut done = ctx.run_ui(
            egui::RawInput { screen_rect: Some(screen), time: Some(0.2), ..Default::default() },
            |root| {
                egui::CentralPanel::default().frame(egui::Frame::NONE).show(root, |ui| {
                    settings.show(ui, frame, &state, &mut out);
                });
            },
        );
        done.textures_delta.clear();
        let texts: Vec<String> = done
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(txt) => Some(txt.galley.text().to_owned()),
                _ => None,
            })
            .collect();
        assert!(texts.iter().any(|t| t.contains("42%")), "System updates row should show live % progress: {texts:?}");
    }
}
