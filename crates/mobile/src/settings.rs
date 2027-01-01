//! Phone settings. Each destination keeps its own scroll position. Connected
//! cards measure the localized content before allocating space for controls.

use std::sync::Arc;

use egui::{Color32, Galley, Id, Rect, Response, Sense, Stroke, Ui, UiBuilder, pos2, vec2};
use nikgob_core::i18n::settings::settings_choices_in;
use nikgob_core::i18n::{
    fmt_clear_cta_in, fmt_limit_in, fmt_saved_in, fmt_storage_disk_in, fmt_to_clear_in, karaoke_in,
    mobile, mobile_in, nav_in, plural, screens_in, search, settings_tabs, settings_tabs_in, storage_in,
    tracks_count_in,
};
use nikgob_core::streaming::{Account, LoginInput, LoginPrompt, Service};
use nikgob_md3e::components::paint::{self, Radii};
use nikgob_md3e::components::{
    BottomSheet, Button, Dialog, IconButton, LoadingIndicator, Menu, MenuItem, Size, Slider, Style,
    Switch, TextField, anim, wavy_progress, wavy_progress_indeterminate,
};
use nikgob_md3e::{Icon, Theme, TypeRole, TypeStyle};
use nikgob_view::{
    AccountView, AlbumDate, Ambient, ApiAccess, ApiActor, ApiTokenView, Command, CoverShape,
    DownloadsTab, LangPref, Locale, LogExportView, MCP_TOKEN_PREFIX, NormalizationMode, PrefPatch,
    Prefs, Route, StemModelPref, StorageCleanup, StorageSummary, StorageView, ThemeMode,
    UpdateStatus, UpdateView, ViewState, actor_label_in, allocate_bar_segments, eq_preset_of,
    eq_presets_in, free_in, is_mcp_token, preset_label_in, size_in,
};

use crate::parts::{self, PageOut};
use crate::PageFrame;

const ROW_H: f32 = 56.0;
const SUB_ROW_H: f32 = 72.0;
const ROW_GAP: f32 = 2.0;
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
    System,
}

impl SubPage {
    fn title(self, loc: Locale) -> &'static str {
        let t = words(loc);
        match self {
            Self::PlayerLook => t("Тема и плеер", "Theme & player"),
            Self::Lyrics => t("Текст песен", "Lyrics"),
            Self::Sound => t("Звук и воспроизведение", "Sound & playback"),
            Self::Library => t("Библиотека и миксы", "Library & mixes"),
            Self::Storage => t("Загрузки и память", "Downloads & storage"),
            Self::Services => t("Сервисы и аккаунты", "Services & accounts"),
            Self::System => t("О приложении", "About"),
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
            "system" | "about" => Some(Self::System),
            _ => None,
        }
    }
}

/// The corners of row `i` of a group of `n`.
pub(crate) fn row_radii(i: usize, n: usize) -> Radii {
    let top = if i == 0 { GROUP_END } else { GROUP_INNER };
    let bottom = if i + 1 >= n { GROUP_END } else { GROUP_INNER };
    Radii([top, top, bottom, bottom])
}

pub(crate) fn words(loc: Locale) -> impl Fn(&'static str, &'static str) -> &'static str {
    move |ru, en| match loc {
        Locale::Ru => ru,
        Locale::En => en,
    }
}

pub(crate) const SPOTIFY_DASHBOARD_URL: &str = "https://developer.spotify.com/dashboard";
pub(crate) const SPOTIFY_REDIRECT_URI: &str = "http://127.0.0.1:8989/login";

pub(crate) fn is_valid_spotify_client_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|c| c.is_ascii_alphanumeric())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PurgeAsk {
    masters: bool,
    convert_tracks: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CopiedTag {
    RedirectUri,
    LoginUrl(Service),
}

struct Pending {
    before: Prefs,
    after: Prefs,
    at: f64,
}

#[derive(Default)]
pub struct Settings {
    sub: Option<SubPage>,
    return_to: Option<SubPage>,
    focus_karaoke: bool,
    pending_storage: Option<(f64, u64)>,
    spotify_client_id: String,
    spotify_edit_id: bool,
    advanced_open: bool,
    copied_at: Option<(f64, CopiedTag)>,
    #[cfg(not(target_os = "android"))]
    soundcloud_token: String,
    purge_ask: Option<PurgeAsk>,
    spotify_setup: bool,
    name_draft: Option<String>,
    log_key_draft: Option<String>,
    log_files: Option<Vec<(String, u64)>>,
    pending: Vec<Pending>,
}

/// Accept the same invitation links, commands and raw tickets as the desktop.
#[cfg(test)]
pub fn ticket_of(pasted: &str) -> Option<String> {
    nikgob_core::mesh_ticket::extract_ticket(pasted)
}

/// Sends `edit` of the prefs as the fields it changed, not the whole copy:
/// the runtime lays them over the prefs as they are when the command
/// arrives, so a change still on its way is not taken back. A no-op edit
/// sends nothing (and writes no prefs file).
pub(crate) fn push_prefs(p: &Prefs, out: &mut Vec<Command>, edit: impl FnOnce(&mut Prefs)) {
    let mut next = p.clone();
    edit(&mut next);
    if next != *p {
        out.push(Command::SetPref(PrefPatch::Edit {
            before: Box::new(p.clone()),
            after: Box::new(next),
        }));
    }
}

impl Settings {
    pub fn has_dialog(&self) -> bool {
        self.purge_ask.is_some() || self.log_files.is_some()
    }

    pub fn close_dialog(&mut self) {
        self.purge_ask = None;
        self.log_files = None;
    }

    pub fn is_subpage(&self) -> bool {
        self.sub.is_some()
    }

    pub fn open_sub(&mut self, page: SubPage) {
        self.return_to = None;
        self.focus_karaoke = false;
        self.sub = Some(page);
    }

    pub fn close_sub(&mut self) -> bool {
        self.log_key_draft = None;
        self.log_files = None;
        self.focus_karaoke = false;
        std::mem::replace(&mut self.sub, self.return_to.take()).is_some()
    }

    pub fn close_all_subs(&mut self) -> bool {
        self.log_key_draft = None;
        self.log_files = None;
        self.focus_karaoke = false;
        self.return_to = None;
        self.sub.take().is_some()
    }

    fn shown_prefs(&mut self, runtime: &Prefs, now: f64) -> Prefs {
        let mut shown = runtime.clone();
        self.pending.retain(|edit| {
            if now - edit.at >= 3.0 {
                return false;
            }
            let mut merged = shown.clone();
            merged.merge_edit(&edit.before, &edit.after);
            let waiting = merged != shown;
            shown = merged;
            waiting
        });
        shown
    }

    // Only commands emitted by this page participate. Acknowledging one field
    // must release it even if a different edit is still in flight.
    fn remember(&mut self, mut before: Prefs, commands: &[Command], at: f64) {
        for cmd in commands {
            if let Command::SetPref(patch) = cmd {
                let mut after = before.clone();
                patch.apply(&mut after);
                if after != before {
                    self.pending.push(Pending {
                        before,
                        after: after.clone(),
                        at,
                    });
                    before = after;
                }
            }
        }
    }

    pub fn show(
        &mut self,
        ui: &mut Ui,
        frame: PageFrame,
        state: &ViewState,
        out: &mut Vec<Command>,
    ) -> PageOut {
        let mut page = PageOut::default();
        let rect = frame.rect;
        let theme = Theme::get(ui.ctx());
        let s = theme.scheme;
        let head = Rect::from_min_size(
            pos2(rect.left(), rect.top() + frame.top),
            vec2(rect.width(), parts::BAR_H),
        );
        let now = anim::now(ui.ctx());
        let p = self.shown_prefs(&state.prefs, now);
        let loc = p.resolved_locale();
        let start = out.len();
        let (x, title) = if let Some(sub) = self.sub {
            let back = Rect::from_min_size(
                pos2(head.left() + 4.0, head.center().y - 24.0),
                vec2(48.0, 48.0),
            );
            if parts::put(
                ui,
                back,
                IconButton::new(Icon::ArrowBack).id_salt("set-sub-back"),
            )
            .clicked()
            {
                page.back = true;
            }
            (head.left() + 56.0, sub.title(loc))
        } else {
            (head.left() + 16.0, nav_in(loc).settings)
        };
        let g = settings_text(
            ui,
            title,
            TypeRole::TitleLarge.emphasized(),
            s.on_surface,
            head.right() - x - 16.0,
        );
        ui.painter()
            .galley(pos2(x, head.center().y - g.size().y * 0.5), g, s.on_surface);

        let body = Rect::from_min_max(pos2(rect.left(), head.bottom()), rect.max);
        let scroll_salt = ("phone-settings-scroll", self.sub);
        let mut bui = ui.new_child(
            UiBuilder::new()
                .max_rect(body)
                .id_salt(("phone-settings", self.sub)),
        );
        bui.set_clip_rect(body.intersect(ui.clip_rect()));
        let drag = !nikgob_md3e::is_horizontal_drag(bui.ctx()) && !nikgob_md3e::is_control_drag(bui.ctx());
        crate::scroll_drag(&bui, scroll_salt, frame.reset, drag).show(&mut bui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            if state.mesh.is_guest() {
                guest_banner(ui, loc);
            }
            match self.sub {
                None => self.root(ui, body, state, &p, out, &mut page),
                Some(SubPage::PlayerLook) => player_look(ui, state, &p, out),
                Some(SubPage::Lyrics) => {
                    if lyrics(ui, state, &p, out) {
                        self.return_to = self.sub.replace(SubPage::Storage);
                        self.focus_karaoke = true;
                    }
                }
                Some(SubPage::Sound) => sound(ui, state, &p, out),
                Some(SubPage::Library) => library(ui, state, &p, out),
                Some(SubPage::Storage) => self.storage(ui, state, &p, out, &mut page),
                Some(SubPage::Services) => self.services(ui, state, &p, out, &mut page),
                Some(SubPage::System) => self.system(ui, state, &p, out, &mut page),
            }
            ui.add_space(24.0 + frame.bottom_pad);
        });
        show_purge_dialog(ui.ctx(), state, &mut self.purge_ask, out);
        self.remember(p, &out[start..], now);
        if let Some(edit) = self.pending.first() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_secs_f64(
                    (edit.at + 3.0 - now).max(0.0),
                ));
        }
        page
    }

    fn root(
        &mut self,
        ui: &mut Ui,
        body: Rect,
        state: &ViewState,
        p: &Prefs,
        out: &mut Vec<Command>,
        page: &mut PageOut,
    ) {
        use SubPage::*;
        let loc = p.resolved_locale();
        let t = words(loc);
        let can_edit = !state.mesh.is_guest();
        let mut destination = |g: &mut Group<'_>, salt: &str, sub: SubPage, summary: String| {
            let title = match sub {
                System => t("О приложении и обновления", "About & updates"),
                _ => sub.title(loc),
            };
            if g.row(Id::new(salt), Row::new(title, &summary, Kind::Category))
                .clicked()
            {
                self.open_sub(sub);
            }
        };
        group(ui, t("Музыка", "Music"), |g| {
            destination(g, "set-cat-services", Services, services_subtitle(state, p));
            destination(
                g,
                "set-cat-sound",
                Sound,
                sound_subtitle(p, state.player.soloist),
            );
            destination(
                g,
                "set-cat-library",
                Library,
                library_subtitle(p, state.network_offline),
            );
        });
        group(ui, t("Сеть", "Network"), |g| {
            if let Some(on) = g.switch(
                "set-root-offline",
                t("Автономный режим", "Offline mode"),
                offline_subtitle(p, state.network_offline),
                p.offline_mode,
                can_edit,
            ) {
                out.push(Command::SetPref(PrefPatch::OfflineMode(on)));
            }
            if let Some(on) = g.switch(
                "set-root-low-bw",
                t("Экономия трафика", "Data saver"),
                saver_subtitle(p, state.network_offline, state.network_metered),
                p.low_bandwidth,
                can_edit,
            ) {
                out.push(Command::SetPref(PrefPatch::LowBandwidth(on)));
            }
        });
        let look = look_subtitle(p, Theme::get(ui.ctx()).dark, cover_colors(ui.ctx(), state));
        group(ui, t("Оформление", "Appearance"), |g| {
            let labels = LangPref::ALL.map(|lang| lang.label_in(loc));
            let selected = LangPref::ALL
                .iter()
                .position(|&l| l == p.language)
                .unwrap_or(0);
            let value = language_value(p.language, loc);
            let picker = Picker::new("set-lang", t("Язык", "Language"), &labels, selected)
                .value(&value)
                .enabled(can_edit);
            if let Some(i) = g.picker_ids(picker, Id::new("set-lang-row"), "set-lang-menu") {
                out.push(Command::SetPref(PrefPatch::Language(LangPref::ALL[i])));
            }
            destination(g, "set-cat-player", PlayerLook, look);
            destination(g, "set-cat-lyrics", Lyrics, lyrics_subtitle(p));
        });
        group(
            ui,
            t("Устройства и данные", "Devices & data"),
            |g| {
                if g.action(
                    "set-cat-mesh",
                    "Mesh",
                    &crate::mesh::mesh_subtitle(state, loc),
                    Kind::Navigate,
                ) {
                    page.nav = Some(Route::Devices);
                }
                let mut summary = storage_subtitle(state, p);
                let width = g.content_width() - 32.0; // Chevron and gap.
                let bitrate_cut = summary.rsplit_once(" · Opus ").and_then(|(usage, _)| {
                    (!fits(g.ui, &summary, TypeRole::BodyMedium.style(), width))
                        .then_some(usage.len())
                });
                if let Some(cutoff) = bitrate_cut {
                    summary.truncate(cutoff);
                }
                destination(g, "set-cat-storage", Storage, summary);
                if state.api.configurable && can_edit {
                    let lan_on = crate::pair::lan_api_exposed(&state.api);
                    let api_sub = if lan_on {
                        if let Some(addr) = &state.api.listening {
                            format!("{} · {addr}", t("Доступен в Wi‑Fi сети", "Available on Wi‑Fi"))
                        } else {
                            t(
                                "Доступен для ТВ и устройств в Wi‑Fi сети",
                                "Available for TVs and devices on Wi‑Fi",
                            )
                            .to_owned()
                        }
                    } else {
                        t(
                            "Для подключения ТВ по коду в домашней сети",
                            "For Quick Connect TV pairing on your home network",
                        )
                        .to_owned()
                    };
                    if let Some(on) = g.switch(
                        "set-lan-api",
                        t("Локальный API в Wi‑Fi", "Local API on Wi‑Fi"),
                        &api_sub,
                        lan_on,
                        true,
                    ) {
                        if on {
                            if state.api.access != ApiAccess::Network
                                && state.api.address.trim().is_empty()
                            {
                                out.push(Command::SetApiAccess(ApiAccess::Network));
                            }
                            if !state.api.enabled {
                                out.push(Command::SetApiEnabled(true));
                            }
                        } else {
                            out.push(Command::SetApiAccess(ApiAccess::Local));
                            let has_mcp = state
                                .api
                                .tokens
                                .iter()
                                .any(|token| !token.revoked && is_mcp_token(&token.name));
                            if !has_mcp && state.api.enabled {
                                out.push(Command::SetApiEnabled(false));
                            }
                        }
                    }
                    if let Some(err) = &state.api.error {
                        g.message("set-lan-api-err", err, true);
                    }
                }
            },
        );
        let mcp_tokens: Vec<&ApiTokenView> = state
            .api
            .tokens
            .iter()
            .filter(|token| is_mcp_token(&token.name))
            .collect();
        if !mcp_tokens.is_empty() {
            let wall_ms = nikgob_md3e::screens::mcp_pair_dialog::wall_ms();
            group(ui, screens_in(loc).mcp_clients, |g| {
                for token in mcp_tokens {
                    g.mcp_client_row(token, loc, wall_ms, can_edit, out);
                }
            });
        }
        group(ui, "", |g| {
            destination(
                g,
                "set-cat-system",
                System,
                update_status(&state.update, loc),
            );
        });
        ui.add_space(24.0);
        nikgob_md3e::screens::brand::made_by(ui, body.x_range());
    }
}

// All ordinary labels wrap. An identifier with no word boundary gets a
// second layout only if the word-wrapped galley exceeds its column.
pub(crate) fn settings_text(
    ui: &Ui,
    value: &str,
    style: TypeStyle,
    color: Color32,
    width: f32,
) -> Arc<Galley> {
    let mut job = egui::text::LayoutJob::single_section(value.to_owned(), style.text_format(color));
    job.wrap.max_width = width.max(1.0);
    job.wrap.max_rows = usize::MAX;
    job.wrap.overflow_character = None;
    job.wrap.break_anywhere = false;
    let galley = nikgob_md3e::typography::layout(ui.painter(), job.clone());
    if galley.size().x > job.wrap.max_width + 0.1 {
        job.wrap.break_anywhere = true;
        return nikgob_md3e::typography::layout(ui.painter(), job);
    }
    galley
}

fn paragraph(ui: &mut Ui, label: &str, style: TypeStyle, color: Color32) {
    let g = settings_text(ui, label, style, color, ui.available_width() - 64.0);
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), g.size().y), Sense::hover());
    ui.painter().galley(r.min + vec2(32.0, 0.0), g, color);
}

fn guest_banner(ui: &mut Ui, loc: Locale) {
    let s = Theme::get(ui.ctx()).scheme;
    let body = words(loc)(
        "Гостевой режим — настройки доступны только для просмотра",
        "Guest mode — settings are read-only",
    );
    ui.add_space(12.0);
    egui::Frame::NONE
        .outer_margin(egui::Margin::symmetric(16, 0))
        .inner_margin(egui::Margin::symmetric(14, 12))
        .corner_radius(16)
        .fill(s.surface_container_high)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let width = (ui.available_width() - 32.0).max(1.0);
            let g = settings_text(ui, body, TypeRole::BodyMedium.style(), s.on_surface_variant, width);
            let height = g.size().y.max(22.0);
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
            let icon_center = pos2(rect.left() + 11.0, rect.center().y);
            Icon::Info
                .widget(true, s.on_surface_variant, 22.0)
                .paint_at(ui, Rect::from_center_size(icon_center, vec2(22.0, 22.0)));
            ui.painter().galley(
                pos2(rect.left() + 32.0, rect.center().y - g.size().y * 0.5),
                g,
                s.on_surface_variant,
            );
        });
}

fn note(ui: &mut Ui, label: &str) {
    ui.add_space(8.0);
    paragraph(
        ui,
        label,
        TypeRole::BodyMedium.style(),
        Theme::get(ui.ctx()).scheme.on_surface_variant,
    );
}

// Defer just the backgrounds until the last visible row is known. A hidden
// row changes neither the joins nor the positions of its neighbours.
pub(crate) struct Group<'a> {
    ui: &'a mut Ui,
    heading: &'a str,
    space: f32,
    cards: Vec<(egui::layers::ShapeIdx, Rect, Color32)>,
}

pub(crate) fn group(ui: &mut Ui, heading: &str, rows: impl FnOnce(&mut Group<'_>)) {
    let space = if ui.min_rect().height() <= 0.0 {
        12.0
    } else {
        20.0
    };
    preference_group(ui, heading, space, rows);
}

fn preference_group(ui: &mut Ui, heading: &str, space: f32, rows: impl FnOnce(&mut Group<'_>)) {
    let old_spacing = ui.spacing().item_spacing.y;
    ui.spacing_mut().item_spacing.y = 0.0;
    let mut g = Group {
        ui,
        heading,
        space,
        cards: Vec::new(),
    };
    rows(&mut g);
    let count = g.cards.len();
    for (i, (idx, rect, color)) in g.cards.into_iter().enumerate() {
        let [nw, ne, se, sw] = row_radii(i, count).0.map(|r| r as u8);
        let corners = egui::CornerRadius { nw, ne, se, sw };
        ui.painter()
            .set(idx, egui::Shape::rect_filled(rect, corners, color));
    }
    ui.spacing_mut().item_spacing.y = old_spacing;
}

#[derive(Clone, Copy)]
enum Kind<'a> {
    Category,
    Navigate,
    Switch,
    Picker(&'a str),
    Disclosure(bool),
    Action,
    Copy,
    External,
    Delete,
    Info,
    Note,
    Error,
    Loading,
}

struct Row<'a> {
    title: &'a str,
    support: &'a str,
    kind: Kind<'a>,
    enabled: bool,
    service: Option<Service>,
    progress: Option<Option<f32>>,
}

impl<'a> Row<'a> {
    fn new(title: &'a str, support: &'a str, kind: Kind<'a>) -> Self {
        Self {
            title,
            support,
            kind,
            enabled: true,
            service: None,
            progress: None,
        }
    }

    fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }
}

struct Header {
    title: Arc<Galley>,
    value: Option<Arc<Galley>>,
    stacked: bool,
    height: f32,
}

impl Header {
    fn new(
        ui: &Ui,
        title: &str,
        style: TypeStyle,
        ink: Color32,
        width: f32,
        value: Option<(&str, Color32)>,
    ) -> Self {
        let title = settings_text(ui, title, style, ink, width);
        let value = value.map(|(v, color)| {
            settings_text(ui, v, TypeRole::LabelLarge.style(), color, width)
        });
        let mut height = title.size().y;
        let mut stacked = false;
        if let Some(v) = &value {
            stacked = title.rows.len() > 1
                || v.rows.len() > 1
                || title.size().x + 12.0 + v.size().x > width;
            height = if stacked {
                height + 2.0 + v.size().y
            } else {
                height.max(v.size().y)
            };
        }
        Self {
            title,
            value,
            stacked,
            height,
        }
    }

    fn paint(self, ui: &Ui, at: egui::Pos2, width: f32) {
        let s = Theme::get(ui.ctx()).scheme;
        if let Some(v) = self.value {
            let offset = if self.stacked {
                vec2(0.0, self.title.size().y + 2.0)
            } else {
                vec2(width - v.size().x, (self.height - v.size().y) * 0.5)
            };
            ui.painter().galley(at + offset, v, s.primary);
        }
        ui.painter().galley(at, self.title, s.on_surface);
    }
}

impl Group<'_> {
    fn content_width(&self) -> f32 {
        (self.ui.available_width() - 64.0).max(1.0)
    }

    fn card_spacing(&mut self) {
        let ui = &mut *self.ui;
        if self.cards.is_empty() {
            ui.add_space(self.space);
            if !self.heading.is_empty() {
                let primary = Theme::get(ui.ctx()).scheme.primary;
                paragraph(
                    ui,
                    self.heading,
                    TypeRole::TitleSmall.emphasized(),
                    primary,
                );
                ui.add_space(8.0);
            }
        } else {
            ui.add_space(ROW_GAP);
        }
    }

    fn card(&mut self, id: Id, height: f32, active: bool) -> Response {
        self.card_spacing();
        let ui = &mut *self.ui;
        let theme = Theme::get(ui.ctx());
        let s = theme.scheme;
        let (slot, _) = ui.allocate_exact_size(
            vec2(ui.available_width(), height.max(ROW_H).ceil()),
            Sense::hover(),
        );
        let rect = slot.shrink2(vec2(16.0, 0.0));
        let response = ui.interact(
            rect,
            id,
            if active {
                Sense::click()
            } else {
                Sense::hover()
            },
        );
        let fill = if active {
            let pressed = if response.is_pointer_button_down_on() {
                0.10
            } else {
                0.0
            };
            let layer = anim::fraction(ui.ctx(), id.with("l"), pressed, theme.motion.fast_effects);
            s.surface_container
                .blend(s.on_surface.gamma_multiply(layer))
        } else {
            s.surface_container
        };
        self.cards
            .push((ui.painter().add(egui::Shape::Noop), rect, fill));
        response
    }

    fn row(&mut self, id: Id, row: Row<'_>) -> Response {
        use Kind::*;
        let s = Theme::get(self.ui.ctx()).scheme;
        let (style, mut ink) = match row.kind {
            Category => (TypeRole::BodyLarge.emphasized(), s.on_surface),
            Switch if row.service.is_some() => (TypeRole::BodyLarge.emphasized(), s.on_surface),
            Action | Copy | External => (TypeRole::LabelLarge.emphasized(), s.primary),
            Delete => (TypeRole::LabelLarge.emphasized(), s.error),
            Error => (TypeRole::BodyMedium.style(), s.error),
            Note => (TypeRole::BodyMedium.style(), s.on_surface_variant),
            _ => (TypeRole::BodyLarge.style(), s.on_surface),
        };
        if !row.enabled {
            ink = s.on_surface_variant;
        }
        let leading = if row.service.is_some() { 36.0 } else { 0.0 };
        let icon = match row.kind {
            Category | Navigate => Some(Icon::ChevronRight),
            Picker(_) | Disclosure(false) => Some(Icon::ExpandMore),
            Disclosure(true) => Some(Icon::ExpandLess),
            Copy => Some(Icon::ContentCopy),
            External => Some(Icon::OpenInNew),
            Delete => Some(Icon::Delete),
            _ => None,
        };
        let trailing = match row.kind {
            Switch => 52.0,
            Loading => 28.0,
            _ if icon.is_some() => 20.0,
            _ => 0.0,
        };
        let width =
            (self.content_width() - leading - trailing - if trailing > 0.0 { 12.0 } else { 0.0 })
                .max(1.0);
        let value = if let Picker(v) = row.kind {
            Some((v, s.primary))
        } else {
            None
        };
        let header = Header::new(self.ui, row.title, style, ink, width, value);
        let sub = (!row.support.is_empty()).then(|| {
            settings_text(
                self.ui,
                row.support,
                TypeRole::BodyMedium.style(),
                s.on_surface_variant,
                width,
            )
        });
        let text_h = header.height + sub.as_ref().map_or(0.0, |g| g.size().y + 2.0);
        let minimum = if sub.is_some() || header.stacked {
            SUB_ROW_H
        } else {
            ROW_H
        };
        let extra = if row.progress.is_some() { 18.0 } else { 0.0 };
        let active = row.enabled && !matches!(row.kind, Info | Note | Error | Loading);
        let resp = self.card(id, minimum.max(text_h + 24.0) + extra, active);
        let ui = &mut *self.ui;
        let r = resp.rect;
        let cy = r.center().y - extra * 0.5;
        let at = pos2(r.left() + 16.0 + leading, cy - text_h * 0.5);
        if let Some(g) = sub {
            ui.painter()
                .galley(at + vec2(0.0, header.height + 2.0), g, s.on_surface_variant);
        }
        header.paint(ui, at, width);
        if let Some(service) = row.service {
            brand(ui, service, pos2(r.left() + 28.0, cy));
        }
        let target = Rect::from_center_size(
            pos2(r.right() - 16.0 - trailing * 0.5, cy),
            vec2(trailing, trailing),
        );
        if let Some(icon) = icon {
            let color = if matches!(row.kind, Copy | External | Delete) {
                ink
            } else {
                s.on_surface_variant
            };
            icon.widget(false, color, trailing).paint_at(ui, target);
        } else if matches!(row.kind, Loading) {
            parts::put(ui, target, LoadingIndicator::new().size(trailing));
        }
        if let Some(progress) = row.progress {
            let track = Rect::from_min_size(
                pos2(r.left() + 16.0, r.bottom() - 22.0),
                vec2(r.width() - 32.0, 10.0),
            );
            let mut child = ui.new_child(
                UiBuilder::new()
                    .max_rect(track)
                    .id_salt(id.with("progress")),
            );
            if let Some(fraction) = progress {
                wavy_progress(&mut child, id, fraction.clamp(0.0, 1.0), track.width());
            } else {
                wavy_progress_indeterminate(&mut child, track.width());
            }
        }
        if active && !matches!(row.kind, Switch) {
            resp.widget_info(|| {
                egui::WidgetInfo::labeled(egui::WidgetType::Button, true, row.title)
            });
        }
        resp
    }

    fn action(&mut self, salt: &str, title: &str, support: &str, kind: Kind<'_>) -> bool {
        self.action_enabled(salt, title, support, kind, true)
    }

    fn action_enabled(
        &mut self,
        salt: &str,
        title: &str,
        support: &str,
        kind: Kind<'_>,
        enabled: bool,
    ) -> bool {
        self.row(Id::new(salt), Row::new(title, support, kind).enabled(enabled))
            .clicked()
            && enabled
    }

    fn message(&mut self, salt: impl egui::AsId, message: &str, error: bool) {
        if !message.is_empty() {
            self.row(
                Id::new(salt),
                Row::new(message, "", if error { Kind::Error } else { Kind::Note }),
            );
        }
    }

    pub(crate) fn switch(
        &mut self,
        salt: impl egui::AsId,
        title: &str,
        support: &str,
        value: bool,
        enabled: bool,
    ) -> Option<bool> {
        self.switch_row(
            Id::new(salt),
            Row::new(title, support, Kind::Switch).enabled(enabled),
            value,
        )
    }

    fn switch_row(&mut self, id: Id, row: Row<'_>, value: bool) -> Option<bool> {
        let enabled = row.enabled;
        let title = row.title;
        let resp = self.row(id, row);
        let r = resp.rect;
        let mut next = value;
        let sw = Rect::from_center_size(pos2(r.right() - 42.0, r.center().y), vec2(52.0, 32.0));
        parts::put(
            self.ui,
            sw,
            Switch::new(&mut next)
                .enabled(enabled)
                .label(title)
                .id_salt(id.with("sw")),
        );
        (enabled && (next != value || resp.clicked())).then_some(!value)
    }

    fn field(
        &mut self,
        salt: &str,
        text: &mut String,
        label: &str,
        password: bool,
    ) -> nikgob_md3e::components::TextFieldOutput {
        let r = self
            .card(Id::new(salt), 80.0, false)
            .rect
            .shrink2(vec2(16.0, 12.0));
        let mut ui = self
            .ui
            .new_child(UiBuilder::new().max_rect(r).id_salt(salt));
        let input = TextField::new(text, label)
            .password(password)
            .width(r.width())
            .id_salt(salt)
            .show(&mut ui);
        if input.response.has_focus()
            && (input.response.gained_focus() || !ui.clip_rect().contains_rect(r))
        {
            self.ui
                .scroll_to_rect(r.expand2(vec2(0.0, 80.0)), Some(egui::Align::Center));
        }
        input
    }

    fn mcp_client_row(
        &mut self,
        token: &ApiTokenView,
        loc: Locale,
        wall_ms: i64,
        can_edit: bool,
        out: &mut Vec<Command>,
    ) {
        let s = Theme::get(self.ui.ctx()).scheme;
        let st = settings_tabs_in(loc);
        let title = mcp_client_display_name(&token.name);
        let support = mcp_token_support(token, loc, wall_ms);
        let (action_label, action_style) = if token.revoked {
            (st.restore, Style::Tonal)
        } else {
            (st.revoke, Style::Outlined)
        };
        let button = Button::new(action_label)
            .style(action_style)
            .size(Size::S)
            .enabled(can_edit)
            .id_salt("action");
        let content_w = self.content_width();
        let btn_w = button.natural_width(self.ui).ceil().min(content_w);
        let btn_h = Size::S.height();
        let leading = 32.0;
        let inline_text_w = content_w - leading - btn_w - 12.0;
        let stacked = inline_text_w < 132.0;
        let text_w = if stacked {
            (content_w - leading).max(1.0)
        } else {
            inline_text_w.max(1.0)
        };
        let title_ink = if token.revoked {
            s.on_surface_variant
        } else {
            s.on_surface
        };
        let sub_ink = if token.revoked {
            s.error
        } else {
            s.on_surface_variant
        };
        let title_g = settings_text(
            self.ui,
            title,
            TypeRole::BodyLarge.emphasized(),
            title_ink,
            text_w,
        );
        let sub_g = settings_text(
            self.ui,
            &support,
            TypeRole::BodyMedium.style(),
            sub_ink,
            text_w,
        );
        let title_h = title_g.size().y;
        let sub_h = sub_g.size().y;
        let text_h = title_h + 2.0 + sub_h;
        let card_h = if stacked {
            12.0 + text_h + 10.0 + btn_h + 12.0
        } else {
            SUB_ROW_H.max(text_h.max(btn_h) + 24.0)
        };
        let card_id = Id::new(("set-mcp-client", token.id.as_str()));
        let r = self.card(card_id, card_h, false).rect;
        let ui = &mut *self.ui;

        let icon = if token.actor == ApiActor::Guest {
            Icon::Person
        } else {
            Icon::AutoAwesome
        };
        let icon_tint = if token.revoked {
            s.on_surface_variant
        } else {
            s.primary
        };
        let text_top = if stacked {
            r.top() + 12.0
        } else {
            r.center().y - text_h * 0.5
        };
        let icon_center = pos2(r.left() + 26.0, text_top + title_h * 0.5);
        icon.widget(false, icon_tint, 20.0)
            .paint_at(ui, Rect::from_center_size(icon_center, vec2(20.0, 20.0)));

        let at = pos2(r.left() + 16.0 + leading, text_top);
        ui.painter().galley(at, title_g, title_ink);
        ui.painter()
            .galley(at + vec2(0.0, title_h + 2.0), sub_g, sub_ink);

        let btn_rect = if stacked {
            Rect::from_min_size(
                pos2(r.right() - 16.0 - btn_w, r.bottom() - 12.0 - btn_h),
                vec2(btn_w, btn_h),
            )
        } else {
            Rect::from_min_size(
                pos2(r.right() - 16.0 - btn_w, r.center().y - btn_h * 0.5),
                vec2(btn_w, btn_h),
            )
        };
        let mut btn_ui = ui.new_child(
            UiBuilder::new()
                .id(Id::new(("set-mcp-actions", token.id.as_str())))
                .max_rect(btn_rect)
                .layout(egui::Layout::centered_and_justified(
                    egui::Direction::LeftToRight,
                )),
        );
        if btn_ui.add(button).clicked() && can_edit {
            if token.revoked {
                out.push(Command::ApiRestoreToken(token.id.clone()));
            } else {
                out.push(Command::ApiRevokeToken(token.id.clone()));
            }
        }
    }
}

fn mcp_client_display_name(raw: &str) -> &str {
    let trimmed = raw.trim();
    let stripped = trimmed
        .get(..MCP_TOKEN_PREFIX.len())
        .filter(|p| p.eq_ignore_ascii_case(MCP_TOKEN_PREFIX))
        .map_or(trimmed, |_| trimmed[MCP_TOKEN_PREFIX.len()..].trim());
    if stripped.is_empty() {
        trimmed
    } else {
        stripped
    }
}

fn mcp_token_scope_label(token: &ApiTokenView, loc: Locale) -> &'static str {
    if token.actor == ApiActor::Guest {
        actor_label_in(ApiActor::Guest, loc)
    } else {
        preset_label_in(token.preset, loc)
    }
}

fn mcp_token_support(token: &ApiTokenView, loc: Locale, wall_ms: i64) -> String {
    let scr = screens_in(loc);
    let scope = mcp_token_scope_label(token, loc);
    if token.revoked {
        format!("{scope} · {}", scr.mcp_revoked)
    } else if let Some(used_ms) = token.last_used_ms {
        format!(
            "{scope} · {}: {}",
            scr.mcp_last_used,
            settings_tabs::ago_in(loc, wall_ms, used_ms)
        )
    } else if token.created_ms > 0 {
        format!(
            "{scope} · {}: {}",
            scr.mcp_created,
            settings_tabs::ago_in(loc, wall_ms, token.created_ms)
        )
    } else {
        scope.to_owned()
    }
}

struct Picker<'a> {
    salt: &'a str,
    title: &'a str,
    support: &'a str,
    options: &'a [&'a str],
    selected: usize,
    value: &'a str,
    enabled: bool,
}

impl<'a> Picker<'a> {
    fn new(salt: &'a str, title: &'a str, options: &'a [&'a str], selected: usize) -> Self {
        Self {
            salt,
            title,
            support: "",
            options,
            selected,
            enabled: true,
            value: options.get(selected).copied().unwrap_or_default(),
        }
    }

    fn value(mut self, value: &'a str) -> Self {
        self.value = value;
        self
    }

    fn support(mut self, support: &'a str) -> Self {
        self.support = support;
        self
    }

    fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }
}

fn fits(ui: &Ui, value: &str, style: TypeStyle, width: f32) -> bool {
    let g = nikgob_md3e::typography::layout(ui.painter(), style.job(value, Color32::PLACEHOLDER));
    g.rows.len() == 1 && g.size().x.ceil() <= width
}

fn segments_fit(ui: &Ui, bar_width: f32, options: &[&str]) -> bool {
    let n = options.len() as f32;
    let width = (bar_width - 2.0 * (n - 1.0)) / n;
    width >= 48.0
        && options.iter().all(|label| {
            fits(
                ui,
                label,
                TypeRole::LabelLarge.emphasized(),
                width - 2.0 * SEG_PAD,
            )
        })
}

impl Group<'_> {
    fn picker(&mut self, picker: Picker<'_>) -> Option<usize> {
        let salt = picker.salt;
        self.picker_ids(picker, Id::new((salt, "row")), (salt, "menu"))
    }

    fn picker_ids(
        &mut self,
        picker: Picker<'_>,
        id: Id,
        menu_salt: impl egui::AsId,
    ) -> Option<usize> {
        let resp = self.row(
            id,
            Row::new(picker.title, picker.support, Kind::Picker(picker.value))
                .enabled(picker.enabled),
        );
        if !picker.enabled {
            return None;
        }
        // Sheet padding, item insets and the selected check with its gap.
        let width = self.ui.ctx().content_rect().width().min(560.0) - 32.0 - 32.0 - 34.0;
        let picked = if picker.options.iter().all(|label| {
            fits(self.ui, label, TypeRole::BodyLarge.emphasized(), width)
                && fits(self.ui, label, TypeRole::BodyLarge.style(), width)
        }) {
            let mut menu = Menu::new(menu_salt).align_right(true);
            for (i, label) in picker.options.iter().enumerate() {
                menu = menu.item(MenuItem::new(*label).selected(i == picker.selected));
            }
            menu.attach(&resp)
        } else {
            wrapped_options(&resp, Id::new(menu_salt), &picker)
        };
        picked.filter(|&i| i != picker.selected && i < picker.options.len())
    }

    fn choice(&mut self, picker: Picker<'_>) -> Option<usize> {
        let salt = picker.salt;
        let id = if salt == "set-theme" {
            Id::new("set-theme-row")
        } else {
            Id::new(salt)
        };
        let width = self.ui.available_width() - 52.0;
        if !segments_fit(self.ui, width, picker.options) {
            return self.picker_ids(picker, id, (salt, "menu"));
        }
        let s = Theme::get(self.ui.ctx()).scheme;
        let title = settings_text(
            self.ui,
            picker.title,
            TypeRole::BodyLarge.style(),
            s.on_surface,
            self.content_width(),
        );
        let sub = (!picker.support.is_empty()).then(|| {
            settings_text(
                self.ui,
                picker.support,
                TypeRole::BodyMedium.style(),
                s.on_surface_variant,
                self.content_width(),
            )
        });
        let h = title.size().y + sub.as_ref().map_or(0.0, |g| g.size().y + 2.0);
        let card = self.card(id, 12.0 + h + 8.0 + 48.0 + 10.0, false).rect;
        let at = card.min + vec2(16.0, 12.0);
        if let Some(g) = sub {
            self.ui.painter().galley(
                at + vec2(0.0, title.size().y + 2.0),
                g,
                s.on_surface_variant,
            );
        }
        self.ui.painter().galley(at, title, s.on_surface);
        let bar = Rect::from_min_size(card.left_bottom() + vec2(10.0, -58.0), vec2(width, 48.0));
        let mut ui = self
            .ui
            .new_child(UiBuilder::new().max_rect(bar).id_salt(id));
        if !picker.enabled {
            ui.disable();
        }
        segmented_bar(&mut ui, salt, bar, picker.options, picker.selected)
            .filter(|_| picker.enabled)
    }
}

fn wrapped_options(resp: &Response, id: Id, picker: &Picker<'_>) -> Option<usize> {
    let ctx = &resp.ctx;
    let mut open = resp.clicked() || ctx.data(|d| d.get_temp::<bool>(id)).unwrap_or(false);
    let mut picked = None;
    BottomSheet::with_id(id)
        .padding(0.0, 16.0)
        .scrollable(true)
        .show(ctx, &mut open, |ui| {
            group(ui, picker.title, |g| {
                for (i, label) in picker.options.iter().enumerate() {
                    let kind = if i == picker.selected {
                        Kind::Action
                    } else {
                        Kind::Navigate
                    };
                    let response = g.row(id.with(i), Row::new(label, "", kind));
                    if response.clicked() {
                        picked = Some(i);
                    }
                }
            });
        });
    ctx.data_mut(|d| d.insert_temp(id, open && picked.is_none()));
    picked
}

/// Default side padding inside a segment.
const SEG_PAD: f32 = 8.0;

/// Equal-width choices with a shared type size. Compact labels keep all
/// three phone storage profiles readable in a 304 dp card.
pub(crate) fn segmented_bar(
    ui: &mut Ui,
    salt: impl std::hash::Hash + std::fmt::Debug,
    rect: Rect,
    options: &[&str],
    selected: usize,
) -> Option<usize> {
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
    let (ts, padding) = if segments_fit(ui, rect.width(), options) {
        (TypeRole::LabelLarge.emphasized(), SEG_PAD)
    } else {
        (TypeRole::LabelMedium.emphasized(), 4.0)
    };
    let mut picked = None;
    for (i, label) in options.iter().enumerate() {
        let sel = i == selected;
        let slice = Rect::from_min_size(
            pos2(rect.left() + i as f32 * (w + gap), rect.top()),
            vec2(w, rect.height()),
        );
        let resp = ui.interact(slice, id.with(i), Sense::click());
        let radii = Radii::sides(
            if i == 0 || sel { full } else { inner_r },
            if i + 1 == n || sel { full } else { inner_r },
        );
        let (bg, fg) = if sel {
            (s.secondary, s.on_secondary)
        } else {
            (s.secondary_container, s.on_secondary_container)
        };
        let bg = anim::color(ui.ctx(), id.with((i, "bg")), bg, theme.motion.fast_effects);
        let fg = anim::color(ui.ctx(), id.with((i, "fg")), fg, theme.motion.fast_effects);
        paint::container(ui.painter(), slice, radii, bg, Stroke::NONE);
        let layer = anim::fraction(
            ui.ctx(),
            id.with((i, "l")),
            if resp.is_pointer_button_down_on() {
                0.10
            } else {
                0.0
            },
            theme.motion.fast_effects,
        );
        paint::state_layer(ui.painter(), slice, radii, fg, layer);
        let g = settings_text(ui, label, ts, fg, w - 2.0 * padding);
        ui.painter().galley(
            pos2(
                slice.center().x - g.size().x * 0.5,
                slice.center().y - g.size().y * 0.5,
            ),
            g,
            fg,
        );
        if resp.clicked() && !sel {
            picked = Some(i);
        }
    }
    picked
}

/// The lyrics scale a released slider commits: 5 % steps (0.8–1.4), or
/// nothing when that is the scale the prefs already have.
fn lyrics_scale_edit(current: f32, raw: f32) -> Option<f32> {
    let snapped = ((raw * 20.0).round() / 20.0).clamp(0.8, 1.4);
    ((snapped - current).abs() > 1e-4).then_some(snapped)
}

pub(crate) const LEAD_MIN: f32 = -0.5;
pub(crate) const LEAD_MAX: f32 = 0.5;

fn snap_lyrics_lead(raw: f32) -> f32 {
    let snapped = ((raw * 20.0).round() / 20.0).clamp(LEAD_MIN, LEAD_MAX);
    if snapped.abs() < 1e-4 { 0.0 } else { snapped }
}

pub(crate) fn step_lyrics_lead(current: f32, delta_steps: i32) -> Option<f32> {
    let steps = (current.clamp(LEAD_MIN, LEAD_MAX) * 20.0).round() as i32;
    let next_steps = (steps + delta_steps).clamp(-10, 10);
    let next = if next_steps == 0 {
        0.0
    } else {
        next_steps as f32 * 0.05
    };
    ((next - current).abs() > 1e-4).then_some(next)
}

pub(crate) fn format_lyrics_lead(v: f32, loc: Locale) -> String {
    let snapped = snap_lyrics_lead(v);
    let sign = if snapped > 0.0 {
        "+"
    } else if snapped < 0.0 {
        "−"
    } else {
        ""
    };
    let number = format!("{sign}{:.2}", snapped.abs());
    match loc {
        Locale::Ru => format!("{} с", number.replace('.', ",")),
        Locale::En => format!("{number} s"),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scale {
    Text,
    Lead,
    Dim,
    Crossfade,
}

impl Scale {
    fn ticks(self) -> std::ops::RangeInclusive<i32> {
        match self {
            Self::Text => 16..=28,
            Self::Lead => -10..=10,
            Self::Dim => 0..=20,
            Self::Crossfade => 0..=12,
        }
    }

    fn value(self, tick: i32) -> f32 {
        if self == Self::Crossfade {
            tick as f32
        } else {
            tick as f32 / 20.0
        }
    }

    fn label(self, v: f32, loc: Locale) -> String {
        match self {
            Self::Lead => format_lyrics_lead(v, loc),
            Self::Text | Self::Dim => format!("{}%", (v * 100.0).round() as i32),
            Self::Crossfade if v <= 0.0 => words(loc)("Выкл.", "Off").to_owned(),
            Self::Crossfade => format!("{v:.0} {}", words(loc)("с", "s")),
        }
    }

    fn snap(self, raw: f32) -> f32 {
        match self {
            Self::Text => lyrics_scale_edit(0.0, raw).unwrap_or(1.0),
            Self::Lead => snap_lyrics_lead(raw),
            Self::Dim => (raw * 20.0).round().clamp(0.0, 20.0) / 20.0,
            Self::Crossfade => raw.round().clamp(0.0, 12.0),
        }
    }
}

struct SliderRow<'a> {
    salt: &'a str,
    title: &'a str,
    support: &'a str,
    scale: Scale,
    value: f32,
    enabled: bool,
}

impl Group<'_> {
    fn slider(&mut self, row: SliderRow<'_>, loc: Locale) -> Option<f32> {
        let SliderRow {
            salt,
            title,
            support,
            scale,
            value,
            enabled,
        } = row;
        let id = Id::new(salt);
        let s = Theme::get(self.ui.ctx()).scheme;
        let value_style = TypeRole::LabelLarge.emphasized();
        let width = self.content_width();
        let reserved = scale
            .ticks()
            .map(|tick| {
                let label = scale.label(scale.value(tick), loc);
                settings_text(self.ui, &label, value_style, s.primary, width)
                    .size()
                    .x
            })
            .fold(0.0, f32::max)
            .ceil()
            + 20.0;
        let title = settings_text(
            self.ui,
            title,
            TypeRole::BodyLarge.style(),
            s.on_surface,
            width,
        );
        let stacked = title.rows.len() > 1 || title.size().x + reserved + 12.0 > width;
        let header_h = title.size().y
            + if stacked {
                value_style.line_height + 8.0
            } else {
                0.0
            };
        let sub = (!support.is_empty()).then(|| {
            settings_text(
                self.ui,
                support,
                TypeRole::BodyMedium.style(),
                s.on_surface_variant,
                width,
            )
        });
        let h = header_h + sub.as_ref().map_or(0.0, |g| 4.0 + g.size().y);
        let card = self.card(id, 12.0 + h + 8.0 + 48.0 + 10.0, false).rect;
        let ui = &mut *self.ui;
        let at = card.min + vec2(16.0, 12.0);
        let cy = at.y
            + if stacked {
                header_h - value_style.line_height * 0.5
            } else {
                title.size().y * 0.5
            };
        ui.painter().galley(at, title, s.on_surface);
        if let Some(g) = sub {
            ui.painter()
                .galley(at + vec2(0.0, header_h + 4.0), g, s.on_surface_variant);
        }
        let mut hit =
            Rect::from_min_size(card.left_bottom() + vec2(16.0, -58.0), vec2(width, 48.0));
        let mut stepped = None;
        if scale == Scale::Lead {
            for (x, glyph, delta, button) in [
                (hit.left() + 24.0, "−", -1, id.with("minus")),
                (hit.right() - 24.0, "+", 1, id.with("plus")),
            ] {
                let target = Rect::from_center_size(pos2(x, hit.center().y), vec2(48.0, 48.0));
                let next = enabled.then(|| step_lyrics_lead(value, delta)).flatten();
                let resp = ui.interact(
                    target,
                    button,
                    if next.is_some() {
                        Sense::click()
                    } else {
                        Sense::hover()
                    },
                );
                let color = if next.is_some() {
                    s.on_secondary_container
                } else {
                    s.on_surface_variant
                };
                let bg = if resp.is_pointer_button_down_on() {
                    s.primary_container
                } else {
                    s.secondary_container
                };
                ui.painter().circle_filled(target.center(), 18.0, bg);
                let g = settings_text(ui, glyph, TypeRole::TitleMedium.emphasized(), color, 36.0);
                ui.painter()
                    .galley(target.center() - g.size() * 0.5, g, color);
                if resp.clicked() {
                    stepped = next;
                }
            }
            hit = hit.shrink2(vec2(56.0, 0.0));
        }
        let lo = scale.value(*scale.ticks().start());
        let hi = scale.value(*scale.ticks().end());
        let fraction = (value - lo) / (hi - lo);
        let mut slider = ui.new_child(
            UiBuilder::new()
                .max_rect(hit.shrink2(vec2(0.0, 2.0)))
                .id_salt((salt, "slider")),
        );
        if !enabled {
            slider.disable();
        }
        let output = Slider::new((salt, "sl"), fraction)
            .in_scroll(true)
            .touch_overhang(if scale == Scale::Lead { 6.0 } else { 12.0 })
            .width(hit.width())
            .smooth(true)
            .show(&mut slider);
        // egui updates the existing widget's interaction rect by ID. Keep the
        // native 44dp handle and extend its single drag target by 2dp per side.
        let sense = if nikgob_md3e::is_touch_mode(ui.ctx()) { Sense::click() } else { Sense::click_and_drag() };
        slider.interact(hit, output.response.id, sense);
        let from_fraction = |f: f32| scale.snap(lo + f * (hi - lo));
        let committed = stepped.or_else(|| output.committed.map(from_fraction));
        let live = output
            .dragging
            .map(from_fraction)
            .or(committed)
            .unwrap_or_else(|| scale.snap(value));
        let active = output.dragging.is_some();
        let fg = if active {
            s.on_primary_container
        } else {
            s.primary
        };
        let g = settings_text(ui, &scale.label(live, loc), value_style, fg, width);
        let x = card.right() - 16.0 - g.size().x - if active { 10.0 } else { 0.0 };
        let at = pos2(x, cy - g.size().y * 0.5);
        if active {
            ui.painter().rect_filled(
                Rect::from_min_size(at, g.size()).expand2(vec2(10.0, 3.0)),
                16.0,
                s.primary_container,
            );
        }
        ui.painter().galley(at, g, fg);
        committed.filter(|v| enabled && (v - value).abs() > 1e-4)
    }
}

const PROVIDERS: [Service; 3] = [Service::Spotify, Service::Youtube, Service::Soundcloud];

fn signing_in(acc: &AccountView) -> bool {
    acc.busy || matches!(acc.account, Account::LoggingIn(_))
}

fn services_subtitle(state: &ViewState, p: &Prefs) -> String {
    let loc = p.resolved_locale();
    let t = words(loc);
    let mut names = Vec::new();
    let mut notes = Vec::new();
    let mut registered = false;
    let mut attention = None;
    for service in PROVIDERS {
        let Some(acc) = state.account(service).filter(|a| a.registered) else {
            continue;
        };
        registered = true;
        let label = service.display_name();
        if signing_in(acc) {
            return format!("{} {label}", t("Вход в", "Signing in to"));
        }
        if matches!(acc.account, Account::Failed(_)) || acc.error.is_some() {
            attention.get_or_insert_with(|| {
                format!("{} · {label}", t("Ошибка входа", "Sign-in failed"))
            });
        }
        if let Account::LoggedIn { audio, .. } = &acc.account {
            names.push(label);
            if !p.service_enabled(service) {
                notes.push(format!("{label} {}", t("выключен", "disabled")));
            } else if service == Service::Spotify {
                if let Some(hm) = &acc.audio_refused_until_hm {
                    notes.push(match loc {
                        Locale::Ru => format!("Звук Spotify до {hm} недоступен"),
                        Locale::En => format!("Spotify audio paused until {hm}"),
                    });
                } else if !audio {
                    notes.push(t("Spotify без звука", "Spotify audio not enabled").to_owned());
                }
            }
        }
    }
    let summary = match names.as_slice() {
        [] if !registered => t("Сервисы недоступны", "Services unavailable").to_owned(),
        [] => t("Нет подключённых аккаунтов", "No accounts connected").to_owned(),
        [name] => match loc {
            Locale::Ru => format!("Подключён {name}"),
            Locale::En => format!("{name} connected"),
        },
        [a, b] => format!("{a} · {b}"),
        _ => t("Подключено 3 аккаунта", "3 accounts connected").to_owned(),
    };
    if let Some(error) = attention {
        return if names.is_empty() {
            error
        } else {
            format!("{error} · {summary}")
        };
    }
    notes.insert(0, summary);
    notes.join(" · ")
}

fn eq_name(p: &Prefs, loc: Locale) -> &'static str {
    eq_preset_of(&p.eq_gains).map_or(words(loc)("Свой", "Custom"), |i| {
        eq_presets_in(loc)[i].0
    })
}

fn sound_subtitle(p: &Prefs, soloist: bool) -> String {
    let loc = p.resolved_locale();
    let t = words(loc);
    let transition = if soloist {
        t("Переходы недоступны", "Transitions unavailable").to_owned()
    } else if !p.gapless {
        t("С паузами", "Gapless off").to_owned()
    } else if p.crossfade_s > 0.0 {
        let seconds = p.crossfade_s.round() as u32;
        match loc {
            Locale::Ru => format!("Кроссфейд {seconds} с"),
            Locale::En => format!("{seconds} s crossfade"),
        }
    } else {
        t("Без пауз", "Gapless").to_owned()
    };
    let norm = match (p.normalization, p.normalization_mode) {
        (false, _) => t("Нормализация выкл.", "Normalization off"),
        (_, NormalizationMode::Auto) => t("Нормализация авто", "Auto normalization"),
        (_, NormalizationMode::Track) => t("По треку", "Track normalization"),
        (_, NormalizationMode::Album) => t("По альбому", "Album normalization"),
    };
    let eq = if p.eq_on {
        format!("EQ · {}", eq_name(p, loc))
    } else {
        t("Эквалайзер выключен", "EQ off").to_owned()
    };
    format!("{transition} · {norm} · {eq}")
}

fn library_subtitle(p: &Prefs, network_offline: bool) -> String {
    let t = words(p.resolved_locale());
    if p.offline_mode || network_offline {
        return t("Без сети · Только скачанное", "Offline · Downloads only").to_owned();
    }
    let library = if p.library_only_downloaded {
        t("Только скачанное", "Downloads only")
    } else {
        t("Вся библиотека", "Full library")
    };
    let mixes = if p.mixes_downloaded_only {
        t("Локальные миксы", "Downloaded-only mixes")
    } else {
        t("Все миксы", "All mixes")
    };
    format!("{library} · {mixes}")
}

fn offline_subtitle(p: &Prefs, network_offline: bool) -> &'static str {
    let t = words(p.resolved_locale());
    if p.offline_mode {
        t(
            "Только музыка на устройстве",
            "Play music stored on this device",
        )
    } else if network_offline {
        t("Сейчас нет подключения", "No network connection")
    } else {
        t(
            "Доступны поиск и стриминг",
            "Search and streaming available",
        )
    }
}

fn saver_subtitle(p: &Prefs, network_offline: bool, metered: bool) -> &'static str {
    let t = words(p.resolved_locale());
    if p.offline_mode || network_offline {
        t(
            "Настройка применится после подключения",
            "Applies when you're back online",
        )
    } else if p.low_bandwidth {
        t(
            "Фоновая загрузка и синхронизация приостановлены",
            "Background transfers and sync paused",
        )
    } else if metered {
        t(
            "Ограничено тарифной сетью",
            "Limited on this metered network",
        )
    } else {
        t("Фоновая работа разрешена", "Background activity allowed")
    }
}

fn language_value(lang: LangPref, loc: Locale) -> String {
    let label = lang.label_in(loc);
    if lang == LangPref::Auto {
        format!("{label} · {}", words(loc)("Русский", "English"))
    } else {
        label.to_owned()
    }
}

fn cover_colors(ctx: &egui::Context, state: &ViewState) -> bool {
    state
        .player
        .current
        .as_ref()
        .and_then(|track| track.cover.as_ref())
        .and_then(|cover| {
            cover.seed.or_else(|| {
                cover
                    .web_url()
                    .and_then(|url| nikgob_md3e::covers::web_seed(ctx, url))
            })
        })
        .is_some()
}

fn look_subtitle(p: &Prefs, dark: bool, cover: bool) -> String {
    let loc = p.resolved_locale();
    let t = words(loc);
    let theme = match p.theme {
        ThemeMode::Dark => t("Тёмная", "Dark"),
        ThemeMode::Light => t("Светлая", "Light"),
        ThemeMode::System if dark => t("Системная, тёмная", "System, dark"),
        ThemeMode::System => t("Системная, светлая", "System, light"),
    };
    let scheme = settings_choices_in(loc).scheme[p.scheme_variant.min(6) as usize].label;
    let mut fragments = vec![theme, scheme];
    if p.scheme_variant != 5 {
        fragments.push(if cover {
            t("Цвета обложки", "Cover colors")
        } else {
            t("Базовый цвет", "Default color")
        });
    }
    fragments.join(" · ")
}

pub(crate) fn lyrics_indices(p: &Prefs) -> (usize, usize) {
    match p.lyrics_style {
        3 => (2, 2),
        style => (
            if style <= 2 { style as usize } else { 0 },
            match p.lyrics_unit {
                0 => 0,
                2 => 2,
                _ => 1,
            },
        ),
    }
}

fn lyrics_styles(loc: Locale) -> [&'static str; 3] {
    match loc {
        Locale::Ru => ["Караоке", "Фокус", "Волна"],
        Locale::En => ["Karaoke", "Focus", "Wave"],
    }
}

fn lyrics_subtitle(p: &Prefs) -> String {
    let loc = p.resolved_locale();
    let t = words(loc);
    let (style, unit) = lyrics_indices(p);
    let step = match (style, unit) {
        (1, 0) => t("Целые строки", "Whole lines"),
        (_, 0) => t("По буквам", "Letters"),
        (_, 2) => t("По словам", "Words"),
        _ => t("По слогам", "Syllables"),
    };
    format!(
        "{} · {step} · {:.0}%",
        lyrics_styles(loc)[style],
        p.lyrics_scale.clamp(0.8, 1.4) * 100.0
    )
}

fn storage_subtitle(state: &ViewState, p: &Prefs) -> String {
    let loc = p.resolved_locale();
    let st = storage_in(loc);
    let summary = StorageSummary::compute(state, false);
    if state.downloads.storage.cleaning_lossless {
        return st.sub_replacing_flac.to_owned();
    }
    if summary.cleaning {
        return st.clearing_cache.to_owned();
    }
    if !summary.known {
        return st.calculating.to_owned();
    }

    let total = size_in(loc, summary.total_bytes);
    let bitrate = mobile::fmt_kbps_in(loc, p.opus_bitrate);
    if summary.total_reclaimable_bytes > 0 {
        let clear = fmt_to_clear_in(loc, &size_in(loc, summary.total_reclaimable_bytes));
        format!("{total} · {clear} · Opus {bitrate}")
    } else {
        format!("{total} · Opus {bitrate}")
    }
}

fn update_status(update: &UpdateView, loc: Locale) -> String {
    let t = words(loc);
    let current = &update.current_version;
    let status = match &update.status {
        UpdateStatus::Idle => t("Проверить обновления", "Check for updates"),
        UpdateStatus::Checking => t("Проверяем обновления", "Checking for updates"),
        UpdateStatus::UpToDate => t("Обновлений нет", "Up to date"),
        UpdateStatus::Available(offer) => {
            return match loc {
                Locale::Ru => format!("v{current} · Доступна v{}", offer.version),
                Locale::En => format!("v{current} · v{} available", offer.version),
            };
        }
        UpdateStatus::Downloading {
            version, received, ..
        } => {
            let progress = update
                .status
                .download_percent()
                .map_or_else(|| size_in(loc, *received), |n| format!("{n}%"));
            return format!("{} v{version} · {progress}", t("Загрузка", "Downloading"));
        }
        UpdateStatus::ReadyToInstall { version, .. } => {
            return format!("v{version} {}", t("готова к установке", "ready to install"));
        }
        UpdateStatus::Error(_) => t("Ошибка обновления", "Update failed"),
    };
    format!("v{current} · {status}")
}

fn player_look(ui: &mut Ui, state: &ViewState, p: &Prefs, out: &mut Vec<Command>) {
    let loc = p.resolved_locale();
    let t = words(loc);
    let can_edit = !state.mesh.is_guest();
    let motion = p.reduced_motion || Theme::get(ui.ctx()).reduced_motion;
    let original = p.cover_shape == CoverShape::Original;
    let shape_hint = t("Выбери фигурную обложку", "Choose a shaped cover");
    let motion_hint = if motion {
        t(
            "Отключено при уменьшении анимаций",
            "Unavailable with reduced motion",
        )
    } else {
        ""
    };
    let palette_hint = if cover_colors(ui.ctx(), state) {
        t(
            "Цвета берутся из обложки текущего трека",
            "Colors come from the current track's cover",
        )
    } else {
        t(
            "Сейчас используется базовый цвет",
            "Using the default color",
        )
    };
    group(ui, t("Цвета", "Colors"), |g| {
        let themes = [ThemeMode::System, ThemeMode::Dark, ThemeMode::Light];
        let labels = [
            t("Системная", "System"),
            t("Тёмная", "Dark"),
            t("Светлая", "Light"),
        ];
        let selected = themes.iter().position(|&mode| mode == p.theme).unwrap_or(0);
        if let Some(i) = g.choice(
            Picker::new("set-theme", t("Тема", "Theme"), &labels, selected).enabled(can_edit),
        ) {
            push_prefs(p, out, |n| n.theme = themes[i]);
        }
        let schemes = settings_choices_in(loc).scheme.map(|choice| choice.label);
        if let Some(i) = g.picker(
            Picker::new(
                "set-scheme",
                t("Палитра", "Color palette"),
                &schemes,
                p.scheme_variant.min(6) as usize,
            )
            .support(palette_hint)
            .enabled(can_edit),
        ) {
            push_prefs(p, out, |n| n.scheme_variant = i as u8);
        }
        let contrast = [
            t("Обычный", "Standard"),
            t("Средний", "Medium"),
            t("Высокий", "High"),
        ];
        if let Some(i) = g.choice(
            Picker::new(
                "set-contrast",
                t("Контраст", "Contrast"),
                &contrast,
                p.contrast.min(2) as usize,
            )
            .enabled(can_edit),
        ) {
            push_prefs(p, out, |n| n.contrast = i as u8);
        }
    });
    group(ui, t("Интерфейс", "Interface"), |g| {
        let places = [t("Внизу", "Bottom bar"), t("Сверху", "Top search")];
        if let Some(i) = g.choice(
            Picker::new(
                "set-search-place",
                t("Поиск", "Search"),
                &places,
                usize::from(!p.mobile_search_in_bar),
            )
            .enabled(can_edit),
        ) {
            out.push(Command::SetPref(PrefPatch::MobileSearchInBar(i == 0)));
        }
        let hint = if motion && !p.reduced_motion {
            t(
                "Ограничено настройками устройства",
                "Reduced by device settings",
            )
        } else {
            t(
                "Уменьшить движение обложки и фона",
                "Reduce cover and background animation",
            )
        };
        if let Some(on) = g.switch(
            "set-sys-reduced-motion",
            t("Меньше анимаций", "Reduce motion"),
            hint,
            p.reduced_motion,
            can_edit,
        ) {
            push_prefs(p, out, |n| n.reduced_motion = on);
        }
    });
    group(ui, t("Обложка", "Cover art"), |g| {
        if let Some(on) = g.switch(
            "set-cover-gestures",
            t("Двойное касание", "Double tap"),
            t(
                "Слева и справа — перемотка на 10 с. В центре — лайк.",
                "Tap the sides to seek 10 seconds. Tap the center to like.",
            ),
            p.mobile_cover_gestures,
            can_edit,
        ) {
            out.push(Command::SetPref(PrefPatch::MobileCoverGestures(on)));
        }
        let shapes = CoverShape::ALL.map(|shape| shape.label_in(loc));
        let selected = CoverShape::ALL
            .iter()
            .position(|&shape| shape == p.cover_shape)
            .unwrap_or(0);
        if let Some(i) = g.picker(
            Picker::new(
                "set-cover-shape",
                t("Форма обложки", "Cover shape"),
                &shapes,
                selected,
            )
            .enabled(can_edit),
        ) {
            push_prefs(p, out, |n| n.cover_shape = CoverShape::ALL[i]);
        }
        if let Some(on) = g.switch(
            "set-cover-spin",
            t("Вращение", "Rotate cover"),
            if original { shape_hint } else { motion_hint },
            p.cover_spin,
            can_edit && !original && !motion,
        ) {
            push_prefs(p, out, |n| n.cover_spin = on);
        }
        if let Some(on) = g.switch(
            "set-cover-pulse",
            t("Пульсация в такт", "Pulse to the beat"),
            motion_hint,
            p.cover_pulse,
            can_edit && !motion,
        ) {
            push_prefs(p, out, |n| n.cover_pulse = on);
        }
        if let Some(on) = g.switch(
            "set-cover-pause-morph",
            t("Квадрат на паузе", "Square when paused"),
            if original { shape_hint } else { "" },
            p.cover_pause_morph,
            can_edit && !original,
        ) {
            push_prefs(p, out, |n| n.cover_pause_morph = on);
        }
    });
    group(ui, t("Экран плеера", "Player display"), |g| {
        let modes = [Ambient::Off, Ambient::Glow, Ambient::Reactive];
        let labels = [
            t("Выкл.", "Off"),
            t("Свечение", "Glow"),
            t("В такт", "Reactive"),
        ];
        let selected = modes
            .iter()
            .position(|&mode| mode == p.ambient)
            .unwrap_or(0);
        if let Some(i) = g.choice(
            Picker::new(
                "set-ambient",
                t("Фон обложки", "Cover background"),
                &labels,
                selected,
            )
            .enabled(can_edit && !motion)
            .support(motion_hint),
        ) {
            push_prefs(p, out, |n| n.ambient = modes[i]);
        }
        if let Some(on) = g.switch(
            "set-progress-wave",
            t("Волна на шкале", "Wavy progress bar"),
            motion_hint,
            p.progress_wave,
            can_edit && !motion,
        ) {
            push_prefs(p, out, |n| n.progress_wave = on);
        }
        if let Some(on) = g.switch(
            "set-show-bitrate",
            t("Показывать битрейт", "Show bitrate"),
            t(
                "В плеере и сведениях об альбоме",
                "In the player and album details",
            ),
            p.show_bitrate,
            can_edit,
        ) {
            push_prefs(p, out, |n| n.show_bitrate = on);
        }
    });
}

/// Returns whether the user followed the link to the karaoke cache.
fn lyrics(ui: &mut Ui, state: &ViewState, p: &Prefs, out: &mut Vec<Command>) -> bool {
    let loc = p.resolved_locale();
    let t = words(loc);
    let can_edit = !state.mesh.is_guest();
    let (style, unit) = lyrics_indices(p);
    group(ui, t("Подсветка", "Highlighting"), |g| {
        if let Some(i) = g.choice(
            Picker::new(
                "set-lyrics-style",
                t("Стиль", "Style"),
                &lyrics_styles(loc),
                style,
            )
            .enabled(can_edit),
        ) {
            out.push(Command::SetPref(PrefPatch::LyricsStyle(i as u8)));
        }
        let units = [
            t("Буквы", "Letters"),
            t("Слоги", "Syllables"),
            t("Слова", "Words"),
        ];
        if let Some(i) = g.choice(
            Picker::new(
                "set-lyrics-unit",
                t("Шаг подсветки", "Highlight unit"),
                &units,
                unit,
            )
            .enabled(can_edit),
        ) {
            if p.lyrics_style == 3 {
                out.push(Command::SetPref(PrefPatch::LyricsStyle(2)));
            }
            if p.lyrics_unit != i as u8 {
                out.push(Command::SetPref(PrefPatch::LyricsUnit(i as u8)));
            }
        }
        let hint = if (style, unit) == (1, 0) {
            t(
                "В режиме «Фокус» с шагом по буквам уже подсвечивается вся строка",
                "Focus with letters already highlights whole lines",
            )
        } else {
            t(
                "Если нет времени для отдельных слов",
                "When word timing is unavailable",
            )
        };
        if let Some(on) = g.switch(
            "set-lyrics-wave-syl",
            t("Подсветка целой строки", "Highlight the whole line"),
            hint,
            p.wave_syllables_only,
            can_edit,
        ) {
            out.push(Command::SetPref(PrefPatch::WaveSyllablesOnly(on)));
        }
    });
    group(
        ui,
        t("Размер и положение", "Size & position"),
        |g| {
            if let Some(scale) = g.slider(
                SliderRow {
                    salt: "set-lyrics-scale",
                    title: t("Размер текста", "Text size"),
                    support: "",
                    scale: Scale::Text,
                    value: p.lyrics_scale,
                    enabled: can_edit,
                },
                loc,
            ) {
                push_prefs(p, out, |n| n.lyrics_scale = scale);
            }
            if let Some(lead) = g.slider(
                SliderRow {
                    salt: "set-lyrics-lead",
                    title: t("Синхронизация", "Timing offset"),
                    support: t(
                        "Плюс — подсветить раньше, минус — позже",
                        "Positive values highlight earlier. Negative values highlight later.",
                    ),
                    scale: Scale::Lead,
                    value: p.lyrics_lead,
                    enabled: can_edit,
                },
                loc,
            ) {
                out.push(Command::SetPref(PrefPatch::LyricsLead(lead)));
            }
            if let Some(on) = g.switch(
                "set-lyrics-center",
                t("Текст по центру", "Center lyrics"),
                "",
                p.lyrics_align_center,
                can_edit,
            ) {
                out.push(Command::SetPref(PrefPatch::LyricsAlignCenter(on)));
            }
        },
    );
    group(ui, t("Эффекты", "Effects"), |g| {
        if let Some(dim) = g.slider(
            SliderRow {
                salt: "set-lyrics-dim",
                title: t("Затемнение других строк", "Dim other lines"),
                support: t(
                    "0% — одинаковая яркость строк",
                    "0% keeps all lines equally bright",
                ),
                scale: Scale::Dim,
                value: p.lyrics_dim,
                enabled: can_edit,
            },
            loc,
        ) {
            push_prefs(p, out, |n| n.lyrics_dim = dim);
        }
        if let Some(on) = g.switch(
            "set-lyrics-soft",
            t("Мягкие края", "Soft edges"),
            "",
            p.lyrics_soft_edges,
            can_edit,
        ) {
            push_prefs(p, out, |n| n.lyrics_soft_edges = on);
        }
        if let Some(on) = g.switch(
            "set-lyrics-glow",
            t("Свечение текста", "Text glow"),
            "",
            p.lyrics_glow,
            can_edit,
        ) {
            push_prefs(p, out, |n| n.lyrics_glow = on);
        }
        if let Some(on) = g.switch(
            "set-lyrics-cascade",
            t("Плавный каскад", "Cascading scroll"),
            "",
            p.lyrics_cascade,
            can_edit,
        ) {
            push_prefs(p, out, |n| n.lyrics_cascade = on);
        }
    });
    group(ui, t("Источники", "Sources"), |g| {
        let hint = if p.offline_mode || state.network_offline {
            t(
                "Для новых текстов нужно подключение к интернету",
                "New lyrics require an internet connection",
            )
        } else {
            t(
                "Получать тексты и субтитры из YouTube и Spotify",
                "Get lyrics and captions from YouTube and Spotify",
            )
        };
        if let Some(on) = g.switch(
            "set-lyrics-from-streams",
            t("Тексты из сервисов", "Lyrics from services"),
            hint,
            p.lyrics_from_streams,
            can_edit,
        ) {
            out.push(Command::SetPref(PrefPatch::LyricsFromStreams(on)));
        }
    });
    let k = karaoke_in(loc);
    let mut open_storage = false;
    group(ui, k.title, |g| {
        let peer = state
            .karaoke
            .peer_name
            .as_deref()
            .map(|name| format!("{} · {name}", k.peer_connected))
            .unwrap_or_else(|| k.peer_disconnected.to_owned());
        g.row(Id::new("set-karaoke-peer"), Row::new(k.peer_processor, &peer, Kind::Info));

        let models = [k.model_auto, k.model_roformer, k.model_kim];
        let selected = match p.karaoke_model {
            StemModelPref::Auto => 0,
            StemModelPref::RoFormerOnly => 1,
            StemModelPref::KimOnly => 2,
        };
        if let Some(i) = g.choice(
            Picker::new("set-karaoke-model", k.model_label, &models, selected).enabled(can_edit),
        ) {
            out.push(Command::SetPref(PrefPatch::KaraokeModel(match i {
                1 => StemModelPref::RoFormerOnly,
                2 => StemModelPref::KimOnly,
                _ => StemModelPref::Auto,
            })));
        }

        let summary = StorageSummary::compute(state, false);
        open_storage = g.action(
            "set-lyrics-karaoke-storage",
            storage_in(loc).cat_karaoke,
            &karaoke_cache_subtitle(state, p, &summary, true),
            Kind::Navigate,
        );
        g.row(Id::new("set-karaoke-note"), Row::new(k.mesh_note, "", Kind::Note));
    });
    open_storage
}

fn karaoke_cache_subtitle(
    state: &ViewState,
    p: &Prefs,
    summary: &StorageSummary,
    include_size: bool,
) -> String {
    let loc = p.resolved_locale();
    let st = storage_in(loc);
    if p.karaoke_cache_mb == nikgob_view::KARAOKE_CACHE_MB_OFF && include_size {
        let note = karaoke_in(loc).cache_off_note;
        return if summary.karaoke_bytes > 0 {
            format!("{} · {}", note, size_in(loc, summary.karaoke_bytes))
        } else {
            note.to_owned()
        };
    }
    if summary.karaoke_bytes == 0 {
        return if p.karaoke_cache_mb == nikgob_view::KARAOKE_CACHE_MB_OFF {
            st.caching_off.to_owned()
        } else {
            st.empty.to_owned()
        };
    }
    let mut parts = vec![tracks_count_in(loc, u64::from(state.karaoke.cache_entries))];
    if include_size {
        parts.push(size_in(loc, summary.karaoke_bytes));
    }
    if summary.karaoke_reclaimable_bytes == 0 {
        parts.push(st.all_saved.to_owned());
    } else if summary.karaoke_saved_bytes > 0 {
        parts.push(fmt_saved_in(loc, &size_in(loc, summary.karaoke_saved_bytes)));
    }
    parts.join(" · ")
}

fn karaoke_cache_options_in(loc: Locale, current_mb: u32) -> Vec<(u32, String)> {
    let k = karaoke_in(loc);
    let mut sizes = vec![
        nikgob_view::KARAOKE_CACHE_MB_OFF,
        256,
        512,
        1024,
        2048,
        4096,
        nikgob_view::KARAOKE_CACHE_MB_UNLIMITED,
    ];
    let clamped = nikgob_view::clamp_karaoke_cache_mb(current_mb);
    if !sizes.contains(&clamped) {
        sizes.push(clamped);
        sizes.sort_unstable();
    }
    sizes
        .into_iter()
        .map(|mb| {
            let label = if mb == nikgob_view::KARAOKE_CACHE_MB_OFF {
                k.cache_off.to_owned()
            } else if mb == nikgob_view::KARAOKE_CACHE_MB_UNLIMITED {
                k.cache_unlimited.to_owned()
            } else {
                nikgob_view::size_in(loc, u64::from(mb) << 20)
            };
            (mb, label)
        })
        .collect()
}

fn sound(ui: &mut Ui, state: &ViewState, p: &Prefs, out: &mut Vec<Command>) {
    let loc = p.resolved_locale();
    let t = words(loc);
    let can_edit = !state.mesh.is_guest();
    let soloist = state.player.soloist;
    let blocked = t(
        "Переходы недоступны при воспроизведении через Spotify Soloist",
        "Transitions are unavailable with Spotify Soloist",
    );
    group(ui, t("Переходы", "Transitions"), |g| {
        let hint = if soloist {
            blocked
        } else if p.low_bandwidth || state.network_metered {
            t(
                "Из-за ограничений трафика заранее готовятся только скачанные треки",
                "Data restrictions limit preloading to downloaded tracks",
            )
        } else {
            t(
                "Заранее подготавливать следующий трек",
                "Prepare the next track ahead of time",
            )
        };
        if let Some(on) = g.switch(
            "set-gapless",
            t("Без пауз между треками", "Gapless playback"),
            hint,
            p.gapless,
            can_edit && !soloist,
        ) {
            push_prefs(p, out, |n| n.gapless = on);
        }
        let hint = if soloist {
            blocked
        } else if !p.gapless {
            t(
                "Включи воспроизведение без пауз",
                "Enable gapless playback first",
            )
        } else {
            t(
                "Плавно смешивать конец и начало треков",
                "Blend the end of one track into the next",
            )
        };
        if let Some(seconds) = g.slider(
            SliderRow {
                salt: "set-crossfade",
                title: t("Кроссфейд", "Crossfade"),
                support: hint,
                scale: Scale::Crossfade,
                value: p.crossfade_s,
                enabled: can_edit && p.gapless && !soloist,
            },
            loc,
        ) {
            push_prefs(p, out, |n| n.crossfade_s = seconds);
        }
        if let Some(on) = g.switch(
            "set-autoplay",
            t("Автовоспроизведение", "Autoplay"),
            t(
                "Добавлять похожие треки в конец очереди",
                "Add similar tracks when the queue ends",
            ),
            p.autoplay,
            can_edit,
        ) {
            out.push(Command::SetPref(PrefPatch::Autoplay(on)));
        }
    });
    group(ui, t("Громкость", "Loudness"), |g| {
        if let Some(on) = g.switch(
            "set-norm",
            t("Выравнивание громкости", "Normalize volume"),
            "",
            p.normalization,
            can_edit,
        ) {
            push_prefs(p, out, |n| n.normalization = on);
        }
        let modes = [
            t("Авто", "Auto"),
            t("По треку", "Track"),
            t("По альбому", "Album"),
        ];
        let selected = NormalizationMode::ALL
            .iter()
            .position(|&mode| mode == p.normalization_mode)
            .unwrap_or(0);
        let hint = match p.normalization_mode {
            _ if !p.normalization => t(
                "Выравнивание громкости выключено",
                "Volume normalization is off",
            ),
            NormalizationMode::Auto => t(
                "Для альбомов по порядку — по альбому, иначе по треку",
                "Album gain for albums played in order, track gain otherwise",
            ),
            NormalizationMode::Track => t(
                "Выравнивать каждый трек отдельно",
                "Normalize each track individually",
            ),
            NormalizationMode::Album => t(
                "Сохранять разницу громкости внутри альбома",
                "Preserve loudness differences within an album",
            ),
        };
        if let Some(i) = g.choice(
            Picker::new("set-norm-mode", t("Режим", "Mode"), &modes, selected)
                .support(hint)
                .enabled(can_edit && p.normalization),
        ) {
            push_prefs(p, out, |n| n.normalization_mode = NormalizationMode::ALL[i]);
        }
    });
    group(ui, t("Эквалайзер", "Equalizer"), |g| {
        if let Some(on) = g.switch(
            "set-eq-on",
            t("Использовать эквалайзер", "Enable equalizer"),
            "",
            p.eq_on,
            can_edit,
        ) {
            push_prefs(p, out, |n| n.eq_on = on);
        }
        let presets = eq_presets_in(loc);
        let names = presets.map(|(name, _)| name);
        let selected = eq_preset_of(&p.eq_gains).unwrap_or(names.len());
        let hint = if p.eq_on {
            ""
        } else {
            t("Эквалайзер выключен", "Equalizer is off")
        };
        let picker = Picker::new(
            "set-eq-preset",
            t("Профиль звука", "Sound preset"),
            &names,
            selected,
        )
        .value(eq_name(p, loc))
        .support(hint)
        .enabled(can_edit && p.eq_on);
        if let Some(i) = g.picker(picker) {
            push_prefs(p, out, |n| n.eq_gains = presets[i].1);
        }
    });
    note(
        ui,
        t(
            "Точная настройка — в меню плеера «Эквалайзер и звук».",
            "Fine-tune it in the player's Equalizer & sound menu.",
        ),
    );
    group(ui, t("Скорость", "Speed"), |g| {
        if let Some(on) = g.switch(
            "set-speed-on",
            t("Скорость для треков", "Per-track speed"),
            t(
                "Менять скорость через меню трека",
                "Change playback speed from the track menu",
            ),
            p.speed_enabled,
            can_edit,
        ) {
            push_prefs(p, out, |n| n.speed_enabled = on);
        }
        let hint = if p.speed_enabled {
            t(
                "Сохранять естественное звучание голоса при изменении скорости",
                "Keep voices sounding natural at different speeds",
            )
        } else {
            t(
                "Включи настройку скорости для треков",
                "Enable per-track speed first",
            )
        };
        if let Some(on) = g.switch(
            "set-keep-timbre",
            t("Сохранять тембр голоса", "Preserve vocal timbre"),
            hint,
            p.keep_timbre,
            can_edit && p.speed_enabled,
        ) {
            push_prefs(p, out, |n| n.keep_timbre = on);
        }
    });
}

fn library(ui: &mut Ui, state: &ViewState, p: &Prefs, out: &mut Vec<Command>) {
    let loc = p.resolved_locale();
    let t = words(loc);
    let can_edit = !state.mesh.is_guest();
    let offline = p.offline_mode || state.network_offline;
    group(ui, t("Содержимое", "Library content"), |g| {
        if offline {
            g.message(
                "set-library-offline",
                t(
                    "Сейчас библиотека и миксы используют только скачанное.",
                    "Library and mixes currently use downloaded tracks only.",
                ),
                false,
            );
        }
        if let Some(on) = g.switch(
            "set-lib-dl",
            t("Только скачанные треки", "Downloaded tracks only"),
            t(
                "Скрывать в библиотеке треки без файла на устройстве",
                "Hide library tracks that aren't stored on this device",
            ),
            p.library_only_downloaded,
            can_edit,
        ) {
            push_prefs(p, out, |n| n.library_only_downloaded = on);
        }
        let dates = [AlbumDate::Year, AlbumDate::MonthYear, AlbumDate::Full];
        let labels = [
            t("Год", "Year"),
            t("Месяц и год", "Month and year"),
            t("Полная дата", "Full date"),
        ];
        let selected = dates
            .iter()
            .position(|&date| date == p.album_date)
            .unwrap_or(0);
        if let Some(i) = g.picker(
            Picker::new("set-album-date", t("Дата альбома", "Album date"), &labels, selected)
                .enabled(can_edit),
        ) {
            out.push(Command::SetPref(PrefPatch::AlbumDate(dates[i])));
        }
    });
    group(ui, t("Рекомендации", "Recommendations"), |g| {
        if let Some(on) = g.switch(
            "set-mixes-dl",
            t("Миксы без стриминга", "Downloaded-only mixes"),
            t(
                "Брать для миксов и радио только скачанные треки",
                "Use downloaded tracks for mixes and radio",
            ),
            p.mixes_downloaded_only,
            can_edit,
        ) {
            push_prefs(p, out, |n| n.mixes_downloaded_only = on);
        }
    });
    group(ui, t("Лайки", "Likes"), |g| {
        let hint = if offline {
            t(
                "Для загрузки нужно подключение к интернету",
                "Downloads require an internet connection",
            )
        } else if !p.youtube_enabled
            || !state
                .account(Service::Youtube)
                .is_some_and(|a| a.registered && a.usable)
        {
            t(
                "Для загрузки нужен доступ к YouTube",
                "Downloads require YouTube access",
            )
        } else {
            t(
                "Сохранять понравившуюся музыку через YouTube",
                "Save liked music through YouTube",
            )
        };
        if let Some(on) = g.switch(
            "set-like-dl",
            t("Скачивать при лайке", "Download on like"),
            hint,
            p.like_downloads,
            can_edit,
        ) {
            push_prefs(p, out, |n| n.like_downloads = on);
        }
        let hint = if PROVIDERS.iter().any(|&service| {
            state
                .account(service)
                .is_some_and(|a| matches!(a.account, Account::LoggedIn { .. }))
        }) {
            t(
                "Отправлять лайки и их отмену в подключённые сервисы",
                "Send likes and unlikes to connected services",
            )
        } else {
            t(
                "Сначала подключи аккаунт сервиса",
                "Connect a service account to sync likes",
            )
        };
        if let Some(on) = g.switch(
            "set-push-likes",
            t("Лайки в сервисах", "Sync likes with services"),
            hint,
            p.push_likes,
            can_edit,
        ) {
            push_prefs(p, out, |n| n.push_likes = on);
        }
    });
}

fn brand(ui: &Ui, service: Service, center: egui::Pos2) {
    let source = match service {
        Service::Spotify => egui::include_image!("../../../assets/logos/spotify.svg"),
        Service::Youtube => egui::include_image!("../../../assets/logos/youtube-music.svg"),
        Service::Soundcloud => egui::include_image!("../../../assets/logos/soundcloud.svg"),
        Service::Deezer => {
            let s = Theme::get(ui.ctx()).scheme;
            ui.painter()
                .circle_filled(center, 12.0, s.surface_container_highest);
            let d = settings_text(
                ui,
                "D",
                TypeRole::LabelLarge.emphasized(),
                s.on_surface,
                24.0,
            );
            ui.painter()
                .galley(center - d.size() * 0.5, d, s.on_surface);
            return;
        }
    };
    egui::Image::new(source).paint_at(ui, Rect::from_center_size(center, vec2(24.0, 24.0)));
}

fn account_status(service: Service, acc: Option<&AccountView>, p: &Prefs) -> String {
    let t = words(p.resolved_locale());
    let enabled = p.service_enabled(service);
    let status = match acc {
        _ if service == Service::Deezer => t(
            "Каталог для поиска и рекомендаций",
            "Catalog for search and recommendations",
        ),
        None
        | Some(AccountView {
            registered: false, ..
        }) => t("Недоступно в этой сборке", "Unavailable in this build"),
        Some(a) if signing_in(a) => t("Выполняется вход", "Signing in"),
        Some(a) => match &a.account {
            Account::LoggedIn { name, .. } => name,
            _ if service == Service::Spotify && !p.spotify_personal_app => {
                t("Нужен Premium", "Premium required")
            }
            _ if !enabled => "",
            _ => t("Нет подключения к аккаунту", "Not signed in"),
        },
    };
    if enabled {
        status.to_owned()
    } else {
        [status, t("Сервис выключен", "Service disabled")]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" · ")
    }
}

fn service_identity(
    g: &mut Group<'_>,
    service: Service,
    acc: Option<&AccountView>,
    p: &Prefs,
    can_edit: bool,
    out: &mut Vec<Command>,
) {
    let salt = match service {
        Service::Spotify => "set-svc-sp",
        Service::Youtube => "set-svc-yt",
        Service::Soundcloud => "set-svc-sc",
        Service::Deezer => "set-svc-dz",
    };
    let status = account_status(service, acc, p);
    let mut row = Row::new(service.display_name(), &status, Kind::Switch).enabled(can_edit);
    row.service = Some(service);
    if let Some(on) = g.switch_row(Id::new(salt), row, p.service_enabled(service)) {
        push_prefs(p, out, |n| match service {
            Service::Spotify => n.spotify_enabled = on,
            Service::Youtube => n.youtube_enabled = on,
            Service::Soundcloud => n.soundcloud_enabled = on,
            Service::Deezer => n.deezer_enabled = on,
        });
    }
}

fn sign_in_note(g: &mut Group<'_>, service: Service, p: &Prefs) {
    if !p.service_enabled(service)
        || p.offline_mode
        || p.library_only_downloaded
        || p.mixes_downloaded_only
    {
        g.message(
            ("set-sign-in-note", service),
            words(p.resolved_locale())(
                "После входа стриминг и музыка из сервисов снова станут доступны.",
                "Signing in will restore streaming and service tracks.",
            ),
            false,
        );
    }
}

impl Settings {
    fn services(
        &mut self,
        ui: &mut Ui,
        state: &ViewState,
        p: &Prefs,
        out: &mut Vec<Command>,
        page: &mut PageOut,
    ) {
        let loc = p.resolved_locale();
        let t = words(loc);
        let can_edit = !state.mesh.is_guest();
        if !can_edit {
            self.spotify_setup = false;
            self.spotify_edit_id = false;
        }
        for service in PROVIDERS {
            let heading = if service == Service::Spotify {
                t("Аккаунты", "Accounts")
            } else {
                ""
            };
            preference_group(ui, heading, 12.0, |g| {
                let acc = state.account(service);
                service_identity(g, service, acc, p, can_edit, out);
                let Some(acc) = acc.filter(|a| a.registered) else {
                    return;
                };
                if signing_in(acc) {
                    self.busy_account(g, acc, loc, can_edit, out, page);
                } else if let Account::LoggedIn { audio, .. } = &acc.account {
                    if service == Service::Spotify {
                        self.spotify_edit_id = false;
                        self.spotify_setup = false;
                        self.spotify_client_id.clear();
                        if !audio {
                            sign_in_note(g, service, p);
                            if g.action_enabled(
                                "set-sp-audio",
                                t("Включить звук Spotify", "Enable Spotify audio"),
                                "",
                                Kind::Action,
                                can_edit,
                            ) {
                                out.push(Command::StreamLogin {
                                    service,
                                    input: LoginInput::Playback,
                                });
                            }
                        }
                        if let Some(hm) = &acc.audio_refused_until_hm {
                            g.message(
                                "set-sp-refused",
                                &settings_tabs::fmt_no_audio_until_in(
                                    loc,
                                    service.display_name(),
                                    hm,
                                ),
                                true,
                            );
                            if g.action_enabled(
                                "set-sp-retry-audio",
                                t("Повторить подключение звука", "Retry Spotify audio"),
                                "",
                                Kind::Action,
                                can_edit,
                            ) {
                                out.push(Command::RetryStreamAudio(service));
                            }
                        }
                        if (!audio || !acc.audio || acc.audio_refused_until_hm.is_some())
                            && p.youtube_enabled
                        {
                            g.message("set-sp-fallback", mobile_in(loc).spotify_fallback, false);
                        }
                    }
                    if p.library_only_downloaded {
                        g.message(
                            ("set-import-note", service),
                            t(
                                "Импорт покажет и треки без загрузки.",
                                "Import will also show tracks you haven't downloaded.",
                            ),
                            false,
                        );
                    }
                    let (import, logout) = match service {
                        Service::Spotify => ("set-spotify-import", "set-spotify-out"),
                        Service::Youtube => ("set-yt-import", "set-yt-out"),
                        Service::Soundcloud => ("set-soundcloud-import", "set-soundcloud-out"),
                        Service::Deezer => return,
                    };
                    if g.action_enabled(
                        import,
                        t("Импортировать библиотеку", "Import library"),
                        "",
                        Kind::Action,
                        can_edit,
                    ) {
                        out.push(Command::ImportFromService(service));
                    }
                    let label = if service == Service::Spotify {
                        t("Выйти из Spotify", "Sign out of Spotify")
                    } else {
                        t("Выйти из аккаунта", "Sign out")
                    };
                    if g.action_enabled(logout, label, "", Kind::Action, can_edit) {
                        out.push(Command::StreamLogout(service));
                    }
                } else {
                    self.sign_in(g, service, p, can_edit, out, page);
                }
                if let Account::Failed(why) = &acc.account {
                    g.message(("set-failure", service), why, true);
                }
                if let Some(error) = &acc.error
                    && !matches!(&acc.account, Account::Failed(why) if why == error)
                {
                    g.message(("set-error", service), error, true);
                }
                if let Some(hm) = &acc.paused_until_hm {
                    g.message(
                        ("set-pause", service),
                        &search::fmt_paused_until_in(loc, service.display_name(), hm),
                        false,
                    );
                }
            });
        }
        group(ui, t("Каталог", "Catalog"), |g| {
            service_identity(g, Service::Deezer, None, p, can_edit, out);
        });
    }

    fn is_copied_recently(&self, now: f64, tag: CopiedTag) -> bool {
        self.copied_at
            .is_some_and(|(at, k)| k == tag && now - at < 2.5)
    }

    fn copy_action(
        &mut self,
        g: &mut Group<'_>,
        salt: &str,
        label: &str,
        tag: CopiedTag,
        loc: Locale,
    ) -> bool {
        let now = anim::now(g.ui.ctx());
        let feedback = if self.is_copied_recently(now, tag) {
            words(loc)("Скопировано", "Copied")
        } else {
            ""
        };
        if g.action(salt, label, feedback, Kind::Copy) {
            self.copied_at = Some((now, tag));
            g.ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(2500));
            true
        } else {
            false
        }
    }

    fn busy_account(
        &mut self,
        g: &mut Group<'_>,
        acc: &AccountView,
        loc: Locale,
        can_edit: bool,
        out: &mut Vec<Command>,
        page: &mut PageOut,
    ) {
        let t = words(loc);
        let service = acc.service;
        let key = service.as_str();
        let id = if service == Service::Youtube {
            Id::new("set-yt-wait")
        } else {
            Id::new(("set-wait", key))
        };
        let (hint, url) = match &acc.account {
            Account::LoggingIn(Some(LoginPrompt::OpenUrl(url))) => (
                settings_tabs_in(loc).finish_in_browser.to_owned(),
                Some(url),
            ),
            Account::LoggingIn(Some(LoginPrompt::Window(hint))) => (hint.clone(), None),
            Account::LoggingIn(Some(LoginPrompt::DeviceCode { url, code })) => (
                format!("{} · {code}", t("Код входа", "Sign-in code")),
                Some(url),
            ),
            _ => (
                t("Ожидаем подтверждения", "Waiting for confirmation").to_owned(),
                None,
            ),
        };
        g.row(id, Row::new(&hint, "", Kind::Loading));
        if let Some(url) = url {
            if g.action_enabled(
                &format!("set-{key}-reopen"),
                t("Открыть браузер снова", "Open browser again"),
                "",
                Kind::External,
                can_edit,
            ) {
                page.open_url = Some(url.clone());
            }
            if self.copy_action(
                g,
                &format!("set-{key}-copy-url"),
                t("Скопировать ссылку входа", "Copy sign-in link"),
                CopiedTag::LoginUrl(service),
                loc,
            ) {
                page.copy_text = Some(url.clone());
            }
        }
        let cancel = match service {
            Service::Spotify => g.action_enabled(
                "set-sp-stop",
                t("Выйти из Spotify", "Sign out of Spotify"),
                t(
                    "Выход также отменит доступ к библиотеке Spotify",
                    "Signing out also revokes access to your Spotify library",
                ),
                Kind::Action,
                can_edit,
            ),
            Service::Youtube => g.action_enabled(
                "set-yt-cancel",
                t("Отменить вход", "Cancel sign-in"),
                "",
                Kind::Action,
                can_edit,
            ),
            Service::Soundcloud => g.action_enabled(
                "set-sc-cancel",
                t("Отменить вход", "Cancel sign-in"),
                "",
                Kind::Action,
                can_edit,
            ),
            _ => false,
        };
        if cancel {
            out.push(Command::StreamLogout(service));
        }
    }

    fn sign_in(
        &mut self,
        g: &mut Group<'_>,
        service: Service,
        p: &Prefs,
        can_edit: bool,
        out: &mut Vec<Command>,
        page: &mut PageOut,
    ) {
        let loc = p.resolved_locale();
        let t = words(loc);
        let saved = p.spotify_personal_app;
        let (salt, label, input) = match service {
            Service::Spotify => {
                if !saved {
                    if g.action_enabled(
                        "set-sp-setup",
                        t("Настроить Spotify", "Set up Spotify"),
                        "",
                        Kind::Disclosure(self.spotify_setup),
                        can_edit,
                    ) {
                        self.spotify_setup = !self.spotify_setup;
                    }
                    if !self.spotify_setup {
                        return;
                    }
                }
                let input = if !saved || self.spotify_edit_id {
                    self.spotify_setup_rows(g, loc, saved, page)
                } else {
                    Some(LoginInput::Browser)
                };
                (
                    "set-spotify-in",
                    t("Войти в Spotify", "Sign in to Spotify"),
                    input,
                )
            }
            Service::Youtube => (
                "set-yt-in",
                t("Войти в YouTube Music", "Sign in to YouTube Music"),
                Some(LoginInput::Browser),
            ),
            Service::Soundcloud => {
                #[cfg(not(target_os = "android"))]
                let input = {
                    g.message(
                        "set-sc-hint",
                        t(
                            "Для входа нужен токен oauth_token из SoundCloud",
                            "This sign-in method requires your SoundCloud oauth_token",
                        ),
                        false,
                    );
                    if can_edit {
                        g.field(
                            "set-sc-token",
                            &mut self.soundcloud_token,
                            "oauth_token",
                            true,
                        );
                    }
                    (can_edit && !self.soundcloud_token.trim().is_empty())
                        .then_some(LoginInput::Browser)
                };
                #[cfg(target_os = "android")]
                let input = Some(LoginInput::Browser);
                (
                    "set-soundcloud-in",
                    t("Войти в SoundCloud", "Sign in to SoundCloud"),
                    input,
                )
            }
            Service::Deezer => return,
        };
        sign_in_note(g, service, p);
        let login = g.row(
            Id::new(salt),
            Row::new(label, "", Kind::Action).enabled(can_edit && input.is_some()),
        );
        if login.clicked()
            && can_edit
            && let Some(input) = input
        {
            #[cfg(not(target_os = "android"))]
            let input = if service == Service::Soundcloud {
                LoginInput::Cookies(std::mem::take(&mut self.soundcloud_token))
            } else {
                input
            };
            out.push(Command::StreamLogin { service, input });
        }
        if service == Service::Spotify && saved {
            if self.spotify_edit_id {
                if g.action_enabled(
                    "set-sp-edit-cancel",
                    t("Отмена", "Cancel"),
                    "",
                    Kind::Action,
                    can_edit,
                ) {
                    self.spotify_edit_id = false;
                    self.spotify_client_id.clear();
                }
            } else if g.action_enabled(
                "set-sp-change-id",
                t("Сменить Client ID", "Change Client ID"),
                "",
                Kind::Action,
                can_edit,
            ) {
                self.spotify_edit_id = true;
                self.spotify_client_id.clear();
            }
        }
    }

    fn spotify_setup_rows(
        &mut self,
        g: &mut Group<'_>,
        loc: Locale,
        saved: bool,
        page: &mut PageOut,
    ) -> Option<LoginInput> {
        let t = words(loc);
        g.message(
            "set-sp-premium",
            t(
                "Для подключения нужен Spotify Premium.",
                "Spotify Premium is required.",
            ),
            false,
        );
        if g.action(
            "set-sp-dash",
            t("1. Создать приложение", "1. Create an app"),
            t(
                "В Spotify Dashboard выбери Web API и Web Playback SDK.",
                "Select Web API and Web Playback SDK in the Spotify Dashboard.",
            ),
            Kind::External,
        ) {
            page.open_url = Some(SPOTIFY_DASHBOARD_URL.to_owned());
        }
        g.row(
            Id::new("set-sp-redirect"),
            Row::new(
                t("2. Добавить Redirect URI", "2. Add the redirect URI"),
                SPOTIFY_REDIRECT_URI,
                Kind::Info,
            ),
        );
        if self.copy_action(
            g,
            "set-sp-copy-uri",
            t("Скопировать адрес", "Copy address"),
            CopiedTag::RedirectUri,
            loc,
        ) {
            page.copy_text = Some(SPOTIFY_REDIRECT_URI.to_owned());
        }
        g.field(
            "set-sp-client",
            &mut self.spotify_client_id,
            "3. Client ID",
            false,
        );
        let client_id = self.spotify_client_id.trim();
        if saved && client_id.is_empty() {
            g.message(
                "set-sp-saved",
                t(
                    "Пустое поле оставит сохранённый Client ID",
                    "Leave blank to use the saved Client ID",
                ),
                false,
            );
            Some(LoginInput::Browser)
        } else if is_valid_spotify_client_id(client_id) {
            Some(LoginInput::PersonalApp {
                client_id: client_id.to_owned(),
            })
        } else {
            g.message(
                "set-sp-invalid",
                t(
                    "Введи 32 латинские буквы или цифры",
                    "Enter 32 letters or digits",
                ),
                !client_id.is_empty(),
            );
            None
        }
    }
}

/// The phone offers «Выкл» and 250 MB to 2 GB. Preserve a custom size from
/// another screen in sorted order so its own row stays selected.
fn cache_options_in(loc: Locale, current: u32) -> Vec<(u32, String)> {
    const SIZES: [u32; 5] = [250, 500, 700, 1024, 2048];
    let mut sizes = SIZES.to_vec();
    if current != 0 && !sizes.contains(&current) {
        sizes.push(current);
        sizes.sort_unstable();
    }
    let mut opts = Vec::with_capacity(sizes.len() + 1);
    opts.push((0, mobile::fmt_cache_in(loc, 0)));
    opts.extend(
        sizes
            .into_iter()
            .map(|mb| (mb, mobile::fmt_cache_in(loc, mb))),
    );
    opts
}

fn bitrate_options(loc: Locale, current: u32) -> Vec<(u32, String)> {
    let mut values = vec![96, 128, 160, 192, 256, 320, current];
    values.sort_unstable();
    values.dedup();
    values
        .into_iter()
        .map(|value| (value, mobile::fmt_kbps_in(loc, value)))
        .collect()
}

/// Give each control its own stable slot, even when a category or legend line disappears.
/// MD3E expands small controls to a 48 dp touch target.
fn storage_control(ui: &mut Ui, salt: &str, rect: Rect, widget: impl egui::Widget) -> bool {
    let mut slot = ui.new_child(
        UiBuilder::new()
            .id(Id::new(salt))
            .max_rect(rect)
            .layout(egui::Layout::centered_and_justified(egui::Direction::TopDown)),
    );
    slot.set_min_size(rect.size());
    slot.add(widget).clicked()
}

fn storage_caption(ui: &mut Ui, text: &str, centered: bool) {
    let ink = Theme::get(ui.ctx()).scheme.on_surface_variant;
    let width = ui.available_width();
    let g = settings_text(ui, text, TypeRole::BodySmall.style(), ink, width);
    let (r, _) = ui.allocate_exact_size(vec2(width, g.size().y), Sense::hover());
    let x = if centered { r.center().x - g.size().x * 0.5 } else { r.left() };
    ui.painter().galley(pos2(x, r.top()), g, ink);
}

/// The legend, track and category cards use the same bytes and color for each category.
#[derive(Clone, Copy)]
struct StorageSegment {
    icon: Icon,
    tint: Color32,
    label: &'static str,
    bytes: u64,
}

fn storage_segments(ui: &Ui, loc: Locale, summary: &StorageSummary) -> [StorageSegment; 6] {
    use nikgob_md3e::lerp_color;

    let s = Theme::get(ui.ctx()).scheme;
    let st = storage_in(loc);
    let segment = |icon, tint, label, bytes| StorageSegment { icon, tint, label, bytes };
    [
        segment(Icon::LibraryMusic, s.primary, st.seg_music, summary.music_bytes),
        segment(Icon::Radio, s.tertiary, st.seg_streams, summary.stream_bytes),
        segment(
            Icon::Lyrics,
            lerp_color(s.primary, s.tertiary, 0.5),
            st.seg_karaoke,
            summary.karaoke_bytes,
        ),
        segment(
            Icon::Album,
            lerp_color(s.secondary, s.tertiary, 0.5),
            st.seg_covers,
            summary.covers_bytes,
        ),
        segment(Icon::Dns, s.outline, st.seg_db_logs, summary.db_logs_bytes),
        segment(Icon::HourglassEmpty, s.on_surface_variant, st.seg_temp, summary.temp_bytes),
    ]
}

fn storage_bar(ui: &mut Ui, loc: Locale, summary: &StorageSummary, segments: &[StorageSegment; 6]) {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let width = ui.available_width();
    let (bar, _) = ui.allocate_exact_size(vec2(width, 12.0), Sense::hover());
    if !summary.known || summary.total_bytes == 0 {
        ui.painter().rect_filled(bar, 6.0, s.surface_container_highest);
        return;
    }

    let bytes = segments.map(|segment| segment.bytes);
    let widths = allocate_bar_segments(width, 2.0, 6.0, bytes);
    let mut remaining = bytes.iter().filter(|&&b| b > 0).count();
    let mut left = bar.left();
    let mut target = 0.0;
    let ppp = ui.ctx().pixels_per_point();
    for (i, w) in widths.into_iter().enumerate() {
        if w == 0.0 {
            continue;
        }
        remaining -= 1;
        target += w;
        // Animate boundaries, reserving room for every subsequent cap and join
        // even during spring overshoot. Anchor the last edge to the track.
        let right = if remaining == 0 {
            bar.right()
        } else {
            let offset = anim::f32(
                ui.ctx(),
                Id::new(("set-storage-bar", i)),
                target,
                theme.motion.fast_spatial,
            );
            let end = ((bar.left() + offset) * ppp).round() / ppp;
            let min_r = (left + 6.0).min(bar.right());
            let max_r = (bar.right() - remaining as f32 * 8.0).max(min_r);
            end.clamp(min_r, max_r)
        };
        let start = if left == bar.left() { 6 } else { 2 };
        let end = if remaining == 0 { 6 } else { 2 };
        let corners = egui::CornerRadius { nw: start, sw: start, ne: end, se: end };
        let rect = Rect::from_min_max(pos2(left, bar.top()), pos2(right, bar.bottom()));
        let segment = segments[i];
        ui.painter().rect_filled(rect, corners, segment.tint);
        if segment.icon == Icon::Dns
            && nikgob_md3e::contrast_ratio(segment.tint, s.surface_container) < 1.5
        {
            ui.painter().rect_stroke(
                rect,
                corners,
                Stroke::new(1.0, s.on_surface_variant),
                egui::StrokeKind::Inside,
            );
        }
        left = right + 2.0;
        target += 2.0;
    }

    ui.add_space(8.0);
    let style = TypeRole::BodySmall.style();
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(12.0, 6.0);
        for segment in segments {
            if segment.bytes == 0 {
                continue;
            }
            let label = format!("{} {}", segment.label, size_in(loc, segment.bytes));
            let g = settings_text(ui, &label, style, s.on_surface_variant, width - 14.0);
            let (r, _) = ui.allocate_exact_size(g.size() + vec2(14.0, 0.0), Sense::hover());
            ui.painter().circle_filled(pos2(r.left() + 4.0, r.center().y), 4.0, segment.tint);
            ui.painter().galley(r.min + vec2(14.0, 0.0), g, s.on_surface_variant);
        }
    });
}

fn storage_footer(
    ui: &mut Ui,
    loc: Locale,
    summary: &StorageSummary,
    enabled: bool,
    out: &mut Vec<Command>,
) {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let st = storage_in(loc);
    let width = ui.available_width();
    ui.add_space(16.0);
    let clearable = summary.total_reclaimable_bytes > 0;
    let show_button = !summary.cleaning && clearable;
    let fade = if theme.reduced_motion {
        1.0
    } else {
        let f = anim::fraction(
            ui.ctx(),
            Id::new("set-storage-cta-fade"),
            if show_button { 1.0 } else { 0.0 },
            theme.motion.fast_effects,
        );
        (0.5 + 0.5 * if show_button { f } else { 1.0 - f }).clamp(0.5, 1.0)
    };
    ui.scope(|ui| {
        ui.multiply_opacity(fade);
        if show_button {
            let size = size_in(loc, summary.total_reclaimable_bytes);
            let mut button = Button::new(fmt_clear_cta_in(loc, &size)).size(Size::M);
            if button.natural_width(ui).ceil() > width {
                storage_caption(ui, &format!("{} {size}", st.free_up_prefix), true);
                ui.add_space(8.0);
                button = Button::new(st.clear_cache_btn).size(Size::M);
            }
            let (r, _) = ui.allocate_exact_size(vec2(width, Size::M.height()), Sense::hover());
            let salt = "set-storage-clear-all";
            let button = button.style(Style::Tonal).min_width(width).enabled(enabled).id_salt(salt);
            if storage_control(ui, salt, r, button) && enabled {
                out.push(Command::CleanStorage(StorageCleanup::AllCaches));
            }
        } else {
            let label = if summary.cleaning {
                st.clearing_cache
            } else if summary.total_bytes > 0 {
                st.cache_is_clear
            } else {
                st.nothing_to_clear
            };
            let ink = s.on_surface_variant;
            let g = settings_text(ui, label, TypeRole::LabelLarge.style(), ink, width - 28.0);
            let height = if summary.cleaning { Size::M.height() } else { 32.0 };
            let (r, _) = ui.allocate_exact_size(vec2(width, height.max(g.size().y)), Sense::hover());
            let x = r.center().x - (g.size().x + 28.0) * 0.5;
            let icon = Rect::from_center_size(pos2(x + 10.0, r.center().y), vec2(20.0, 20.0));
            if summary.cleaning {
                parts::put(ui, icon, LoadingIndicator::new().size(20.0));
            } else {
                Icon::Check.widget(false, s.primary, 20.0).paint_at(ui, icon);
            }
            ui.painter().galley(pos2(x + 28.0, r.center().y - g.size().y * 0.5), g, ink);
        }
    });
    if clearable {
        ui.add_space(8.0);
        storage_caption(ui, st.safe_note, true);
    }
}

impl Group<'_> {
    fn storage_summary(
        &mut self,
        loc: Locale,
        storage: &StorageView,
        summary: &StorageSummary,
        segments: &[StorageSegment; 6],
        enabled: bool,
        out: &mut Vec<Command>,
    ) {
        self.card_spacing();
        let st = storage_in(loc);
        let ui = &mut *self.ui;
        let s = Theme::get(ui.ctx()).scheme;
        // Measure the entire stack in one pass so each wrapped legend or disk line
        // grows the same connected card. Its background is finalized by the group.
        let bg = ui.painter().add(egui::Shape::Noop);
        let frame = egui::Frame::NONE.inner_margin(egui::Margin {
            left: 32, right: 32, top: 12, bottom: 16,
        });
        let response = frame.show(ui, |ui| {
            let width = ui.available_width();
            let (label, style, ink) = if summary.known {
                (size_in(loc, summary.total_bytes), TypeRole::HeadlineMedium.emphasized(), s.on_surface)
            } else {
                (st.calculating.to_owned(), TypeRole::BodyLarge.style(), s.on_surface_variant)
            };
            let leading = if summary.known { 0.0 } else { 28.0 };
            let title = settings_text(ui, &label, style, ink, width - 48.0 - leading);
            let (head, _) = ui.allocate_exact_size(vec2(width, title.size().y.max(48.0)), Sense::hover());
            let cy = head.center().y;
            if !summary.known {
                let r = Rect::from_center_size(pos2(head.left() + 10.0, cy), vec2(20.0, 20.0));
                parts::put(ui, r, LoadingIndicator::new().size(20.0));
            }
            let at = pos2(head.left() + leading, cy - title.size().y * 0.5);
            ui.painter().galley(at, title, ink);
            let r = Rect::from_center_size(pos2(head.right() - 16.0, cy), vec2(48.0, 48.0));
            let salt = "set-storage-refresh";
            let refresh = IconButton::new(Icon::Refresh)
                .id_salt(salt)
                .tooltip(st.recalculate_tooltip)
                .enabled(enabled);
            if storage_control(ui, salt, r, refresh) && enabled {
                out.push(Command::RefreshStorage);
            }
            if summary.known && summary.refreshing {
                let g = settings_text(ui, st.updating, TypeRole::BodySmall.style(), s.on_surface_variant, width - 24.0);
                let (r, _) = ui.allocate_exact_size(vec2(width, g.size().y.max(16.0)), Sense::hover());
                parts::put(ui, Rect::from_min_size(r.min, vec2(16.0, 16.0)), LoadingIndicator::new().size(16.0));
                ui.painter().galley(r.min + vec2(24.0, 0.0), g, s.on_surface_variant);
            }
            for disk in &storage.disks {
                let name = match disk.name.as_str() {
                    "" | "/" | "emulated" | "0" => st.phone_disk,
                    name => name,
                };
                let total = (disk.total > 0).then(|| free_in(loc, disk.total));
                let line = fmt_storage_disk_in(loc, name, &free_in(loc, disk.free), total.as_deref());
                ui.add_space(4.0);
                storage_caption(ui, &line, false);
            }
            ui.add_space(12.0);
            storage_bar(ui, loc, summary, segments);
            if summary.known || summary.cleaning {
                storage_footer(ui, loc, summary, enabled, out);
            }
        }).response;
        let rect = response.rect.shrink2(vec2(16.0, 0.0));
        ui.interact(rect, Id::new("set-storage-summary"), Sense::hover());
        self.cards.push((bg, rect, s.surface_container));
    }
}

struct StorageAction {
    salt: &'static str,
    label: &'static str,
    command: Command,
}

struct StorageRow<'a> {
    salt: &'static str,
    segment: StorageSegment,
    title: &'static str,
    support: &'a str,
    action: Option<StorageAction>,
}

impl Group<'_> {
    fn storage_row(
        &mut self,
        loc: Locale,
        summary: &StorageSummary,
        row: StorageRow<'_>,
        enabled: bool,
        out: &mut Vec<Command>,
    ) -> Rect {
        let s = Theme::get(self.ui.ctx()).scheme;
        let (icon_size, gap) = if self.ui.available_width() < 360.0 {
            (20.0, 8.0)
        } else {
            (24.0, 12.0)
        };
        let leading = icon_size + gap;
        let content_w = self.content_width();
        let width = (content_w - leading).max(1.0);
        let segment = row.segment;
        let value = (summary.known || segment.bytes > 0).then(|| {
            settings_text(
                self.ui,
                &size_in(loc, segment.bytes),
                TypeRole::LabelLarge.style(),
                s.on_surface,
                width,
            )
        });
        let value_w = value.as_ref().map_or(0.0, |v| v.size().x + 12.0);
        let title = settings_text(
            self.ui,
            row.title,
            TypeRole::BodyLarge.style(),
            s.on_surface,
            width - value_w,
        );
        let sub = settings_text(
            self.ui,
            row.support,
            TypeRole::BodySmall.style(),
            s.on_surface_variant,
            width,
        );
        let text_h = title.size().y + 2.0 + sub.size().y;
        // The 32 dp outlined button has a 48 dp touch target. Keep it clear of
        // the supporting text and the next card, even when the title wraps.
        let btn_h = Size::Xs.height();
        let action_h = if row.action.is_some() { 12.0 + btn_h } else { 0.0 };
        let card_h = SUB_ROW_H.max(text_h + action_h + 24.0);
        let response = self.card(Id::new(row.salt), card_h, false);
        response.widget_info(|| {
            let size = value.as_ref().map_or("", |v| v.text());
            let label = format!("{} · {size} · {}", row.title, row.support);
            egui::WidgetInfo::labeled(egui::WidgetType::Label, true, label)
        });
        let r = response.rect;
        let ui = &mut *self.ui;
        let at = pos2(r.left() + 16.0 + leading, r.center().y - (text_h + action_h) * 0.5);
        let first_line_y = at.y + TypeRole::BodyLarge.style().line_height * 0.5;
        let icon_center = pos2(r.left() + 16.0 + icon_size * 0.5, first_line_y);
        segment.icon.widget(false, segment.tint, icon_size).paint_at(
            ui,
            Rect::from_center_size(icon_center, vec2(icon_size, icon_size)),
        );
        if let Some(value) = value {
            let pos = pos2(r.right() - 16.0 - value.size().x, first_line_y - value.size().y * 0.5);
            ui.painter().galley(pos, value, s.on_surface);
        }
        ui.painter().galley(at + vec2(0.0, title.size().y + 2.0), sub, s.on_surface_variant);
        ui.painter().galley(at, title, s.on_surface);

        if let Some(action) = row.action {
            let button = Button::new(action.label)
                .style(Style::Outlined)
                .size(Size::Xs)
                .id_salt(action.salt)
                .enabled(enabled);
            let btn_w = button.natural_width(ui).ceil().min(content_w);
            let btn_rect = Rect::from_min_size(
                pos2(r.right() - 16.0 - btn_w, r.bottom() - 12.0 - btn_h),
                vec2(btn_w, btn_h),
            );
            if storage_control(ui, action.salt, btn_rect, button) && enabled {
                out.push(action.command);
            }
        }
        r
    }
}

impl Settings {
    fn app_data(&mut self, ui: &mut Ui, state: &ViewState, p: &Prefs, out: &mut Vec<Command>) {
        let loc = p.resolved_locale();
        let st = storage_in(loc);
        let summary = StorageSummary::compute(state, false);
        let now = anim::now(ui.ctx());
        // Stream and karaoke can finish in one publication without a busy frame.
        // Cover the dispatch gap, but allow retry if the request was rejected.
        let busy = summary.cleaning || summary.refreshing;
        if let Some((at, bytes)) = self.pending_storage {
            let remaining = at + 2.0 - now;
            if busy || bytes != summary.total_reclaimable_bytes || remaining <= 0.0 {
                self.pending_storage = None;
            } else {
                ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(remaining));
            }
        }
        let enabled = !busy && self.pending_storage.is_none();
        let can_edit = !state.mesh.is_guest();
        let storage_enabled = enabled && can_edit;
        let start = out.len();
        let focus_karaoke = std::mem::take(&mut self.focus_karaoke);
        let segments = storage_segments(ui, loc, &summary);
        let [music, streams, karaoke, covers, db_logs, temp] = segments;
        group(ui, st.app_data, |g| {
            g.storage_summary(
                loc,
                &state.downloads.storage,
                &summary,
                &segments,
                storage_enabled,
                out,
            );
            let mut karaoke_target = None;
            let mut category =
                |row: StorageRow<'_>, row_enabled: bool| g.storage_row(loc, &summary, row, row_enabled, out);
            let action = |salt, label, bytes, command| {
                (bytes > 0).then_some(StorageAction { salt, label, command })
            };

            if summary.known || summary.music_bytes > 0 {
                let support = if summary.masters_bytes > 0 {
                    format!(
                        "{} {} · {} {}",
                        st.music_library_prefix,
                        size_in(loc, summary.library_bytes),
                        st.music_originals_prefix,
                        size_in(loc, summary.masters_bytes),
                    )
                } else {
                    st.music_library_files.to_owned()
                };
                category(
                    StorageRow {
                        salt: "set-storage-music",
                        segment: music,
                        title: st.cat_music,
                        support: &support,
                        action: None,
                    },
                    storage_enabled,
                );
            }

            let stream_support = if p.stream_cache_mb > 0 {
                let limit = fmt_limit_in(loc, &mobile::fmt_cache_in(loc, p.stream_cache_mb));
                format!("{} · {limit}", st.streams_recent)
            } else if summary.stream_bytes == 0 {
                st.caching_off.to_owned()
            } else {
                st.streams_recent.to_owned()
            };
            // `ClearStreamCache` is explicitly allowed for Guest devices.
            category(
                StorageRow {
                    salt: "set-storage-streams",
                    segment: streams,
                    title: st.cat_streams,
                    support: &stream_support,
                    action: action(
                        "set-storage-clear-streams",
                        st.action_clear,
                        summary.stream_bytes,
                        Command::ClearStreamCache,
                    ),
                },
                enabled,
            );

            if state.karaoke.available || summary.karaoke_bytes > 0 {
                let rect = category(
                    StorageRow {
                        salt: "set-storage-karaoke",
                        segment: karaoke,
                        title: st.cat_karaoke,
                        support: &karaoke_cache_subtitle(state, p, &summary, false),
                        action: action(
                            "set-storage-clear-karaoke",
                            st.action_clear,
                            summary.karaoke_reclaimable_bytes,
                            Command::CleanStorage(StorageCleanup::KaraokeUnsaved),
                        ),
                    },
                    storage_enabled,
                );
                if focus_karaoke {
                    karaoke_target = Some(rect);
                }
            }

            if summary.known || summary.covers_bytes > 0 {
                category(
                    StorageRow {
                        salt: "set-storage-covers",
                        segment: covers,
                        title: st.cat_covers,
                        support: st.covers_sub,
                        action: action(
                            "set-storage-clear-covers",
                            st.action_clear,
                            summary.covers_bytes,
                            Command::CleanStorage(StorageCleanup::Covers),
                        ),
                    },
                    storage_enabled,
                );
            }

            if summary.known || summary.db_logs_bytes > 0 {
                let mut support = format!(
                    "{} {} · {} {}",
                    st.db_prefix,
                    size_in(loc, summary.db_bytes),
                    st.logs_prefix,
                    size_in(loc, summary.logs_bytes),
                );
                let reclaim = summary.db_logs_reclaimable_bytes;
                if reclaim > 0 {
                    let size = size_in(loc, reclaim);
                    support.push_str(" · ");
                    support.push_str(&nikgob_core::i18n::storage::fmt_db_reclaim_in(loc, &size));
                }
                category(
                    StorageRow {
                        salt: "set-storage-db",
                        segment: db_logs,
                        title: st.cat_db_logs,
                        support: &support,
                        action: action(
                            "set-storage-optimize-db",
                            st.action_optimize,
                            reclaim,
                            Command::CleanStorage(StorageCleanup::DatabaseAndLogs),
                        ),
                    },
                    storage_enabled,
                );
            }

            if summary.temp_bytes > 0 {
                category(
                    StorageRow {
                        salt: "set-storage-temp",
                        segment: temp,
                        title: st.cat_temp,
                        support: st.temp_sub,
                        action: action(
                            "set-storage-clear-temp",
                            st.action_clear,
                            summary.temp_bytes,
                            Command::CleanStorage(StorageCleanup::Temp),
                        ),
                    },
                    storage_enabled,
                );
            }
            if let Some(rect) = karaoke_target {
                g.ui.scroll_to_rect(rect, Some(egui::Align::Center));
            }
        });
        if out.len() > start {
            self.pending_storage = Some((now, summary.total_reclaimable_bytes));
        }
    }
}

fn cache_limits(ui: &mut Ui, state: &ViewState, p: &Prefs, out: &mut Vec<Command>) {
    let loc = p.resolved_locale();
    let st = storage_in(loc);
    let can_edit = !state.mesh.is_guest();
    group(ui, st.group_cache_limits, |g| {
        let values = cache_options_in(loc, p.stream_cache_mb);
        let labels: Vec<_> = values.iter().map(|(_, label)| label.as_str()).collect();
        let selected = values.iter().position(|v| v.0 == p.stream_cache_mb).unwrap_or(0);
        if let Some(i) = g.picker(
            Picker::new("set-stream-cache", st.limit_streams, &labels, selected)
                .support(st.limit_streams_shared)
                .enabled(can_edit),
        ) {
            push_prefs(p, out, |n| n.stream_cache_mb = values[i].0);
        }

        if state.karaoke.available || state.karaoke.cache_bytes > 0 {
            let current = nikgob_view::clamp_karaoke_cache_mb(p.karaoke_cache_mb);
            let values = karaoke_cache_options_in(loc, current);
            let labels: Vec<_> = values.iter().map(|(_, label)| label.as_str()).collect();
            let selected = values.iter().position(|v| v.0 == current).unwrap_or(0);
            let hint = if current == nikgob_view::KARAOKE_CACHE_MB_OFF {
                karaoke_in(loc).cache_off_note
            } else {
                ""
            };
            if let Some(i) = g.picker(
                Picker::new("set-karaoke-cache", st.limit_karaoke, &labels, selected)
                    .support(hint)
                    .enabled(can_edit),
            ) {
                out.push(Command::SetPref(PrefPatch::KaraokeCacheMb(values[i].0)));
            }
        }
    });
}

pub(crate) fn has_cleanup(st: &StorageView) -> bool {
    st.cleaning_lossless || st.flac_ready_tracks > 0 || st.flac_convert_tracks > 0
}

pub(crate) fn local_purge(st: &StorageView) -> PurgeAsk {
    let has_actionable = st.flac_ready_tracks > 0 || st.flac_convert_tracks > 0;
    let masters = st.masters > 0 && has_actionable;
    // With no masters, enable the library pass even for ready-only files.
    // The runtime skips two false flags and verifies Opus before deleting FLAC.
    let convert_tracks = st.flac_convert_tracks > 0 || (!masters && st.flac_ready_tracks > 0);
    PurgeAsk { masters, convert_tracks }
}

fn cleanup_row(loc: Locale, st: &StorageView) -> (&'static str, String) {
    let t = words(loc);
    let ready = st.flac_ready_tracks;
    let conv = st.flac_convert_tracks;
    match (ready, conv) {
        (0, 0) => {
            let size = size_in(loc, st.flac_unreplaceable_bytes);
            let n = u64::from(st.flac_unreplaceable_tracks);
            let tracks = tracks_count_in(loc, n);
            let kept = match loc {
                Locale::Ru => plural(
                    loc, n, "останется нетронутым", "останутся нетронутыми", "останутся нетронутыми",
                ),
                Locale::En => "kept untouched",
            };
            (
                t("FLAC без Opus-замены не удаляются", "FLAC without Opus alternative kept"),
                format!("{size} · {tracks} {kept}"),
            )
        }
        (_, 0) => {
            let size = size_in(loc, st.flac_ready_bytes);
            let tracks = tracks_count_in(loc, u64::from(ready));
            let hint = t("уже в Opus", "already in Opus");
            (
                t("Удалить FLAC (есть Opus)", "Remove FLAC (Opus ready)"),
                format!("{size} · {tracks} {hint}"),
            )
        }
        (0, _) => {
            let size = size_in(loc, st.flac_convert_bytes);
            let hint = t(
                "сначала создадим Opus, затем удалим FLAC",
                "creates Opus first, then removes FLAC",
            );
            (
                t("Конвертировать FLAC в Opus", "Convert FLAC to Opus"),
                format!("{size} · {hint}"),
            )
        }
        _ => {
            let size = size_in(loc, st.flac_ready_bytes.saturating_add(st.flac_convert_bytes));
            let hint = match loc {
                Locale::Ru => format!("{size} · {ready} с Opus, {conv} переведём в Opus"),
                Locale::En => format!("{size} · {ready} with Opus, {conv} to convert"),
            };
            (t("Заменить FLAC на Opus", "Replace FLAC with Opus"), hint)
        }
    }
}

impl Settings {
    fn storage(
        &mut self,
        ui: &mut Ui,
        state: &ViewState,
        p: &Prefs,
        out: &mut Vec<Command>,
        page: &mut PageOut,
    ) {
        let loc = p.resolved_locale();
        let t = words(loc);
        let can_edit = !state.mesh.is_guest();
        let st = &state.downloads.storage;
        self.app_data(ui, state, p, out);
        cache_limits(ui, state, p, out);
        group(
            ui,
            t("Параметры загрузки", "Download settings"),
            |g| {
                let values = bitrate_options(loc, p.opus_bitrate);
                let labels: Vec<_> = values.iter().map(|(_, label)| label.as_str()).collect();
                let selected = values
                    .iter()
                    .position(|v| v.0 == p.opus_bitrate)
                    .unwrap_or(0);
                let hint = t(
                    "Целевой битрейт при кодировании в Opus",
                    "Target bitrate when encoding to Opus",
                );
                if let Some(i) = g.picker(
                    Picker::new(
                        "set-opus-bitrate",
                        t("Битрейт Opus", "Opus bitrate"),
                        &labels,
                        selected,
                    )
                    .support(hint)
                    .enabled(can_edit),
                ) {
                    push_prefs(p, out, |n| n.opus_bitrate = values[i].0);
                }
                if let Some(on) = g.switch(
                    "set-download-toasts",
                    t("Уведомления в приложении", "In-app notifications"),
                    t(
                        "Сообщать о завершении загрузки и импорта",
                        "Show when downloads and imports finish",
                    ),
                    p.download_toasts,
                    can_edit,
                ) {
                    out.push(Command::SetPref(PrefPatch::DownloadToasts(on)));
                }
                if g.action(
                    "set-open-downloads",
                    t("Открыть загрузки", "Open downloads"),
                    "",
                    Kind::Navigate,
                ) {
                    page.nav = Some(Route::Downloads(DownloadsTab::Active));
                }
            },
        );
        if has_cleanup(st) || st.flac_unreplaceable_tracks > 0 {
            group(ui, storage_in(loc).group_flac, |g| {
                if st.cleaning_lossless {
                    let title = t(
                        "Удаляем FLAC и конвертируем треки",
                        "Removing FLAC and converting tracks",
                    );
                    g.row(
                        Id::new("set-opus-cleaning"),
                        Row::new(title, "", Kind::Loading),
                    );
                } else {
                    let (title, hint) = cleanup_row(loc, st);
                    if !has_cleanup(st) {
                        g.row(Id::new("set-opus-kept"), Row::new(title, &hint, Kind::Info));
                    } else if g.action_enabled("set-opus-purge", title, &hint, Kind::Delete, can_edit)
                    {
                        self.purge_ask = Some(local_purge(st));
                    }
                }
            });
        }
    }
}

fn purge_dialog_labels(loc: Locale, st: &StorageView) -> (&'static str, &'static str, &'static str) {
    let t = words(loc);
    let (title, confirm) = match (st.known, st.flac_ready_tracks, st.flac_convert_tracks) {
        (true, 1.., 0) => (
            t("Удалить лишние FLAC?", "Remove redundant FLAC?"),
            t("Удалить FLAC", "Remove FLAC"),
        ),
        (true, 0, 1..) => (
            t("Перевести FLAC в Opus?", "Convert FLAC to Opus?"),
            t("Конвертировать в Opus", "Convert to Opus"),
        ),
        _ => (
            t("Заменить FLAC на Opus?", "Replace FLAC with Opus?"),
            t("Заменить на Opus", "Replace with Opus"),
        ),
    };
    (title, t("Оставить", "Keep"), confirm)
}

pub(crate) fn show_purge_dialog(
    ctx: &egui::Context,
    state: &ViewState,
    ask: &mut Option<PurgeAsk>,
    out: &mut Vec<Command>,
) {
    if state.mesh.is_guest() {
        *ask = None;
        return;
    }
    let Some(pending) = ask.as_mut() else { return };
    let st = &state.downloads.storage;
    // A rescan may narrow the original request while the dialog is open.
    if st.known {
        let has_actionable = st.flac_ready_tracks > 0 || st.flac_convert_tracks > 0;
        pending.masters &= st.masters > 0 && has_actionable;
        pending.convert_tracks &=
            st.flac_convert_tracks > 0 || (!pending.masters && st.flac_ready_tracks > 0);
    }
    if st.cleaning_lossless || !(pending.masters || pending.convert_tracks) {
        *ask = None;
        return;
    }
    let loc = state.prefs.resolved_locale();
    let (title, cancel, confirm) = purge_dialog_labels(loc, st);
    let mut open = true;
    let mut action = None;
    let res = Dialog::new("phone-purge-flac", title)
        .icon(Icon::Delete)
        .supporting(purge_dialog_body(loc, st, *pending))
        .show_with(ctx, &mut open, |ui| {
            // Stack the text buttons when the localized actions cannot share a line.
            ui.add_space(24.0);
            let layout = egui::Layout::right_to_left(egui::Align::Center).with_main_wrap(true);
            ui.allocate_ui_with_layout(vec2(ui.available_width(), Size::S.height()), layout, |ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                for (accept, label) in [(true, confirm), (false, cancel)] {
                    let button = Button::new(label)
                        .style(Style::Text)
                        .size(Size::S)
                        .id_salt(("purge", accept));
                    if ui.add(button).clicked() {
                        action = Some(accept);
                    }
                }
            });
        });
    if action == Some(true) {
        out.push(Command::PurgeLossless {
            masters: pending.masters,
            convert_tracks: pending.convert_tracks,
        });
    }
    if action.is_some() || res.dismissed || !open {
        *ask = None;
    }
}

pub(crate) fn purge_dialog_body(loc: Locale, st: &StorageView, _ask: PurgeAsk) -> String {
    let t = words(loc);
    if !st.known {
        return t(
            "Локальные FLAC с готовым Opus будут удалены, остальные сначала переведутся в Opus и проверятся. После замены на этом устройстве останется версия в Opus.",
            "Local FLAC files with verified Opus copies will be removed; others will be converted to Opus and verified first. An Opus copy stays on this device.",
        )
        .to_owned();
    }
    let mut lines = Vec::new();
    for (count, bytes, action) in [
        (
            st.flac_ready_tracks,
            st.flac_ready_bytes,
            t(
                "удалим FLAC, копии в Opus на устройстве уже проверены.",
                "remove FLAC files with verified local Opus copies.",
            ),
        ),
        (
            st.flac_convert_tracks,
            st.flac_convert_bytes,
            t(
                "сначала создадим и проверим копии в Opus, затем удалим FLAC.",
                "encode and verify Opus copies before removing FLAC.",
            ),
        ),
        (
            st.flac_unreplaceable_tracks,
            st.flac_unreplaceable_bytes,
            t(
                "оставим FLAC без замены в Opus нетронутыми.",
                "keep FLAC files without an Opus replacement untouched.",
            ),
        ),
    ] {
        if count > 0 {
            let tracks = tracks_count_in(loc, u64::from(count));
            let size = size_in(loc, bytes);
            lines.push(format!("{tracks} ({size}) — {action}"));
        }
    }
    let retention = if st.flac_remote_backed_up {
        t(
            "Проверенные копии оригиналов на других устройствах останутся.",
            "Verified copies of the originals on your other devices will remain.",
        )
    } else {
        t(
            "После замены на этом устройстве останется версия в Opus.",
            "After replacement, an Opus copy will remain on this device.",
        )
    };
    lines.push(retention.to_owned());
    lines.join("\n")
}

fn update_action(status: &UpdateStatus, loc: Locale) -> Option<(&'static str, Command)> {
    let t = words(loc);
    let check = Command::CheckForUpdates { manual: true };
    match status {
        UpdateStatus::Idle => Some((t("Проверить обновления", "Check for updates"), check)),
        UpdateStatus::UpToDate => Some((t("Проверить снова", "Check again"), check)),
        UpdateStatus::Error(_) => Some((t("Повторить", "Retry"), check)),
        UpdateStatus::Available(offer) => {
            let label = if offer.can_auto_install {
                t("Скачать обновление", "Download update")
            } else {
                t("Открыть страницу релиза", "Open release")
            };
            Some((label, Command::StartUpdateDownload))
        }
        UpdateStatus::ReadyToInstall { .. } => {
            Some((t("Установить", "Install"), Command::InstallReadyUpdate))
        }
        UpdateStatus::Checking | UpdateStatus::Downloading { .. } => None,
    }
}

fn updates(g: &mut Group<'_>, up: &UpdateView, loc: Locale, out: &mut Vec<Command>) {
    let t = words(loc);
    let version = format!("v{}", up.current_version);
    g.row(
        Id::new("set-version"),
        Row::new(t("Версия приложения", "App version"), &version, Kind::Info),
    );
    let status = update_status(up, loc);
    let summary = status
        .strip_prefix(&format!("{version} · "))
        .unwrap_or(&status);
    if let Some((label, cmd)) = update_action(&up.status, loc) {
        if let UpdateStatus::Error(error) = &up.status {
            g.row(
                Id::new("set-update-error"),
                Row::new(summary, error, Kind::Error),
            );
        } else if !matches!(up.status, UpdateStatus::Idle) {
            g.row(
                Id::new("set-update-state"),
                Row::new(summary, "", Kind::Info),
            );
        }
        let external =
            matches!(&up.status, UpdateStatus::Available(offer) if !offer.can_auto_install);
        if g.action(
            "set-sys-update",
            label,
            "",
            if external {
                Kind::External
            } else {
                Kind::Action
            },
        ) {
            out.push(cmd);
        }
    } else {
        let id = Id::new("set-sys-update");
        if let UpdateStatus::Downloading { received, .. } = &up.status {
            let percent = up.status.download_percent();
            let size = if percent.is_some() {
                size_in(loc, *received)
            } else {
                String::new()
            };
            let mut row = Row::new(summary, &size, Kind::Info);
            row.progress = Some(percent.map(|n| f32::from(n) / 100.0));
            g.row(id, row);
        } else {
            g.row(id, Row::new(summary, "", Kind::Loading));
        }
    }
}

fn background_blocker(state: &ViewState, p: &Prefs) -> Option<&'static str> {
    let t = words(p.resolved_locale());
    if p.offline_mode || state.network_offline {
        Some(t(
            "Фоновые задачи приостановлены без сети",
            "Background activity is paused while offline",
        ))
    } else if p.low_bandwidth {
        Some(t(
            "Фоновые задачи приостановлены экономией трафика",
            "Background activity is paused by Data saver",
        ))
    } else if state.network_metered {
        Some(t(
            "Фоновые задачи приостановлены в тарифной сети",
            "Background activity is paused on this metered network",
        ))
    } else {
        None
    }
}

/// Android keeps this folder in private app storage. List regular files only.
fn log_files(dir: &std::path::Path) -> std::io::Result<Vec<(String, u64)>> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_file() {
            files.push((entry.file_name().to_string_lossy().into_owned(), entry.metadata()?.len()));
        }
    }
    files.sort_unstable_by(|a, b| b.0.cmp(&a.0));
    Ok(files)
}

impl Settings {
    fn diagnostics(
        &mut self,
        ui: &mut Ui,
        logs: &LogExportView,
        loc: Locale,
        can_edit: bool,
        out: &mut Vec<Command>,
        page: &mut PageOut,
    ) {
        let s = Theme::get(ui.ctx()).scheme;
        ui.add_space(20.0);
        paragraph(
            ui,
            nikgob_core::i18n::settings_in(loc).g_diagnostics,
            TypeRole::TitleSmall.emphasized(),
            s.primary,
        );
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            let width = (ui.available_width() - 32.0).max(1.0);
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.add_space(16.0);
            ui.vertical(|ui| {
                if !can_edit {
                    ui.disable();
                }
                ui.set_width(width);
                ui.spacing_mut().item_spacing.y = 8.0;
                let mut log_out = Vec::new();
                let copied = nikgob_md3e::screens::phone::PhonePages::diagnostic_logs(
                    ui,
                    logs,
                    loc,
                    &mut self.log_key_draft,
                    &mut log_out,
                    |dir| {
                        self.log_files = log_files(dir).ok();
                        self.log_files.is_some()
                    },
                );
                if can_edit {
                    page.copy_text = copied;
                    out.extend(log_out);
                }
            });
        });
        if let Some(files) = &self.log_files {
            let t = words(loc);
            let mut open = true;
            Dialog::new("set-log-folder", t("Папка логов", "Logs folder"))
                .action(nikgob_core::i18n::common_in(loc).close)
                .show_with(ui.ctx(), &mut open, |ui| {
                    ui.add_space(16.0);
                    if files.is_empty() {
                        ui.label(TypeRole::BodyMedium.style().rich(
                            t("Папка пуста", "The folder is empty"),
                            s.on_surface_variant,
                        ));
                    } else {
                        egui::ScrollArea::vertical()
                            .max_height(ui.ctx().content_rect().height() * 0.45)
                            .show(ui, |ui| {
                                for (name, bytes) in files {
                                    let w = ui.available_width();
                                    let label = settings_text(ui, name, TypeRole::BodyMedium.style(), s.on_surface, w);
                                    ui.label(label);
                                    ui.label(TypeRole::BodySmall.style().rich(size_in(loc, *bytes), s.on_surface_variant));
                                    ui.add_space(8.0);
                                }
                            });
                    }
                });
            if !open {
                self.log_files = None;
            }
        }
    }

    fn system(
        &mut self,
        ui: &mut Ui,
        state: &ViewState,
        p: &Prefs,
        out: &mut Vec<Command>,
        page: &mut PageOut,
    ) {
        let loc = p.resolved_locale();
        let t = words(loc);
        let can_edit = !state.mesh.is_guest();
        if !can_edit {
            self.name_draft = None;
            self.log_key_draft = None;
        }
        group(ui, t("Обновления", "Updates"), |g| {
            updates(g, &state.update, loc, out)
        });
        self.diagnostics(ui, &state.log_export, loc, can_edit, out, page);
        group(ui, t("Профиль", "Profile"), |g| {
            let label = t("Как к тебе обращаться", "Your name");
            let name = if p.user_name.is_empty() {
                t("Не указано", "Not set")
            } else {
                p.user_name.as_str()
            };
            let support = format!(
                "{name}\n{}",
                t(
                    "Имя для приветствия на главной",
                    "Used in the greeting on Home"
                )
            );
            let editing = self.name_draft.is_some();
            if g.action_enabled(
                "set-user-name-row",
                label,
                &support,
                Kind::Disclosure(editing),
                can_edit,
            ) {
                self.name_draft = (!editing).then(|| p.user_name.clone());
            }
            if let Some(draft) = &mut self.name_draft {
                g.field("set-user-name", draft, label, false);
                let save = g.action(
                    "set-user-name-save",
                    t("Сохранить", "Save"),
                    "",
                    Kind::Action,
                );
                let cancel = g.action(
                    "set-user-name-cancel",
                    t("Отмена", "Cancel"),
                    "",
                    Kind::Action,
                );
                if save {
                    let normalized = nikgob_view::user_name(draft);
                    if normalized != p.user_name || p.name_prompt {
                        out.push(Command::SetPref(PrefPatch::UserName(normalized)));
                    }
                }
                if save || cancel {
                    self.name_draft = None;
                }
            }
        });
        group(
            ui,
            t("Настройка приложения", "App setup"),
            |g| {
                if g.action_enabled(
                    "set-sys-onboarding",
                    t("Пройти настройку заново", "Run setup again"),
                    t(
                        "Открыть мастер первого запуска",
                        "Reopen the first-run wizard",
                    ),
                    Kind::Action,
                    can_edit,
                ) {
                    out.push(Command::SetPref(PrefPatch::FirstRun(true)));
                }
            },
        );
        group(
            ui,
            t("Работа в фоне", "Background activity"),
            |g| {
                if g.action(
                    "set-sys-adv-toggle",
                    t("Фоновые задачи", "Background tasks"),
                    t(
                        "Рекомендации, обложки и превью",
                        "Recommendations, covers and previews",
                    ),
                    Kind::Disclosure(self.advanced_open),
                ) {
                    self.advanced_open = !self.advanced_open;
                }
                if self.advanced_open {
                    let blocker = background_blocker(state, p);
                    if let Some(why) = blocker {
                        g.message("set-sys-bg-blocked", why, false);
                    }
                    let enabled = blocker.is_none() && can_edit;
                    if let Some(on) = g.switch(
                        "set-sys-bg-recs",
                        t("Рекомендации", "Recommendations"),
                        t(
                            "Разрешить фоновое обновление рекомендаций",
                            "Allow background recommendation updates",
                        ),
                        p.net_bg_recs,
                        enabled,
                    ) {
                        out.push(Command::SetPref(PrefPatch::NetBgRecs(on)));
                    }
                    if let Some(on) = g.switch(
                        "set-sys-bg-enrich",
                        t("Обложки и тексты", "Covers & lyrics"),
                        t(
                            "Загружать недостающие обложки и тексты",
                            "Fetch missing covers and lyrics",
                        ),
                        p.net_bg_enrichment,
                        enabled,
                    ) {
                        out.push(Command::SetPref(PrefPatch::NetBgEnrichment(on)));
                    }
                    if let Some(on) = g.switch(
                        "set-sys-bg-previews",
                        t("Превью треков", "Track previews"),
                        t(
                            "Разрешить загрузку превью в фоне",
                            "Allow background track previews",
                        ),
                        p.net_bg_previews,
                        enabled,
                    ) {
                        out.push(Command::SetPref(PrefPatch::NetBgPreviews(on)));
                    }
                }
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(service: Service) -> AccountView {
        AccountView {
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
        }
    }

    fn logged_in() -> Account {
        Account::LoggedIn {
            name: "Listener".into(),
            audio: true,
            premium: Some(true),
        }
    }

    struct Phone {
        ctx: egui::Context,
        frame: PageFrame,
        settings: Settings,
        state: ViewState,
        page: PageOut,
        time: f64,
        commands: Vec<Command>,
        shapes: Vec<egui::epaint::ClippedShape>,
    }

    impl Phone {
        fn new(sub: Option<SubPage>, width: f32, height: f32) -> Self {
            let ctx = egui::Context::default();
            let mut fonts = egui::FontDefinitions::default();
            nikgob_md3e::typography::install_fonts(&mut fonts);
            ctx.set_fonts(fonts);
            nikgob_md3e::icons::install(&ctx);
            Theme::default().install(&ctx);
            nikgob_md3e::set_phone(&ctx, true);
            let rect = Rect::from_min_size(egui::Pos2::ZERO, vec2(width, height));
            Self {
                ctx,
                settings: Settings {
                    sub,
                    ..Default::default()
                },
                time: 0.0,
                frame: PageFrame {
                    rect,
                    top: 0.0,
                    bottom_pad: 80.0,
                    reset: false,
                },
                state: ViewState::default(),
                page: PageOut::default(),
                commands: Vec::new(),
                shapes: Vec::new(),
            }
        }

        fn page(sub: SubPage) -> Self {
            Self::new(Some(sub), 360.0, 3200.0)
        }

        fn step(&mut self, events: Vec<egui::Event>) {
            self.time += 0.05;
            let input = egui::RawInput {
                screen_rect: Some(self.frame.rect),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            let mut done = self.ctx.run_ui(input, |root| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(root, |ui| {
                        self.page =
                            self.settings
                                .show(ui, self.frame, &self.state, &mut self.commands);
                    });
            });
            done.textures_delta.clear();
            self.shapes = done.shapes;
        }

        fn texts(&self) -> Vec<&str> {
            self.shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Text(txt) => Some(txt.galley.text()),
                    _ => None,
                })
                .collect()
        }

        fn rect(&self, salt: impl egui::AsId) -> Rect {
            self.ctx
                .read_response(Id::new(&salt))
                .unwrap_or_else(|| panic!("missing {salt:?}"))
                .rect
        }

        fn tap(&mut self, salt: impl egui::AsId) -> Vec<Command> {
            // `end_pass` swaps `this_pass` and `prev_pass`, while `read_response`
            // prefers `this_pass`; run two settle passes so layout changes reach both.
            self.step(Vec::new());
            self.step(Vec::new());
            self.tap_at(self.rect(salt).center())
        }

        fn tap_at(&mut self, pos: egui::Pos2) -> Vec<Command> {
            self.commands.clear();
            self.step(vec![egui::Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                self.step(vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                }]);
            }
            std::mem::take(&mut self.commands)
        }
    }

    #[test]
    fn services_dispatch_logins_toggles_audio_and_logout_from_phone_rows() {
        let mut phone = Phone::page(SubPage::Services);
        phone.state.accounts = PROVIDERS.map(account).to_vec();
        let spotify = Service::Spotify;
        phone.step(Vec::new());
        assert!(phone.ctx.read_response(Id::new("set-sp-client")).is_none());
        assert!(phone.ctx.read_response(Id::new("set-spotify-in")).is_none());
        assert!(phone.tap("set-sp-setup").is_empty());
        assert!(phone.tap("set-spotify-in").is_empty());
        assert!(phone.texts().contains(&SPOTIFY_REDIRECT_URI));
        assert!(phone.tap("set-sp-dash").is_empty());
        assert_eq!(
            phone.page.open_url.as_deref(),
            Some("https://developer.spotify.com/dashboard")
        );
        assert!(phone.tap("set-sp-copy-uri").is_empty());
        assert_eq!(
            phone.page.copy_text.as_deref(),
            Some("http://127.0.0.1:8989/login")
        );
        let copied = phone.time;
        assert!(
            phone
                .settings
                .is_copied_recently(copied + 2.4, CopiedTag::RedirectUri)
        );
        assert!(
            !phone
                .settings
                .is_copied_recently(copied + 2.6, CopiedTag::RedirectUri)
        );
        phone.settings.spotify_client_id = "!".repeat(32);
        assert!(phone.tap("set-spotify-in").is_empty());
        let client_id = "a".repeat(32);
        phone.settings.spotify_client_id = format!("  {client_id} ");
        assert_eq!(
            phone.tap("set-spotify-in"),
            vec![Command::StreamLogin {
                service: spotify,
                input: LoginInput::PersonalApp { client_id },
            }]
        );
        phone.state.prefs.spotify_personal_app = true;
        assert!(phone.tap("set-sp-change-id").is_empty());
        phone.settings.spotify_client_id = "invalid".into();
        assert!(phone.tap("set-sp-edit-cancel").is_empty());
        assert!(phone.settings.spotify_client_id.is_empty());
        assert_eq!(
            phone.tap("set-spotify-in"),
            vec![Command::StreamLogin {
                service: spotify,
                input: LoginInput::Browser
            }]
        );
        assert_eq!(
            phone.tap("set-yt-in"),
            vec![Command::StreamLogin {
                service: Service::Youtube,
                input: LoginInput::Browser
            }]
        );
        #[cfg(not(target_os = "android"))]
        let input = {
            assert!(phone.tap("set-soundcloud-in").is_empty());
            phone.settings.soundcloud_token = "example".into();
            LoginInput::Cookies("example".into())
        };
        #[cfg(target_os = "android")]
        let input = LoginInput::Browser;
        assert_eq!(
            phone.tap("set-soundcloud-in"),
            vec![Command::StreamLogin {
                service: Service::Soundcloud,
                input
            }]
        );
        #[cfg(not(target_os = "android"))]
        assert!(phone.settings.soundcloud_token.is_empty());
        for a in &mut phone.state.accounts {
            a.account = logged_in();
        }
        phone.state.accounts[0].account = Account::LoggedIn {
            name: "Listener".into(),
            audio: false,
            premium: Some(true),
        };
        phone.state.accounts[0].audio_refused_until_hm = Some("14:05".into());
        assert_eq!(
            phone.tap("set-sp-audio"),
            vec![Command::StreamLogin {
                service: spotify,
                input: LoginInput::Playback
            }]
        );
        assert_eq!(
            phone.tap("set-sp-retry-audio"),
            vec![Command::RetryStreamAudio(spotify)]
        );
        for (service, salt, key) in [
            (spotify, "set-svc-sp", "spotify"),
            (Service::Youtube, "set-svc-yt", "yt"),
            (Service::Soundcloud, "set-svc-sc", "soundcloud"),
            (Service::Deezer, "set-svc-dz", "deezer"),
        ] {
            let commands = phone.tap(salt);
            let [Command::SetPref(PrefPatch::Edit { before, after })] = commands.as_slice() else {
                panic!("unexpected identity action {commands:?}");
            };
            for &kind in Service::ALL {
                assert_eq!(
                    after.service_enabled(kind),
                    before.service_enabled(kind) ^ (kind == service)
                );
            }
            if service != Service::Deezer {
                assert_eq!(
                    phone.tap(format!("set-{key}-import")),
                    vec![Command::ImportFromService(service)]
                );
                assert_eq!(
                    phone.tap(format!("set-{key}-out")),
                    vec![Command::StreamLogout(service)]
                );
            } else {
                for action in ["in", "out", "import"] {
                    assert!(
                        phone
                            .ctx
                            .read_response(Id::new(format!("set-{key}-{action}")))
                            .is_none()
                    );
                }
            }
        }
    }

    #[test]
    fn service_prompts_errors_and_cancellation_stay_with_the_provider() {
        let mut phone = Phone::page(SubPage::Services);
        phone.state.accounts = PROVIDERS.map(account).to_vec();
        let url = "https://example.org/signin";
        phone.state.accounts[0].account = Account::LoggingIn(Some(LoginPrompt::DeviceCode {
            url: url.into(),
            code: "1234".into(),
        }));
        phone.state.accounts[1].busy = true;
        phone.state.accounts[2].account =
            Account::LoggingIn(Some(LoginPrompt::OpenUrl(url.into())));
        phone.step(Vec::new());
        assert!(phone.texts().iter().any(|s| s.contains("1234")));
        assert!(phone.ctx.read_response(Id::new("set-yt-wait")).is_some());
        assert!(phone.ctx.read_response(Id::new("set-yt-in")).is_none());
        for key in ["spotify", "soundcloud"] {
            assert!(
                phone
                    .ctx
                    .read_response(Id::new(("set-wait", key)))
                    .is_some()
            );
            assert!(phone.tap(format!("set-{key}-reopen")).is_empty());
            assert_eq!(phone.page.open_url.as_deref(), Some(url));
            assert!(phone.tap(format!("set-{key}-copy-url")).is_empty());
            assert_eq!(phone.page.copy_text.as_deref(), Some(url));
        }
        assert_eq!(
            phone.tap("set-sp-stop"),
            vec![Command::StreamLogout(Service::Spotify)]
        );
        assert_eq!(
            phone.tap("set-yt-cancel"),
            vec![Command::StreamLogout(Service::Youtube)]
        );
        phone.state.accounts[0].account = Account::Failed("Premium".into());
        phone.state.accounts[0].paused_until_hm = Some("14:05".into());
        phone.state.accounts[2].account =
            Account::LoggingIn(Some(LoginPrompt::Window("Sign in here".into())));
        assert_eq!(
            phone.tap("set-sc-cancel"),
            vec![Command::StreamLogout(Service::Soundcloud)]
        );
        assert!(phone.texts().contains(&"Premium"));
        assert!(phone.texts().contains(&"Sign in here"));
        assert!(phone.texts().iter().any(|s| s.contains("14:05")));
    }

    #[test]
    fn a_group_is_round_at_its_ends() {
        assert_eq!((GROUP_END, GROUP_INNER, ROW_GAP), (20.0, 4.0, 2.0));
        assert_eq!(
            row_radii(0, 3).0,
            [GROUP_END, GROUP_END, GROUP_INNER, GROUP_INNER]
        );
        assert_eq!(row_radii(1, 3).0, [GROUP_INNER; 4]);
        assert_eq!(
            row_radii(2, 3).0,
            [GROUP_INNER, GROUP_INNER, GROUP_END, GROUP_END]
        );
        assert_eq!(
            row_radii(0, 2).0,
            [GROUP_END, GROUP_END, GROUP_INNER, GROUP_INNER]
        );
        assert_eq!(
            row_radii(1, 2).0,
            [GROUP_INNER, GROUP_INNER, GROUP_END, GROUP_END]
        );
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
        let frame = PageFrame {
            rect: screen,
            top: 0.0,
            bottom_pad: 0.0,
            reset: false,
        };
        let mut t = 0.0;
        let mut step =
            |events: Vec<egui::Event>, state: &ViewState| -> (Vec<Command>, Option<Vec<Rect>>) {
                t += 0.1;
                let mut out = Vec::new();
                let mut rects = None;
                let mut done = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        time: Some(t),
                        events,
                        ..Default::default()
                    },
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
        let row_rect = ctx
            .read_response(Id::new("set-lang-row"))
            .expect("language row")
            .rect;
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
        let en_idx = LangPref::ALL
            .iter()
            .position(|l| *l == LangPref::En)
            .expect("En option");
        let pick_pos = item_rects[en_idx].center();
        step(vec![egui::Event::PointerMoved(pick_pos)], &state);
        step(Vec::new(), &state);
        let (mut out, _) = step(vec![click(pick_pos, true)], &state);
        out.extend(step(vec![click(pick_pos, false)], &state).0);
        out.extend(step(Vec::new(), &state).0);
        assert!(
            out.contains(&Command::SetPref(PrefPatch::Language(LangPref::En))),
            "{out:?}"
        );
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
        assert_eq!(
            lyrics_scale_edit(1.35, 1.37),
            None,
            "1.37 snaps back to the stored 1.35"
        );
        assert_eq!(
            lyrics_scale_edit(0.85, 0.01),
            Some(0.8),
            "clamped to the slider's range"
        );
        assert_eq!(lyrics_scale_edit(1.2, 2.0), Some(1.4));
    }

    #[test]
    fn lyrics_lead_steps_cleanly_within_range() {
        assert_eq!(step_lyrics_lead(0.20, 1), Some(0.25));
        assert_eq!(step_lyrics_lead(0.20, -1), Some(0.15));
        assert_eq!(step_lyrics_lead(0.05, -1), Some(0.0));
        assert_eq!(step_lyrics_lead(0.50, 1), None);
        assert_eq!(step_lyrics_lead(-0.50, -1), None);
        assert_eq!(format_lyrics_lead(-0.001, Locale::Ru), "0,00 с");
        assert_eq!(format_lyrics_lead(-0.15, Locale::Ru), "−0,15 с");
        assert_eq!(format_lyrics_lead(0.20, Locale::Ru), "+0,20 с");
        assert_eq!(format_lyrics_lead(0.0, Locale::En), "0.00 s");
        assert_eq!(format_lyrics_lead(0.20, Locale::En), "+0.20 s");
        assert_eq!(format_lyrics_lead(-0.15, Locale::En), "−0.15 s");
    }

    /// The phone offers each default size and preserves a custom size.
    #[test]
    fn the_cache_picker_holds_every_size_it_may_show() {
        for loc in Locale::ALL {
            let opts = cache_options_in(loc, Prefs::default().stream_cache_mb);
            assert!(opts.iter().any(|(mb, _)| *mb == 500), "{loc:?}: {opts:?}");
            let opts = cache_options_in(loc, Prefs::first_start().stream_cache_mb);
            assert!(opts.iter().any(|(mb, _)| *mb == 700), "{loc:?}: {opts:?}");
            let mobile_mb = Prefs::first_start_mobile().stream_cache_mb;
            assert_eq!(mobile_mb, 250);
            let opts = cache_options_in(loc, mobile_mb);
            assert_eq!(opts[1].0, mobile_mb);
            assert_eq!(opts[2].0, 500, "no adjacent 256 MB preset");
            assert_eq!(opts[0].0, 0, "«Выкл» first");
            // A size the list does not know is added where it belongs and
            // is the row the picker shows as current.
            let opts = cache_options_in(loc, 640);
            let i = opts
                .iter()
                .position(|(mb, _)| *mb == 640)
                .expect("640 MB has a row");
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
    fn karaoke_cache_picker_includes_off_unlimited_and_custom_sizes() {
        for loc in Locale::ALL {
            let opts = karaoke_cache_options_in(loc, nikgob_view::KARAOKE_CACHE_MB_DEFAULT);
            assert_eq!(opts.first().unwrap().0, nikgob_view::KARAOKE_CACHE_MB_OFF);
            assert_eq!(opts.last().unwrap().0, nikgob_view::KARAOKE_CACHE_MB_UNLIMITED);
            assert!(opts.iter().any(|(mb, _)| *mb == 1024));

            let custom = karaoke_cache_options_in(loc, 8192);
            let idx = custom.iter().position(|(mb, _)| *mb == 8192).expect("8192 MB inserted");
            assert_eq!(custom[idx + 1].0, nikgob_view::KARAOKE_CACHE_MB_UNLIMITED);
            assert!(custom[idx - 1].0 < 8192);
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
        use nikgob_core::mesh_ticket::{RawInviteTicket, RawJoinTicket};

        let invite = RawInviteTicket {
            holder: [7; 32],
            invite: [8; 8],
            secret: [9; 16],
            expires_ms: 2_000_000_000_000,
            addrs: vec!["192.168.1.2:47220".parse().unwrap()],
        };
        let join = RawJoinTicket {
            node_id: [3; 32],
            code: *b"012345",
            expires_ms: invite.expires_ms,
            addrs: invite.addrs.clone(),
            name: Some("Phone".into()),
        };
        for ticket in [invite.encode(), join.encode()] {
            for pasted in [
                ticket.clone(),
                format!("https://music.nikgob.com/pair#{ticket}"),
                format!("nikgob://pair?t={ticket}"),
                format!("nikgobd pair {ticket}"),
            ] {
                assert_eq!(ticket_of(&pasted).as_deref(), Some(ticket.as_str()), "{pasted}");
            }
            assert_eq!(ticket_of(&format!("https://example.org/pair#{ticket}")), None);
        }
        for invalid in [
            "hello",
            "nkm1",
            "nkj1",
            "nkm1018901890189018901890189018901890189",
            "nkm1abcdefg234567hijklmnopqrstuvwxyz234567",
            "nkj1abcdefg234567hijklmnopqrstuvwxyz234567",
        ] {
            assert_eq!(ticket_of(invalid), None);
        }
    }

    fn flac_storage(ready: u32, convert: u32, kept: u32) -> StorageView {
        StorageView {
            known: true,
            flac_ready_tracks: ready,
            flac_ready_bytes: u64::from(ready) * (12 << 20),
            flac_convert_tracks: convert,
            flac_convert_bytes: u64::from(convert) * (16 << 20),
            flac_unreplaceable_tracks: kept,
            flac_unreplaceable_bytes: u64::from(kept) * (20 << 20),
            ..Default::default()
        }
    }

    #[test]
    fn local_flac_purge_dialog_describes_files_and_closes_on_back() {
        let mut phone = Phone::page(SubPage::Storage);
        phone.state.downloads.storage = StorageView {
            known: true,
            library: 5 << 30,
            masters: 14 << 30,
            flac_ready_tracks: 300,
            flac_ready_bytes: 14 << 30,
            flac_convert_tracks: 50,
            flac_convert_bytes: 1 << 30,
            ..Default::default()
        };
        assert!(phone.tap("set-opus-purge").is_empty());
        assert_eq!(
            phone.settings.purge_ask,
            Some(PurgeAsk {
                masters: true,
                convert_tracks: true
            })
        );
        assert!(phone.settings.has_dialog());
        let body = purge_dialog_body(
            Locale::Ru,
            &phone.state.downloads.storage,
            phone.settings.purge_ask.unwrap(),
        );
        assert!(body.contains("300 треков (14 ГБ)"), "{body}");
        assert!(body.contains("50 треков (1 ГБ)"), "{body}");
        assert!(body.contains("на этом устройстве останется версия в Opus"), "{body}");
        phone.settings.close_dialog();
        assert!(!phone.settings.has_dialog());
    }

    #[test]
    fn pending_cleanup_only_narrows_after_a_storage_rescan() {
        let mut phone = Phone::page(SubPage::Storage);
        let st = &mut phone.state.downloads.storage;
        *st = flac_storage(1, 1, 0);
        st.masters = st.flac_ready_bytes;
        phone.settings.purge_ask = Some(local_purge(st));
        st.masters = 0;
        phone.step(Vec::new());
        assert_eq!(
            phone.settings.purge_ask,
            Some(PurgeAsk {
                masters: false,
                convert_tracks: true
            })
        );
        phone.state.downloads.storage = flac_storage(0, 0, 2);
        phone.state.downloads.storage.masters = 40 << 20;
        phone.step(Vec::new());
        assert!(!phone.settings.has_dialog());
        assert!(phone.commands.is_empty());
    }

    #[test]
    fn unreplaceable_flac_is_read_only_and_dismisses_a_stale_request() {
        for (lang, title, hint) in [
            (
                LangPref::Ru,
                "FLAC без Opus-замены не удаляются",
                "100 МБ · 5 треков останутся нетронутыми",
            ),
            (
                LangPref::En,
                "FLAC without Opus alternative kept",
                "100 MB · 5 tracks kept untouched",
            ),
        ] {
            let mut phone = Phone::page(SubPage::Storage);
            phone.state.prefs.language = lang;
            let st = &mut phone.state.downloads.storage;
            *st = flac_storage(0, 0, 5);
            st.masters = st.flac_unreplaceable_bytes;
            assert!(!has_cleanup(st));
            assert_eq!(local_purge(st), PurgeAsk { masters: false, convert_tracks: false });
            phone.settings.purge_ask = Some(PurgeAsk { masters: true, convert_tracks: true });
            phone.step(Vec::new());
            assert!(!phone.settings.has_dialog());
            assert!(phone.commands.is_empty());
            assert!(phone.ctx.read_response(Id::new("set-opus-purge")).is_none());
            let row = phone.ctx.read_response(Id::new("set-opus-kept")).unwrap();
            assert!(!row.sense.senses_click());
            assert!(phone.texts().contains(&title));
            assert!(phone.texts().contains(&hint));
            assert!(phone.tap("set-opus-kept").is_empty());
            assert!(!phone.settings.has_dialog());
        }
    }

    #[test]
    fn cleanup_rows_and_confirmations_describe_only_the_applicable_files() {
        for (lang, ready, convert, title, hint, labels) in [
            (
                LangPref::Ru, 2, 0, "Удалить FLAC (есть Opus)",
                "24 МБ · 2 трека уже в Opus",
                ("Удалить лишние FLAC?", "Оставить", "Удалить FLAC"),
            ),
            (
                LangPref::En, 2, 0, "Remove FLAC (Opus ready)",
                "24 MB · 2 tracks already in Opus",
                ("Remove redundant FLAC?", "Keep", "Remove FLAC"),
            ),
            (
                LangPref::Ru, 0, 3, "Конвертировать FLAC в Opus",
                "48 МБ · сначала создадим Opus, затем удалим FLAC",
                ("Перевести FLAC в Opus?", "Оставить", "Конвертировать в Opus"),
            ),
            (
                LangPref::En, 0, 3, "Convert FLAC to Opus",
                "48 MB · creates Opus first, then removes FLAC",
                ("Convert FLAC to Opus?", "Keep", "Convert to Opus"),
            ),
            (
                LangPref::Ru, 2, 3, "Заменить FLAC на Opus",
                "72 МБ · 2 с Opus, 3 переведём в Opus",
                ("Заменить FLAC на Opus?", "Оставить", "Заменить на Opus"),
            ),
            (
                LangPref::En, 2, 3, "Replace FLAC with Opus",
                "72 MB · 2 with Opus, 3 to convert",
                ("Replace FLAC with Opus?", "Keep", "Replace with Opus"),
            ),
        ] {
            let mut phone = Phone::new(Some(SubPage::Storage), 360.0, 1200.0);
            phone.state.prefs.language = lang;
            let loc = phone.state.prefs.resolved_locale();
            let st = flac_storage(ready, convert, 5);
            assert!(has_cleanup(&st));
            assert_eq!(purge_dialog_labels(loc, &st), labels);
            let body = purge_dialog_body(loc, &st, local_purge(&st));
            let t = words(loc);
            assert_eq!(body.contains(t("2 трека (24 МБ)", "2 tracks (24 MB)")), ready > 0);
            assert_eq!(body.contains(t("3 трека (48 МБ)", "3 tracks (48 MB)")), convert > 0);
            assert!(body.contains(t("5 треков (100 МБ)", "5 tracks (100 MB)")), "{body}");
            phone.state.downloads.storage = st;
            phone.step(Vec::new());
            assert!(phone.texts().contains(&title), "{title}");
            assert!(phone.texts().contains(&hint), "{hint}");
            assert!(phone.ctx.read_response(Id::new("set-opus-kept")).is_none());
            assert!(phone.tap("set-opus-purge").is_empty());
            // Ready files in the library still need a runtime pass without masters.
            assert_eq!(phone.settings.purge_ask, Some(PurgeAsk { masters: false, convert_tracks: true }));
            for _ in 0..12 {
                phone.step(Vec::new());
            }
            for label in [labels.0, labels.1, labels.2] {
                assert!(phone.texts().contains(&label), "{label}");
            }
            let confirm = phone.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Text(txt) if txt.galley.text() == labels.2 => {
                    Some(txt.galley.rect.translate(txt.pos.to_vec2()).center())
                }
                _ => None,
            }).unwrap();
            assert_eq!(
                phone.tap_at(confirm),
                vec![Command::PurgeLossless { masters: false, convert_tracks: true }]
            );
            assert!(!phone.settings.has_dialog());
        }
    }

    #[test]
    fn purge_retention_requires_verified_remote_copies() {
        for loc in Locale::ALL {
            let mut st = flac_storage(1, 2, 3);
            let ask = local_purge(&st);
            let t = words(loc);
            let local = t(
                "После замены на этом устройстве останется версия в Opus.",
                "After replacement, an Opus copy will remain on this device.",
            );
            let remote = t(
                "Проверенные копии оригиналов на других устройствах останутся.",
                "Verified copies of the originals on your other devices will remain.",
            );
            let body = purge_dialog_body(loc, &st, ask);
            assert!(body.ends_with(local), "{body}");
            st.flac_remote_backed_up = true;
            let backed_up = purge_dialog_body(loc, &st, ask);
            assert!(backed_up.ends_with(remote), "{backed_up}");
            assert!(!backed_up.contains(local));
            st.known = false;
            st.flac_convert_tracks = 0;
            let unknown = purge_dialog_body(loc, &st, ask);
            assert!(unknown.contains(t("сначала переведутся в Opus и проверятся", "converted to Opus and verified first")));
            assert_eq!(purge_dialog_labels(loc, &st).2, t("Заменить на Opus", "Replace with Opus"));
            for forbidden in ["ПК", "Raspberry Pi", "других устройствах", "other devices"] {
                assert!(!body.contains(forbidden), "{body}");
                assert!(!unknown.contains(forbidden), "{unknown}");
            }
        }
    }

    #[test]
    fn ready_masters_need_no_conversion_and_cleaning_disables_the_action() {
        let mut phone = Phone::page(SubPage::Storage);
        let st = &mut phone.state.downloads.storage;
        *st = flac_storage(1, 0, 0);
        st.masters = st.flac_ready_bytes;
        let ask = local_purge(st);
        assert_eq!(ask, PurgeAsk { masters: true, convert_tracks: false });
        assert_eq!(cleanup_row(Locale::Ru, st).1, "12 МБ · 1 трек уже в Opus");
        assert_eq!(cleanup_row(Locale::En, st).1, "12 MB · 1 track already in Opus");
        phone.settings.purge_ask = Some(ask);
        st.cleaning_lossless = true;
        assert!(has_cleanup(st));
        phone.step(Vec::new());
        assert!(phone.ctx.read_response(Id::new("set-opus-cleaning")).is_some());
        assert!(phone.ctx.read_response(Id::new("set-opus-purge")).is_none());
        assert!(!phone.settings.has_dialog());
        assert!(phone.commands.is_empty());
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
        state.prefs.language = LangPref::En;
        state.prefs.lyrics_scale = 1.0;
        state.prefs.lyrics_lead = 0.0;

        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(392.0, 1200.0));
        let frame = PageFrame {
            rect: screen,
            top: 0.0,
            bottom_pad: 0.0,
            reset: false,
        };
        let mut t = 0.0;
        let mut step = |events: Vec<egui::Event>| -> (Vec<Command>, Vec<String>) {
            t += 0.05;
            let mut out = Vec::new();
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
                        .show(root, |ui| {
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
        assert!(
            initial_texts.iter().any(|s| s == "100%"),
            "initial scale 100%: {initial_texts:?}"
        );
        assert!(
            initial_texts.iter().any(|s| s == "0.00 s"),
            "initial lead 0.00 s: {initial_texts:?}"
        );

        // Drag the lyrics scale slider toward the right edge WITHOUT releasing.
        let scale_card = ctx
            .read_response(Id::new("set-lyrics-scale"))
            .expect("lyrics scale card")
            .rect;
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
        assert!(
            cmds_dragging.is_empty(),
            "prefs must not spam writes while dragging: {cmds_dragging:?}"
        );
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
        assert_eq!(
            cmds_release.len(),
            1,
            "release commits one pref edit: {cmds_release:?}"
        );
        let (more, after) = step(Vec::new());
        assert!(more.is_empty());
        assert!(after.iter().any(|s| s == "135%" || s == "140%"));

        // Drag the lyrics timing offset slider toward the right WITHOUT releasing.
        let lead_card = ctx
            .read_response(Id::new("set-lyrics-lead"))
            .expect("lyrics lead card")
            .rect;
        let l_start = pos2(lead_card.center().x, lead_card.bottom() - 24.0);
        let l_to = pos2(lead_card.right() - 80.0, lead_card.bottom() - 24.0);
        step(vec![egui::Event::PointerMoved(l_start)]);
        step(vec![egui::Event::PointerButton {
            pos: l_start,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        }]);
        let (lead_drag_cmds, lead_drag_texts) = step(vec![egui::Event::PointerMoved(l_to)]);
        assert!(
            lead_drag_cmds.is_empty(),
            "lead slider must not spam writes while dragging: {lead_drag_cmds:?}"
        );
        assert!(
            lead_drag_texts
                .iter()
                .any(|s| s.starts_with('+') && s.ends_with(" s")),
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
        let frame = PageFrame {
            rect: screen,
            top: 0.0,
            bottom_pad: 0.0,
            reset: false,
        };
        let mut out = Vec::new();
        let mut done = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(0.1),
                ..Default::default()
            },
            |root| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(root, |ui| {
                        settings.show(ui, frame, &state, &mut out);
                    });
            },
        );
        done.textures_delta.clear();
        assert!(
            ctx.read_response(Id::new("set-all")).is_none(),
            "full desktop settings link must be removed on mobile"
        );
        assert!(
            ctx.read_response(Id::new("set-sys-lang")).is_none(),
            "duplicate language picker must be removed from System"
        );
        assert!(
            ctx.read_response(Id::new("set-sys-low-bw")).is_none(),
            "duplicate data saver must be removed from System"
        );
        assert!(
            ctx.read_response(Id::new("set-sys-reduced-motion"))
                .is_none()
        );
        assert!(
            ctx.read_response(Id::new("set-sys-onboarding")).is_some(),
            "onboarding restart link should be present"
        );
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
        let frame = PageFrame {
            rect: screen,
            top: 0.0,
            bottom_pad: 0.0,
            reset: false,
        };
        let mut out = Vec::new();
        let mut done = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(0.1),
                ..Default::default()
            },
            |root| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(root, |ui| {
                        settings.show(ui, frame, &state, &mut out);
                    });
            },
        );
        done.textures_delta.clear();
        assert!(
            ctx.read_response(Id::new("set-cat-spotify")).is_none(),
            "duplicate Spotify root row removed"
        );
        assert!(
            ctx.read_response(Id::new("set-cat-services")).is_some(),
            "single Services root row present"
        );

        settings.open_sub(SubPage::System);
        let mut done = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(0.2),
                ..Default::default()
            },
            |root| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(root, |ui| {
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
        assert!(
            texts.iter().any(|t| t.contains("42%")),
            "System updates row should show live % progress: {texts:?}"
        );
    }

    #[test]
    fn mesh_row_navigates_to_the_devices_tab() {
        let mut phone = Phone::new(None, 360.0, 2400.0);
        assert!(phone.tap("set-cat-mesh").is_empty());
        assert!(phone.texts().contains(&"Mesh"));
        assert_eq!(phone.page.nav, Some(Route::Devices));
        assert!(!phone.settings.is_subpage());
    }

    #[test]
    fn storage_profile_segments_fit_at_304_dp() {
        let phone = Phone::new(None, 360.0, 640.0);
        let m = nikgob_core::i18n::mesh_in(Locale::Ru);
        let labels = [m.profile_library, m.favorites, m.profile_sound_only];
        let bar = Rect::from_min_size(pos2(28.0, 40.0), vec2(304.0, 48.0));
        let mut frame = phone.ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(phone.frame.rect),
                ..Default::default()
            },
            |ui| {
                segmented_bar(ui, "profile", bar, &labels, 0);
            },
        );
        frame.textures_delta.clear();
        let visible: Vec<_> = frame
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(txt) => {
                    assert!(!txt.galley.elided, "{}", txt.galley.text());
                    Some(txt.galley.text())
                }
                _ => None,
            })
            .collect();
        assert_eq!(visible, labels);
    }

    #[test]
    fn mobile_storage_and_system_hide_flac_sources_and_upgrades() {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        nikgob_md3e::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        nikgob_md3e::icons::install(&ctx);
        Theme::default().install(&ctx);

        let mut state = ViewState::default();
        state.prefs.language = nikgob_view::LangPref::En;
        state.downloads.sources = vec![
            nikgob_view::SourceView {
                key: nikgob_view::SourceKey::Qobuz,
                name: "Qobuz".into(),
                available: true,
                status: None,
            },
            nikgob_view::SourceView {
                key: nikgob_view::SourceKey::Tidal,
                name: "Tidal".into(),
                available: true,
                status: None,
            },
        ];
        state.downloads.storage = flac_storage(4, 0, 0);
        state.downloads.storage.masters = 48 << 20;

        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(392.0, 1000.0));
        let frame = PageFrame {
            rect: screen,
            top: 0.0,
            bottom_pad: 0.0,
            reset: false,
        };
        let mut settings = Settings::default();
        settings.open_sub(SubPage::Storage);
        let mut out = Vec::new();
        let mut done = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(0.1),
                ..Default::default()
            },
            |root| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(root, |ui| {
                        settings.show(ui, frame, &state, &mut out);
                    });
            },
        );
        done.textures_delta.clear();
        let storage_texts: Vec<String> = done
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(txt) => Some(txt.galley.text().to_owned()),
                _ => None,
            })
            .collect();
        assert!(
            !storage_texts.iter().any(|t| t == "Qobuz" || t == "Tidal"),
            "FLAC sources must be hidden: {storage_texts:?}"
        );
        assert!(
            ctx.read_response(Id::new("set-opus-only")).is_none(),
            "legacy storage switch must be hidden"
        );
        assert!(
            ctx.read_response(Id::new("set-yt-fallback")).is_none(),
            "fallback switch must be hidden"
        );
        assert!(
            ctx.read_response(Id::new("set-open-wishlist")).is_none(),
            "Wishlist link must be hidden"
        );
        assert!(
            ctx.read_response(Id::new(("set-dl-src", nikgob_view::SourceKey::Qobuz)))
                .is_none()
        );
        assert!(
            ctx.read_response(Id::new("set-opus-purge")).is_some(),
            "verified redundant FLAC files should have a cleanup action"
        );

        let mut sys_settings = Settings::default();
        sys_settings.open_sub(SubPage::System);
        sys_settings.advanced_open = true;
        let mut done_sys = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                time: Some(0.2),
                ..Default::default()
            },
            |root| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(root, |ui| {
                        sys_settings.show(ui, frame, &state, &mut out);
                    });
            },
        );
        done_sys.textures_delta.clear();
        assert!(
            ctx.read_response(Id::new("set-sys-bg-recs")).is_some(),
            "expanded advanced section must render background recs"
        );
        assert!(
            ctx.read_response(Id::new("set-sys-bg-upgrades")).is_none(),
            "background quality upgrades switch must be hidden"
        );
    }

    #[test]
    fn root_ia_order_2dp_gaps_and_language_visible_on_initial_viewport() {
        for lang in [LangPref::Ru, LangPref::En] {
            let mut phone = Phone::new(None, 392.0, 852.0);
            phone.state.prefs.language = lang;
            phone.step(Vec::new());

            let services = phone.rect("set-cat-services");
            let sound = phone.rect("set-cat-sound");
            let library = phone.rect("set-cat-library");
            let offline = phone.rect("set-root-offline");
            let low_bw = phone.rect("set-root-low-bw");
            let lang_row = phone.rect("set-lang-row");
            let player = phone.rect("set-cat-player");
            let lyrics = phone.rect("set-cat-lyrics");
            let mesh = phone.rect("set-cat-mesh");
            let storage = phone.rect("set-cat-storage");
            let system = phone.rect("set-cat-system");

            assert!(
                services.bottom() < sound.top(),
                "{lang:?}: Services precedes Sound"
            );
            assert!(
                sound.bottom() < library.top(),
                "{lang:?}: Sound precedes Library"
            );
            assert!(
                library.bottom() < offline.top(),
                "{lang:?}: Library in Music precedes Network"
            );
            assert!(
                offline.bottom() < low_bw.top(),
                "{lang:?}: Offline precedes Data saver"
            );
            assert!(
                low_bw.bottom() < lang_row.top(),
                "{lang:?}: Network precedes Appearance"
            );
            assert!(
                lang_row.bottom() < player.top(),
                "{lang:?}: Language precedes Theme & player"
            );
            assert!(
                player.bottom() < lyrics.top(),
                "{lang:?}: Theme & player precedes Lyrics"
            );
            assert!(
                lyrics.bottom() < mesh.top(),
                "{lang:?}: Appearance precedes Devices & data"
            );
            assert!(
                mesh.bottom() < storage.top(),
                "{lang:?}: Mesh precedes Storage"
            );
            assert!(
                storage.bottom() < system.top(),
                "{lang:?}: Storage precedes System"
            );

            assert!(
                (sound.top() - services.bottom() - ROW_GAP).abs() < 0.5,
                "{lang:?}: 2dp gap in Music"
            );
            assert!(
                (library.top() - sound.bottom() - ROW_GAP).abs() < 0.5,
                "{lang:?}: 2dp gap in Music"
            );
            assert!(
                (low_bw.top() - offline.bottom() - ROW_GAP).abs() < 0.5,
                "{lang:?}: 2dp gap in Network"
            );
            assert!(
                (player.top() - lang_row.bottom() - ROW_GAP).abs() < 0.5,
                "{lang:?}: 2dp gap in Appearance"
            );
            assert!(
                (storage.top() - mesh.bottom() - ROW_GAP).abs() < 0.5,
                "{lang:?}: 2dp gap in Devices & data"
            );

            assert!(
                lang_row.center().y < 760.0,
                "{lang:?}: Language row must stay inside initial 392x852 viewport (y={})",
                lang_row.center().y
            );
            assert!(services.height() >= ROW_H && lang_row.height() >= ROW_H);
            assert!(
                phone.texts().iter().any(|t| t.contains("NikGob")),
                "{lang:?}: root keeps Made by NikGob footer"
            );
        }
    }

    #[test]
    fn live_subtitles_cover_states_in_ru_and_en() {
        for lang in [LangPref::Ru, LangPref::En] {
            let mut state = ViewState::default();
            state.prefs.language = lang;
            let loc = state.prefs.resolved_locale();
            state.prefs.crossfade_s = 4.0;
            state.prefs.normalization_mode = NormalizationMode::Album;
            state.prefs.eq_on = true;
            state.prefs.eq_gains = [1.0; nikgob_view::EQ_BANDS];
            let s = sound_subtitle(&state.prefs, false);
            assert!(s.contains('4') && s.contains("EQ"), "{lang:?}: {s}");
            assert_ne!(sound_subtitle(&state.prefs, true), s);

            state.network_metered = true;
            assert!(!saver_subtitle(&state.prefs, false, true).is_empty());
            assert_ne!(
                saver_subtitle(&state.prefs, false, true),
                saver_subtitle(&state.prefs, false, false)
            );

            state.prefs.lyrics_style = 3;
            assert!(lyrics_subtitle(&state.prefs).contains("100%"));

            state.prefs.scheme_variant = 5;
            let mono = look_subtitle(&state.prefs, true, true);
            assert!(
                !mono.contains("обложки") && !mono.contains("Cover colors"),
                "{mono}"
            );

            state.downloads.storage.known = true;
            state.downloads.storage.library = 2 << 30;
            state.stream_cache_bytes = 64 << 20;
            let st = storage_subtitle(&state, &state.prefs);
            assert!(st.contains("Opus"), "{lang:?}: {st}");

            state.update.current_version = "0.2.3".into();
            for status in [
                UpdateStatus::Idle,
                UpdateStatus::Checking,
                UpdateStatus::UpToDate,
                UpdateStatus::Error("net".into()),
                UpdateStatus::Downloading {
                    version: "0.2.4".into(),
                    received: 50,
                    total: None,
                },
                UpdateStatus::ReadyToInstall {
                    version: "0.2.4".into(),
                    file_path: Default::default(),
                    html_url: String::new(),
                },
            ] {
                state.update.status = status;
                assert!(!update_status(&state.update, loc).is_empty());
            }
        }
    }

    #[test]
    fn zero_elision_at_360dp_in_ru_and_en() {
        let pages = [
            None,
            Some(SubPage::Services),
            Some(SubPage::Sound),
            Some(SubPage::Library),
            Some(SubPage::PlayerLook),
            Some(SubPage::Lyrics),
            Some(SubPage::System),
        ];
        for lang in [LangPref::Ru, LangPref::En] {
            let storage_cases = [(21, 0, 0), (0, 3, 0), (2, 3, 5), (0, 0, 11)]
                .map(|counts| (Some(SubPage::Storage), counts));
            for (sub, (ready, convert, kept)) in pages.into_iter().map(|sub| (sub, (2, 0, 0))).chain(storage_cases) {
                let mut phone = Phone::new(sub, 360.0, 2400.0);
                phone.state.prefs.language = lang;
                phone.state.accounts = PROVIDERS.map(account).to_vec();
                phone.state.mesh.enabled = true;
                phone.state.mesh.running = true;
                phone.state.mesh.paired = true;
                phone.state.downloads.storage = flac_storage(ready, convert, kept);
                phone.state.downloads.storage.masters = 24 << 20;
                phone.settings.advanced_open = true;
                phone.step(Vec::new());
                let elided: Vec<_> = phone
                    .shapes
                    .iter()
                    .filter_map(|s| match &s.shape {
                        egui::Shape::Text(txt) if txt.galley.elided || txt.galley.text().contains('…') => Some(txt.galley.text()),
                        _ => None,
                    })
                    .collect();
                assert!(
                    elided.is_empty(),
                    "{lang:?} {sub:?} ({ready}, {convert}, {kept}) elided text at 360dp: {elided:?}"
                );
            }
        }
    }

    fn assert_phone_texts_fit(phone: &Phone, width: f32, context: &str) {
        for shape in &phone.shapes {
            if let egui::Shape::Text(txt) = &shape.shape {
                assert!(
                    !txt.galley.elided && !txt.galley.text().contains('…'),
                    "{context}: elided {:?}",
                    txt.galley.text()
                );
                let right = txt.pos.x + txt.galley.rect.right();
                assert!(right <= width + 0.5, "{context}: {:?} overflows at {right}", txt.galley.text());
            }
        }
    }

    #[test]
    fn storage_and_lyrics_fit_at_320_360_and_392_in_both_locales() {
        for lang in [LangPref::Ru, LangPref::En] {
            for width in [320.0, 360.0, 392.0] {
                for (saved, cleaning, empty) in [
                    (0_u64, false, true),
                    (0, false, false),
                    (80 << 20, false, false),
                    (120 << 20, false, false),
                    (80 << 20, true, false),
                ] {
                    let mut phone = Phone::new(Some(SubPage::Storage), width, 3200.0);
                    phone.state.prefs.language = lang;
                    {
                        let st = &mut phone.state.downloads.storage;
                        st.known = true;
                        st.library = 40 << 30;
                        st.masters = 10 << 30;
                        st.disks.push(nikgob_view::DiskSpace {
                            name: String::new(),
                            free: 62 << 30,
                            total: 128 << 30,
                        });
                        st.caches.known = true;
                        st.caches.covers_bytes = 64 << 20;
                        st.caches.db_bytes = 96 << 20;
                        st.caches.logs_bytes = 12 << 20;
                        st.caches.db_reclaimable_bytes = 2 << 20;
                        st.caches.logs_clearable_bytes = 6 << 20;
                        st.caches.temp_bytes = 20 << 20;
                        st.caches.cleaning = cleaning;
                        st.caches.models_bytes = 2 << 30;
                        if empty {
                            st.library = 0;
                            st.masters = 0;
                            st.disks.clear();
                            st.caches = Default::default();
                            st.caches.known = true;
                        }
                    }
                    phone.state.stream_cache_bytes = if empty { 0 } else { 240 << 20 };
                    phone.state.karaoke.available = !empty;
                    phone.state.karaoke.cache_bytes = if empty { 0 } else { 120 << 20 };
                    phone.state.karaoke.saved_bytes = if empty { 0 } else { saved };
                    phone.state.karaoke.cache_entries = if empty { 0 } else { 12 };
                    phone.step(Vec::new());
                    assert_phone_texts_fit(
                        &phone,
                        width,
                        &format!("{lang:?} {width} storage empty={empty} saved={saved} cleaning={cleaning}"),
                    );
                    let texts = phone.texts();
                    let loc = phone.state.prefs.resolved_locale();
                    let st = storage_in(loc);
                    assert!(!texts.contains(&st.cat_models));
                    for (label, bytes) in [
                        (st.seg_music, 50_u64 << 30),
                        (st.seg_streams, 240 << 20),
                        (st.seg_karaoke, 120 << 20),
                        (st.seg_covers, 64 << 20),
                        (st.seg_db_logs, 108 << 20),
                        (st.seg_temp, 20 << 20),
                    ] {
                        let entry = format!("{label} {}", size_in(loc, if empty { 0 } else { bytes }));
                        assert_eq!(texts.contains(&entry.as_str()), !empty, "{lang:?} {width} {entry}");
                    }
                    let has_karaoke_action = phone
                        .ctx
                        .read_response(Id::new("set-storage-clear-karaoke"))
                        .is_some();
                    assert_eq!(has_karaoke_action, !empty && saved < (120 << 20));
                    if !empty {
                        let card = phone.rect("set-storage-db");
                        let button = phone.rect("set-storage-optimize-db");
                        assert!(card.contains_rect(button), "{lang:?} {width} {card:?} {button:?}");
                        assert!(texts.contains(&st.action_optimize));
                    }

                    let mut lyrics = Phone::new(Some(SubPage::Lyrics), width, 3200.0);
                    lyrics.state = phone.state.clone();
                    lyrics.step(Vec::new());
                    assert_phone_texts_fit(&lyrics, width, &format!("{lang:?} {width} lyrics"));
                }
            }
        }
    }

    #[test]
    fn storage_actions_use_safe_commands_and_label_single_category_actions() {
        let mut phone = Phone::page(SubPage::Storage);
        phone.state.prefs.language = LangPref::En;
        phone.state.downloads.storage.known = true;
        phone.state.downloads.storage.caches.known = true;
        phone.state.stream_cache_bytes = 120 << 20;
        phone.state.karaoke.available = true;
        phone.state.karaoke.cache_bytes = 120 << 20;
        phone.state.karaoke.saved_bytes = 40 << 20;
        phone.state.karaoke.cache_entries = 12;
        assert_eq!(
            phone.tap("set-storage-clear-all"),
            vec![Command::CleanStorage(StorageCleanup::AllCaches)]
        );

        let mut karaoke_phone = Phone::page(SubPage::Storage);
        karaoke_phone.state.prefs.language = LangPref::En;
        karaoke_phone.state.downloads.storage.known = true;
        karaoke_phone.state.downloads.storage.caches.known = true;
        karaoke_phone.state.stream_cache_bytes = 120 << 20;
        karaoke_phone.state.karaoke.available = true;
        karaoke_phone.state.karaoke.cache_bytes = 120 << 20;
        karaoke_phone.state.karaoke.saved_bytes = 40 << 20;
        karaoke_phone.state.karaoke.cache_entries = 12;
        let karaoke = karaoke_phone.tap("set-storage-clear-karaoke");
        assert_eq!(
            karaoke,
            vec![Command::CleanStorage(StorageCleanup::KaraokeUnsaved)]
        );
        assert!(!karaoke.iter().any(|command| matches!(command, &Command::KaraokeClearCache)));

        for (lang, clear, optimize) in [
            (LangPref::Ru, "Очистить", "Оптимизировать"),
            (LangPref::En, "Clear", "Optimize"),
        ] {
            let mut one = Phone::new(Some(SubPage::Storage), 320.0, 3200.0);
            one.state.prefs.language = lang;
            one.state.downloads.storage.known = true;
            one.state.downloads.storage.caches.known = true;
            one.state.downloads.storage.caches.db_bytes = 96 << 20;
            one.state.stream_cache_bytes = 120 << 20;
            one.step(Vec::new());
            let loc = one.state.prefs.resolved_locale();
            let texts = one.texts();
            assert!(texts.contains(&clear));
            assert!(!texts.contains(&optimize));
            assert!(!texts.iter().any(|text| text.contains(storage_in(loc).db_reclaim_detail)));
            assert_eq!(one.tap("set-storage-clear-streams"), vec![Command::ClearStreamCache]);
            assert!(one.tap("set-storage-clear-streams").is_empty(), "pending cleanup");

            let mut db = Phone::new(Some(SubPage::Storage), 320.0, 3200.0);
            db.state.prefs.language = lang;
            let storage = &mut db.state.downloads.storage;
            storage.known = true;
            storage.caches.known = true;
            storage.caches.db_bytes = 96 << 20;
            storage.caches.logs_bytes = 12 << 20;
            storage.caches.db_reclaimable_bytes = 2 << 20;
            storage.caches.logs_clearable_bytes = 6 << 20;
            storage.caches.refreshing = true;
            db.step(Vec::new());
            let texts = db.texts();
            assert!(texts.contains(&optimize));
            assert!(!texts.contains(&clear));
            let detail = nikgob_core::i18n::storage::fmt_db_reclaim_in(loc, &size_in(loc, 8 << 20));
            assert!(texts.iter().any(|text| text.ends_with(&detail)));
            assert!(db.tap("set-storage-optimize-db").is_empty(), "refresh in progress");
            db.state.downloads.storage.caches.refreshing = false;
            assert_eq!(
                db.tap("set-storage-optimize-db"),
                vec![Command::CleanStorage(StorageCleanup::DatabaseAndLogs)]
            );
        }
    }

    #[test]
    fn lyrics_karaoke_storage_link_returns_to_lyrics() {
        let mut phone = Phone::page(SubPage::Lyrics);
        phone.state.karaoke.available = true;
        phone.state.karaoke.cache_bytes = 120 << 20;
        phone.state.karaoke.cache_entries = 12;
        assert!(phone.tap("set-lyrics-karaoke-storage").is_empty());
        assert_eq!(phone.settings.sub, Some(SubPage::Storage));
        assert_eq!(phone.settings.return_to, Some(SubPage::Lyrics));
        assert!(phone.settings.close_sub());
        assert_eq!(phone.settings.sub, Some(SubPage::Lyrics));
        assert!(phone.settings.close_sub());
        assert_eq!(phone.settings.sub, None);
    }

    #[test]
    fn pending_edits_bitrate_options_and_profile_name_editor() {
        let mut settings = Settings::default();
        let runtime = Prefs::default();
        let cmd1 = Command::SetPref(PrefPatch::OfflineMode(true));
        let cmd2 = Command::SetPref(PrefPatch::LowBandwidth(true));
        settings.remember(runtime.clone(), &[cmd1, cmd2], 1.0);
        let shown = settings.shown_prefs(&runtime, 2.0);
        assert!(
            shown.offline_mode && shown.low_bandwidth,
            "both pending edits stay overlaid before runtime ack"
        );
        let expired = settings.shown_prefs(&runtime, 5.0);
        assert!(
            !expired.offline_mode && !expired.low_bandwidth,
            "pending edits expire after 3s"
        );

        let opts = bitrate_options(Locale::En, 144);
        assert!(
            opts.iter().any(|(v, _)| *v == 144),
            "nonstandard Opus bitrate stays selectable: {opts:?}"
        );

        let mut phone = Phone::page(SubPage::System);
        assert!(phone.tap("set-user-name-row").is_empty());
        phone.settings.name_draft = Some("  Nik   Gob  ".into());
        assert_eq!(
            phone.tap("set-user-name-save"),
            vec![Command::SetPref(PrefPatch::UserName("Nik Gob".into()))]
        );
        assert!(phone.settings.name_draft.is_none());
    }

    impl Phone {
        fn tap_log(&mut self, row: &str, action: &str) -> Vec<Command> {
            self.step(Vec::new());
            self.step(Vec::new());
            let id = Id::new(row).with(Id::new(action));
            let hit = self.ctx.read_response(id).unwrap_or_else(|| panic!("missing {action}"));
            self.tap_at(hit.rect.center())
        }

        fn check_log_layout(&self) {
            for shape in &self.shapes {
                if let egui::Shape::Text(txt) = &shape.shape {
                    let text = txt.galley.text();
                    assert!(!txt.galley.elided && !text.contains('…'), "elided {text:?}");
                    assert!(txt.pos.x + txt.galley.rect.right() <= self.frame.rect.right() + 0.5, "overflow {text:?}");
                }
            }
        }
    }

    #[test]
    fn diagnostics_section_uploads_saves_and_edits_key() {
        use nikgob_view::LogExportStatus;

        for lang in [LangPref::Ru, LangPref::En] {
            let mut phone = Phone::page(SubPage::System);
            phone.state.prefs.language = lang;
            let st = settings_tabs_in(phone.state.prefs.resolved_locale());
            assert!(phone.tap_log("log-actions", "set-logs-upload").is_empty());
            assert!(phone.texts().contains(&st.logs_key_not_set));
            assert!(phone.texts().contains(&st.logs_key_help));
            assert!(phone.settings.log_key_draft.is_some());
            phone.check_log_layout();
            phone.settings.log_key_draft = Some("   ".into());
            assert!(phone.tap_log("log-key-actions", "set-logs-key-save").is_empty());
            assert!(phone.settings.log_key_draft.is_some());
            assert!(phone.tap_log("log-actions", "set-logs-key-toggle").is_empty());
            assert!(phone.settings.log_key_draft.is_none());
            assert_eq!(phone.tap_log("log-actions", "set-logs-save"), vec![Command::ExportLogsSave(None)]);
            phone.state.log_export.status = LogExportStatus::Working;
            assert!(phone.tap_log("log-actions", "set-logs-save").is_empty());
            assert!(phone.texts().contains(&st.logs_saving));
            phone.state.log_export.status = LogExportStatus::Idle;

            assert!(phone.tap_log("log-actions", "set-logs-key-toggle").is_empty());
            assert!(phone.settings.log_key_draft.is_some());
            phone.settings.log_key_draft = Some("  my-upload-key  ".into());
            assert_eq!(
                phone.tap_log("log-key-actions", "set-logs-key-save"),
                vec![Command::SetLogUploadKey("my-upload-key".into())]
            );
            assert!(phone.settings.log_key_draft.is_none());

            phone.state.log_export.has_key = true;
            assert_eq!(phone.tap_log("log-actions", "set-logs-upload"), vec![Command::ExportLogsUpload]);
            assert!(phone.texts().contains(&st.logs_key_saved));
            phone.state.log_export.status = LogExportStatus::Working;
            assert!(phone.tap_log("log-actions", "set-logs-upload").is_empty());
            assert!(phone.texts().contains(&st.logs_uploading));
            phone.state.log_export.status = LogExportStatus::Idle;
            assert!(phone.tap_log("log-actions", "set-logs-key-toggle").is_empty());
            assert_eq!(
                phone.tap_log("log-key-actions", "set-logs-key-clear"),
                vec![Command::SetLogUploadKey(String::new())]
            );
            assert!(phone.settings.log_key_draft.is_none());
        }
    }

    #[test]
    fn diagnostic_results_copy_once_and_dismiss_without_elision() {
        use nikgob_view::LogExportStatus;

        for lang in [LangPref::Ru, LangPref::En] {
            let mut phone = Phone::page(SubPage::System);
            phone.state.prefs.language = lang;
            phone.state.log_export.log_dir = Some("logs".into());
            let st = settings_tabs_in(phone.state.prefs.resolved_locale());
            phone.step(Vec::new());
            assert!(phone.texts().contains(&st.open_folder));
            for url in ["https://share.nikgob.com/ab12cd34", "https://share.nikgob.com/ef56gh78"] {
                phone.state.log_export.status = LogExportStatus::Uploaded {
                    url: url.into(),
                    bytes: 10 * 1024 * 1024,
                    truncated: true,
                };
                phone.step(Vec::new());
                assert_eq!(phone.page.copy_text.as_deref(), Some(url));
                assert!(phone.texts().contains(&st.logs_link_copied));
                assert!(phone.texts().contains(&url));
                phone.check_log_layout();
                phone.step(Vec::new());
                assert_eq!(phone.page.copy_text, None);
                assert!(phone.tap_log("log-result", "set-logs-copy-url").is_empty());
                assert_eq!(phone.page.copy_text.as_deref(), Some(url));
                assert!(phone.tap_log("log-result", "set-logs-close").is_empty());
                phone.step(Vec::new());
                assert!(!phone.texts().contains(&url));
                assert_eq!(phone.page.copy_text, None);
            }

            let path = "/data/user/0/com.nikgob.music/files/logs/music-nikgob-log-20261222-230501.log";
            let error = "Invalid upload key";
            for (status, title, detail) in [
                (LogExportStatus::Saved { path: path.into(), bytes: 4096, truncated: true }, st.logs_saved, path),
                (LogExportStatus::Error(error.into()), error, error),
            ] {
                phone.state.log_export.status = status.clone();
                phone.step(Vec::new());
                assert!(phone.texts().contains(&title));
                assert!(phone.texts().contains(&detail));
                phone.check_log_layout();
                assert!(phone.tap_log("log-result", "set-logs-close").is_empty());
                phone.step(Vec::new());
                assert!(!phone.texts().contains(&title));
                phone.state.log_export.status = LogExportStatus::Working;
                phone.step(Vec::new());
                phone.state.log_export.status = status;
                phone.step(Vec::new());
                assert!(phone.texts().contains(&title));
                assert_eq!(phone.page.copy_text, None);
            }
        }
    }

    #[test]
    fn phone_log_folder_lists_regular_files_and_closes_on_back() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("player.log"), b"log").unwrap();
        std::fs::create_dir(dir.path().join("archive")).unwrap();
        let mut phone = Phone::page(SubPage::System);
        phone.state.log_export.log_dir = Some(dir.path().into());
        assert!(phone.tap_log("log-actions", "set-logs-folder").is_empty());
        assert_eq!(phone.settings.log_files, Some(vec![("player.log".into(), 3)]));
        assert!(phone.settings.has_dialog());
        phone.settings.close_dialog();
        assert!(!phone.settings.has_dialog());
    }

    #[test]
    fn mcp_clients_section_lists_tokens_and_emits_revoke_and_restore() {
        use nikgob_view::ApiPreset;

        for lang in [LangPref::Ru, LangPref::En] {
            let mut phone = Phone::new(None, 360.0, 2400.0);
            phone.state.prefs.language = lang;
            let loc = phone.state.prefs.resolved_locale();
            let scr = screens_in(loc);
            let st = settings_tabs_in(loc);
            let now_ms = nikgob_md3e::screens::mcp_pair_dialog::wall_ms();

            // Non-MCP tokens must not show the MCP clients section.
            phone.state.api.tokens = vec![ApiTokenView {
                id: "tv-1".into(),
                name: "LG OLED".into(),
                preset: ApiPreset::Control,
                actor: ApiActor::Guest,
                created_ms: now_ms - 120_000,
                last_used_ms: None,
                revoked: false,
                hash: String::new(),
            }];
            phone.step(Vec::new());
            assert!(!phone.texts().contains(&scr.mcp_clients));

            // Add an Owner MCP client (used 5 min ago) and a Guest MCP client (connected 1 min ago).
            phone.state.api.tokens.push(ApiTokenView {
                id: "mcp-1".into(),
                name: "MCP: Claude Desktop".into(),
                preset: ApiPreset::Full,
                actor: ApiActor::Agent,
                created_ms: now_ms - 600_000,
                last_used_ms: Some(now_ms - 5 * 60_000),
                revoked: false,
                hash: String::new(),
            });
            phone.state.api.tokens.push(ApiTokenView {
                id: "mcp-2".into(),
                name: "mcp: Cursor".into(),
                preset: ApiPreset::Control,
                actor: ApiActor::Guest,
                created_ms: now_ms - 60_000,
                last_used_ms: None,
                revoked: false,
                hash: String::new(),
            });
            phone.step(Vec::new());
            phone.step(Vec::new());
            phone.check_log_layout();

            let texts = phone.texts();
            assert!(texts.contains(&scr.mcp_clients));
            assert!(texts.contains(&"Claude Desktop"));
            assert!(texts.contains(&"Cursor"));
            assert!(!texts.contains(&"MCP: Claude Desktop"));
            assert!(!texts.contains(&"LG OLED"));
            assert!(texts.iter().any(|t| t.contains(preset_label_in(ApiPreset::Full, loc)) && t.contains(scr.mcp_last_used)));
            assert!(texts.iter().any(|t| t.contains(actor_label_in(ApiActor::Guest, loc)) && t.contains(scr.mcp_created)));
            assert!(texts.contains(&st.revoke));

            // Tap Revoke on mcp-1 -> emits ApiRevokeToken("mcp-1").
            let revoke_id = Id::new(("set-mcp-actions", "mcp-1")).with(Id::new("action"));
            let revoke_rect = phone.ctx.read_response(revoke_id).expect("mcp-1 revoke button").rect;
            assert_eq!(
                phone.tap_at(revoke_rect.center()),
                vec![Command::ApiRevokeToken("mcp-1".into())]
            );

            // Once revoked, the row shows the revoked status and Restore action.
            phone.state.api.tokens[1].revoked = true;
            phone.step(Vec::new());
            phone.step(Vec::new());
            phone.check_log_layout();
            let texts = phone.texts();
            assert!(texts.iter().any(|t| t.contains(scr.mcp_revoked)));
            assert!(texts.contains(&st.restore));

            let restore_rect = phone.ctx.read_response(revoke_id).expect("mcp-1 restore button").rect;
            assert_eq!(
                phone.tap_at(restore_rect.center()),
                vec![Command::ApiRestoreToken("mcp-1".into())]
            );
        }
    }

    #[test]
    fn lyrics_scale_touch_scrolls_vertically_and_commits_only_a_sideways_edit() {
        use crate::gesture::touch_test::{button, context, frame};
        use egui::Event::PointerMoved;

        for vertical in [true, false] {
            let ctx = context();
            let mut settings = Settings::default();
            settings.open_sub(SubPage::Lyrics);
            let mut state = ViewState::default();
            state.prefs.language = LangPref::En;
            state.prefs.lyrics_scale = 0.8;
            let mut step = |events| frame(&ctx, events, |ui| {
                let mut out = vec![];
                let page = PageFrame {
                    rect: ui.max_rect(),
                    top: 0.0,
                    bottom_pad: 360.0,
                    reset: false,
                };
                let edge = crate::gesture::edge_back(ui.ctx(), page.rect, Id::new("edge"), true);
                assert_eq!(edge, crate::gesture::EdgeSwipe::default());
                settings.show(ui, page, &state, &mut out);
                out
            });
            step(vec![]);
            step(vec![]);
            let card = || ctx.read_response(Id::new("set-lyrics-scale")).unwrap().rect;
            let initial = card();
            let start = pos2(initial.left() + 5.0, initial.bottom() - 34.0);
            assert!(ctx.content_rect().contains(start));
            assert!(step(button(start, true)).is_empty());
            if vertical {
                let end = start - vec2(3.0, 100.0);
                assert!(step(vec![PointerMoved(start - vec2(1.0, 16.0))]).is_empty());
                assert!(step(vec![PointerMoved(end)]).is_empty());
                assert!(step(button(end, false)).is_empty());
                assert!(step(vec![]).is_empty());
                assert!(card().top() < initial.top() - 50.0);
            } else {
                let end = start + vec2(280.0, -32.0);
                assert!(step(vec![PointerMoved(end)]).is_empty());
                let out = step(button(end, false));
                assert!(matches!(out.as_slice(), [Command::SetPref(PrefPatch::Edit { before, after })]
                    if before.lyrics_scale == 0.8 && after.lyrics_scale > 1.2));
                assert!(step(vec![]).is_empty());
                assert_eq!(card().top(), initial.top());
            }
        }
    }

    #[test]
    fn lyrics_lead_step_buttons_never_overlap_slider_overhang() {
        use crate::gesture::touch_test::{button, context, frame};
        use egui::Event::PointerMoved;

        let ctx = context();
        let mut settings = Settings::default();
        settings.open_sub(SubPage::Lyrics);
        let mut state = ViewState::default();
        state.prefs.language = LangPref::En;
        state.prefs.lyrics_lead = 0.0;
        let mut step = |events| frame(&ctx, events, |ui| {
            let mut out = vec![];
            let page = PageFrame {
                rect: ui.max_rect(),
                top: 0.0,
                bottom_pad: 360.0,
                reset: false,
            };
            settings.show(ui, page, &state, &mut out);
            (out, nikgob_md3e::is_control_drag(ui.ctx()))
        });
        step(vec![]);
        step(vec![]);
        let lead = Id::new("set-lyrics-lead");
        let minus = ctx.read_response(lead.with("minus")).unwrap().rect;
        let plus = ctx.read_response(lead.with("plus")).unwrap().rect;

        // Horizontal drag starting on the inner edge of `−` must not grab the slider.
        let inner_minus = pos2(minus.right() - 2.0, minus.center().y);
        assert_eq!(step(button(inner_minus, true)), (vec![], false));
        assert_eq!(step(vec![PointerMoved(inner_minus + vec2(80.0, 0.0))]), (vec![], false));
        assert_eq!(step(button(inner_minus + vec2(80.0, 0.0), false)), (vec![], false));

        // Horizontal drag starting on the inner edge of `+` must not grab the slider.
        let inner_plus = pos2(plus.left() + 2.0, plus.center().y);
        assert_eq!(step(button(inner_plus, true)), (vec![], false));
        assert_eq!(step(vec![PointerMoved(inner_plus - vec2(80.0, 0.0))]), (vec![], false));
        assert_eq!(step(button(inner_plus - vec2(80.0, 0.0), false)), (vec![], false));

        // Grabbing inside the 6 dp gap overhang (outside `−`) still drags and commits.
        let overhang = pos2(minus.right() + 4.0, minus.center().y);
        assert_eq!(step(button(overhang, true)), (vec![], false));
        let (drag_out, claimed) = step(vec![PointerMoved(overhang + vec2(180.0, 0.0))]);
        assert!(drag_out.is_empty() && claimed);
        let (commit_out, _) = step(button(overhang + vec2(180.0, 0.0), false));
        assert!(matches!(commit_out.as_slice(), [Command::SetPref(PrefPatch::LyricsLead(lead))] if *lead > 0.2));
    }

    #[test]
    fn lan_api_toggle_in_root_enables_and_disables_network_api() {
        let mut phone = Phone::new(None, 360.0, 2400.0);
        phone.state.prefs.language = LangPref::En;
        phone.state.api.configurable = true;
        phone.state.api.enabled = false;
        phone.state.api.access = ApiAccess::Local;

        // Turning ON enables LAN access + API server.
        assert_eq!(
            phone.tap("set-lan-api"),
            vec![
                Command::SetApiAccess(ApiAccess::Network),
                Command::SetApiEnabled(true),
            ]
        );

        // Turning OFF reverts to Local and stops API when no live MCP tokens exist.
        phone.state.api.access = ApiAccess::Network;
        phone.state.api.enabled = true;
        assert_eq!(
            phone.tap("set-lan-api"),
            vec![
                Command::SetApiAccess(ApiAccess::Local),
                Command::SetApiEnabled(false),
            ]
        );

        // Hidden for Guest devices (two settle passes clear both this_pass and prev_pass).
        phone.state.mesh.paired = true;
        phone.state.mesh.my_scope = nikgob_view::MeshScope::Guest;
        phone.step(Vec::new());
        phone.step(Vec::new());
        assert!(phone.ctx.read_response(Id::new("set-lan-api")).is_none());
    }

    #[test]
    fn guest_mode_shows_banner_and_gates_blocked_settings_while_allowing_stream_cache_and_updates() {
        let mut phone = Phone::new(None, 360.0, 2400.0);
        phone.state.prefs.language = LangPref::En;
        phone.state.mesh.paired = true;
        phone.state.mesh.my_scope = nikgob_view::MeshScope::Guest;
        phone.state.api.configurable = true;
        phone.step(Vec::new());
        assert!(phone.texts().contains(&"Guest mode — settings are read-only"));
        assert!(phone.tap("set-root-offline").is_empty());
        assert!(phone.tap("set-root-low-bw").is_empty());
        assert!(phone.tap("set-lang-row").is_empty());

        // Storage allows ClearStreamCache for Guests, while blocking RefreshStorage & AllCaches.
        let mut storage = Phone::page(SubPage::Storage);
        storage.state.prefs.language = LangPref::En;
        storage.state.mesh.paired = true;
        storage.state.mesh.my_scope = nikgob_view::MeshScope::Guest;
        storage.state.downloads.storage.known = true;
        storage.state.downloads.storage.caches.known = true;
        storage.state.downloads.storage.caches.covers_bytes = 32 << 20;
        storage.state.stream_cache_bytes = 64 << 20;
        assert!(storage.tap("set-storage-clear-all").is_empty());
        assert!(storage.tap("set-storage-clear-covers").is_empty());
        assert!(storage.tap("set-storage-refresh").is_empty());
        assert_eq!(
            storage.tap("set-storage-clear-streams"),
            vec![Command::ClearStreamCache]
        );

        // System allows CheckForUpdates for Guests while blocking onboarding restart & profile edit.
        let mut system = Phone::page(SubPage::System);
        system.state.prefs.language = LangPref::En;
        system.state.mesh.paired = true;
        system.state.mesh.my_scope = nikgob_view::MeshScope::Guest;
        assert!(system.tap("set-sys-onboarding").is_empty());
        assert!(system.tap("set-user-name-row").is_empty());
        assert_eq!(
            system.tap("set-sys-update"),
            vec![Command::CheckForUpdates { manual: true }]
        );
    }
}
