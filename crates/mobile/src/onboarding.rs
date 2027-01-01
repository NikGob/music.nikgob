//! Native mobile first-run onboarding: a crisp 2–3 step, one-handed wizard
//! driven by `Prefs::first_run`.
//!
//! Step 1 (`Choose`): pick how you want to listen — Stream online (Spotify /
//! YouTube Music / SoundCloud), Connect to PC / Home Server (Mesh), or Local
//! music on this phone — with a live RU/EN language switcher and Skip button.
//!
//! Step 2 (`Setup`, skipped for Local-only): shows ONLY the setup for the
//! chosen path (guided streaming sign-in or Mesh pairing code + invite field).
//!
//! Step 3 (`Finish`): optional greeting name (suppressing the separate
//! `name_dialog` popup), live theme preview (System / Dark / Light), and a
//! single thumb-reachable "Start listening" CTA.

use egui::{Color32, Id, Rect, Sense, Stroke, Ui, UiBuilder, pos2, vec2};
use nikgob_core::i18n::{Locale, common_in, errors_in, mesh_in, mobile_in, settings_tabs_in};
use nikgob_core::mesh_ticket::{extract_ticket, is_join_ticket};
use nikgob_core::streaming::{Account, LoginInput, Service};
use nikgob_md3e::components::paint::{self, Radii};
use nikgob_md3e::components::{
    Button, IconButton, LoadingIndicator, Size, Style, Switch, TextField, anim,
};
use nikgob_md3e::{Icon, Theme, TypeRole};
use nikgob_view::{
    Command, LangPref, LoginPrompt, MeshPairing, MeshScope, PrefPatch, Prefs, ThemeMode, ViewState,
};

use crate::pair::{self, JoinMeCopy, JoinMePlateOpts};
use crate::parts::{self, PageOut};
use crate::settings::{
    SPOTIFY_DASHBOARD_URL, SPOTIFY_REDIRECT_URI, is_valid_spotify_client_id, push_prefs, segmented_bar,
};
use crate::{SafeInsets, text};

const TOP_BAR_H: f32 = 56.0;
const BOTTOM_BAR_H: f32 = 76.0;
const CARD_R: f32 = 22.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StartPath {
    Stream,
    Mesh,
    Local,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Step {
    #[default]
    Choose,
    Setup,
    Finish,
}

#[derive(Default)]
pub struct Onboarding {
    step: Step,
    path: Option<StartPath>,
    started: bool,
    closing: bool,
    dir: f32,
    since: Option<f64>,
    /// Optional greeting name edited on the Finish step.
    name: String,
    /// Streaming-only default: do not fill phone storage on every like unless opted in.
    like_downloads: bool,
    /// Mesh invite ticket pasted on the Mesh setup step.
    ticket: String,
    mesh_pairing_submitted: bool,
    /// Spotify personal Client ID typed on the Stream setup step.
    spotify_client_id: String,
    /// Whether the Spotify 3-step guide is expanded on the Stream setup step.
    spotify_expanded: bool,
    /// Timestamp (seconds) when Redirect URI / pairing code was copied, for inline feedback.
    copied_at: Option<(CopyKind, f64)>,
    /// Tracks whether the user applied `StartPath::Local` during this wizard session
    /// so backing out to `Step::Choose` and tapping Skip restores streaming defaults.
    applied_local: bool,
    /// Screenshot override: forces onboarding visible even when `state.prefs.first_run` is false.
    shot_forced: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CopyKind {
    RedirectUri,
    LoginUrl,
    Mesh(JoinMeCopy),
}

impl Onboarding {
    /// True while onboarding owns the full mobile screen.
    pub fn is_active(&mut self, state: &ViewState) -> bool {
        if self.shot_forced {
            return true;
        }
        if !state.prefs.first_run {
            *self = Self::default();
            return false;
        }
        !self.closing
    }

    pub fn can_go_back(&self) -> bool {
        self.step != Step::Choose
    }

    /// Goes back one step inside onboarding. Returns `false` on Step 1 so
    /// Android can background the task cleanly.
    pub fn handle_back(&mut self, now: f64) -> bool {
        match self.step {
            Step::Choose => false,
            Step::Setup => {
                self.path = None;
                self.go(Step::Choose, -1.0, now);
                true
            }
            Step::Finish => {
                let prev = match self.path {
                    Some(StartPath::Stream | StartPath::Mesh) => Step::Setup,
                    Some(StartPath::Local) | None => {
                        self.path = None;
                        Step::Choose
                    }
                };
                self.go(prev, -1.0, now);
                true
            }
        }
    }

    /// Jumps to a specific onboarding screen for `NIKGOB_SHOT_STEPS="onboarding:..."`.
    pub fn shot_jump(&mut self, arg: &str, now: f64) {
        self.shot_forced = arg != "off";
        self.closing = false;
        self.started = true;
        match arg {
            "off" => {}
            "stream" => {
                self.path = Some(StartPath::Stream);
                self.spotify_expanded = true;
                self.go(Step::Setup, 1.0, now);
            }
            "mesh" => {
                self.path = Some(StartPath::Mesh);
                self.go(Step::Setup, 1.0, now);
            }
            "finish" | "done" => {
                self.path = Some(StartPath::Stream);
                self.go(Step::Finish, 1.0, now);
            }
            _ => {
                self.path = None;
                self.go(Step::Choose, 1.0, now);
            }
        }
    }

    fn go(&mut self, step: Step, dir: f32, now: f64) {
        self.step = step;
        self.dir = dir;
        self.since = Some(now);
    }

    fn total_steps(&self) -> usize {
        match self.path {
            Some(StartPath::Local) => 2,
            _ => 3,
        }
    }

    fn step_index(&self) -> usize {
        match (self.step, self.path) {
            (Step::Choose, _) => 0,
            (Step::Setup, _) => 1,
            (Step::Finish, Some(StartPath::Local)) => 1,
            (Step::Finish, _) => 2,
        }
    }

    fn finish(&mut self, done: bool, state: &ViewState, out: &mut Vec<Command>) {
        if done {
            let clean = nikgob_view::user_name(&self.name);
            if clean.is_empty() {
                out.push(Command::SetPref(PrefPatch::NamePrompt(false)));
            } else if clean != state.prefs.user_name {
                out.push(Command::SetPref(PrefPatch::UserName(clean)));
            } else {
                out.push(Command::SetPref(PrefPatch::NamePrompt(false)));
            }
        } else {
            out.push(Command::SetPref(PrefPatch::NamePrompt(false)));
            if self.path.is_none() {
                if self.applied_local {
                    // Build the diff against the Local-applied fields so streaming
                    // is restored even if the Local edit is still in flight.
                    let mut before = state.prefs.clone();
                    before.spotify_enabled = false;
                    before.youtube_enabled = false;
                    before.deezer_enabled = false;
                    before.soundcloud_enabled = false;
                    before.library_only_downloaded = true;
                    before.mixes_downloaded_only = true;
                    let mut after = before.clone();
                    after.spotify_enabled = true;
                    after.youtube_enabled = true;
                    after.deezer_enabled = true;
                    after.soundcloud_enabled = true;
                    after.library_only_downloaded = false;
                    after.mixes_downloaded_only = false;
                    out.push(Command::SetPref(PrefPatch::Edit {
                        before: Box::new(before),
                        after: Box::new(after),
                    }));
                } else if state.prefs.library_only_downloaded {
                    out.push(Command::SetPref(PrefPatch::LibraryOnlyDownloaded(false)));
                }
            }
        }
        out.push(Command::MeshClearPairing);
        out.push(Command::SetPref(PrefPatch::FirstRun(false)));
        self.closing = true;
        self.shot_forced = false;
    }

    fn apply_path(&mut self, path: StartPath, prefs: &Prefs, out: &mut Vec<Command>) {
        self.applied_local = path == StartPath::Local;
        match path {
            StartPath::Stream => {
                push_prefs(prefs, out, |n| {
                    n.spotify_enabled = true;
                    n.youtube_enabled = true;
                    n.deezer_enabled = true;
                    n.soundcloud_enabled = true;
                    n.library_only_downloaded = false;
                    n.mixes_downloaded_only = false;
                    n.offline_mode = false;
                    n.like_downloads = self.like_downloads;
                });
            }
            StartPath::Mesh => {
                push_prefs(prefs, out, |n| {
                    n.library_only_downloaded = false;
                    n.mixes_downloaded_only = false;
                    n.offline_mode = false;
                });
                out.push(Command::MeshSetEnabled(true));
            }
            StartPath::Local => {
                push_prefs(prefs, out, |n| {
                    n.spotify_enabled = false;
                    n.youtube_enabled = false;
                    n.deezer_enabled = false;
                    n.soundcloud_enabled = false;
                    n.library_only_downloaded = true;
                    n.mixes_downloaded_only = true;
                    n.like_downloads = false;
                });
            }
        }
    }

    /// Draws the full-screen mobile onboarding wizard.
    pub fn show(
        &mut self,
        ui: &mut Ui,
        full: Rect,
        insets: SafeInsets,
        state: &ViewState,
        out: &mut Vec<Command>,
    ) -> PageOut {
        let mut page = PageOut::default();
        let ctx = ui.ctx().clone();
        let now = anim::now(&ctx);
        let theme = Theme::get(&ctx);
        let s = theme.scheme;
        let loc = state.prefs.resolved_locale();

        // Completion can arrive after the user has moved on to the last step.
        if self.mesh_pairing_submitted && matches!(state.mesh.pairing, MeshPairing::Done { .. }) {
            self.ticket.clear();
            self.mesh_pairing_submitted = false;
        }

        if !self.started {
            self.started = true;
            self.name = state.prefs.user_name.clone();
            self.since = Some(now);
            self.dir = 1.0;
            if state.prefs.first_run && !state.prefs.first_run_started {
                out.push(Command::SetPref(PrefPatch::FirstRunStarted));
            }
        }

        // Top bar: Back (or Language switcher on step 1) | Step dots | Skip.
        let top_bar = Rect::from_min_size(pos2(full.left(), full.top() + insets.top), vec2(full.width(), TOP_BAR_H));
        if self.step == Step::Choose {
            let lang_label = match loc {
                Locale::Ru => "RU",
                Locale::En => "EN",
            };
            let pill = Rect::from_min_size(pos2(top_bar.left() + 16.0, top_bar.center().y - 18.0), vec2(60.0, 36.0));
            let hit = Rect::from_center_size(pill.center(), vec2(64.0, 48.0));
            let lid = Id::new("onb-lang");
            let resp = ui.interact(hit, lid, Sense::click());
            paint::container(ui.painter(), pill, Radii::all(18.0), s.surface_container_high, Stroke::NONE);
            let layer = anim::fraction(&ctx, lid.with("l"), if resp.is_pointer_button_down_on() { 0.10 } else { 0.0 }, theme.motion.fast_effects);
            paint::state_layer(ui.painter(), pill, Radii::all(18.0), s.on_surface, layer);
            let lg = text::line(ui, lang_label, TypeRole::LabelLarge.emphasized(), s.on_surface, 44.0);
            ui.painter().galley(pos2(pill.center().x - lg.size().x * 0.5, pill.center().y - lg.size().y * 0.5), lg, s.on_surface);
            if resp.clicked() {
                let next = match loc {
                    Locale::Ru => LangPref::En,
                    Locale::En => LangPref::Ru,
                };
                out.push(Command::SetPref(PrefPatch::Language(next)));
            }
        } else {
            let back_r = Rect::from_min_size(pos2(top_bar.left() + 4.0, top_bar.center().y - 24.0), vec2(48.0, 48.0));
            if parts::put(ui, back_r, IconButton::new(Icon::ArrowBack).id_salt("onb-back")).clicked() {
                self.handle_back(now);
            }
        }

        if self.step != Step::Choose {
            paint_step_dots(ui, top_bar.center(), self.total_steps(), self.step_index());
        }

        let skip_label = match loc {
            Locale::Ru => "Пропустить",
            Locale::En => "Skip",
        };
        let skip_g = text::line(ui, skip_label, TypeRole::LabelLarge.emphasized(), s.on_surface_variant, 120.0);
        let skip_w = (skip_g.size().x + 20.0).max(64.0);
        let skip_r = Rect::from_min_size(pos2(top_bar.right() - 12.0 - skip_w, top_bar.center().y - 24.0), vec2(skip_w, 48.0));
        let skip_id = Id::new("onb-skip");
        let skip_resp = ui.interact(skip_r, skip_id, Sense::click());
        let skip_layer = anim::fraction(&ctx, skip_id.with("l"), if skip_resp.is_pointer_button_down_on() { 0.10 } else { 0.0 }, theme.motion.fast_effects);
        if skip_layer > 0.001 {
            paint::state_layer(ui.painter(), skip_r.shrink2(vec2(0.0, 6.0)), Radii::all(18.0), s.on_surface, skip_layer);
        }
        ui.painter().galley(pos2(skip_r.center().x - skip_g.size().x * 0.5, skip_r.center().y - skip_g.size().y * 0.5), skip_g, s.on_surface_variant);
        if skip_resp.clicked() {
            self.finish(false, state, out);
            return page;
        }

        // Bottom CTA area sits cleanly above gesture bar or soft keyboard (never summing both).
        let has_bottom_cta = self.step != Step::Choose;
        let bottom_inset = insets.bottom.max(insets.ime_bottom);
        let bottom_h = if has_bottom_cta { BOTTOM_BAR_H + bottom_inset } else { bottom_inset };
        let body_bottom = (full.bottom() - bottom_h).max(top_bar.bottom() + 64.0);
        let body = Rect::from_min_max(pos2(full.left(), top_bar.bottom()), pos2(full.right(), body_bottom));

        // Horizontal slide-in transition between steps.
        let slide_dx = self.slide_offset(&ctx, now, full.width());
        let shifted = body.translate(vec2(slide_dx, 0.0));
        let mut bui = ui.new_child(UiBuilder::new().max_rect(shifted).id_salt(("onb-body", self.step, self.path)));
        bui.set_clip_rect(body);
        crate::scroll(&bui, ("onb-scroll", self.step, self.path), false).show(&mut bui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            if self.step != Step::Choose {
                let step_caption = match loc {
                    Locale::Ru => format!("Шаг {} из {}", self.step_index() + 1, self.total_steps()),
                    Locale::En => format!("Step {} of {}", self.step_index() + 1, self.total_steps()),
                };
                let cg = text::centred(ui, step_caption, TypeRole::LabelMedium.emphasized(), s.primary, ui.available_width() - 32.0, 1);
                let (cr, _) = ui.allocate_exact_size(vec2(ui.available_width(), cg.size().y + 4.0), Sense::hover());
                ui.painter().galley(pos2(cr.center().x, cr.top()), cg, s.primary);
            }
            match self.step {
                Step::Choose => self.step_choose(ui, state, now, out),
                Step::Setup => match self.path {
                    Some(StartPath::Mesh) => self.step_mesh(ui, state, now, out, &mut page),
                    _ => self.step_stream(ui, state, now, out, &mut page),
                },
                Step::Finish => self.step_finish(ui, state, out),
            }
            ui.add_space(24.0);
        });

        if has_bottom_cta {
            let cta_area = Rect::from_min_max(pos2(full.left(), body_bottom), pos2(full.right(), full.bottom() - bottom_inset));
            ui.painter().rect_filled(
                Rect::from_min_max(pos2(full.left(), body_bottom), full.max),
                0.0,
                s.surface,
            );
            let (cta_label, cta_icon) = match self.step {
                Step::Setup => {
                    let lbl = match (self.path, loc) {
                        (Some(StartPath::Mesh), Locale::Ru) if !state.mesh.paired => "Подключу позже",
                        (Some(StartPath::Mesh), Locale::En) if !state.mesh.paired => "Connect later",
                        (_, Locale::Ru) => "Далее",
                        (_, Locale::En) => "Continue",
                    };
                    (lbl, Icon::ArrowForward)
                }
                Step::Finish => (
                    match loc {
                        Locale::Ru => "Начать слушать",
                        Locale::En => "Start listening",
                    },
                    Icon::PlayArrow,
                ),
                Step::Choose => ("", Icon::ArrowForward),
            };
            let btn_rect = Rect::from_min_size(
                pos2(cta_area.left() + 16.0, cta_area.center().y - 26.0),
                vec2((cta_area.width() - 32.0).max(120.0), 52.0),
            );
            if primary_pill_button(ui, btn_rect, Id::new(("onb-cta", self.step)), cta_icon, cta_label, true) {
                match self.step {
                    Step::Setup => self.go(Step::Finish, 1.0, now),
                    Step::Finish => self.finish(true, state, out),
                    Step::Choose => {}
                }
            }
        }

        page
    }

    fn slide_offset(&self, ctx: &egui::Context, now: f64, width: f32) -> f32 {
        let Some(since) = self.since else { return 0.0 };
        let theme = Theme::get(ctx);
        if theme.reduced_motion {
            return 0.0;
        }
        let t = (now - since) as f32;
        if t >= 0.85 {
            return 0.0;
        }
        ctx.request_repaint();
        let (x, _) = theme.motion.default_spatial.solve(1.0, 0.0, t);
        self.dir * (width * 0.14).min(52.0) * x
    }

    fn step_choose(&mut self, ui: &mut Ui, state: &ViewState, now: f64, out: &mut Vec<Command>) {
        let loc = state.prefs.resolved_locale();
        let s = Theme::get(ui.ctx()).scheme;

        ui.add_space(12.0);
        // Expressive hero emblem.
        let (hero_r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 64.0), Sense::hover());
        let badge = Rect::from_center_size(hero_r.center(), vec2(56.0, 56.0));
        paint::container(ui.painter(), badge, Radii::all(18.0), s.primary_container, Stroke::NONE);
        Icon::MusicNote
            .widget(true, s.on_primary_container, 28.0)
            .paint_at(ui, Rect::from_center_size(badge.center(), vec2(28.0, 28.0)));

        ui.add_space(14.0);
        let title = match loc {
            Locale::Ru => "Как будешь слушать музыку?",
            Locale::En => "How do you want to listen?",
        };
        let subtitle = match loc {
            Locale::Ru => "Выбери основной способ — всё остальное можно включить позже в Настройках.",
            Locale::En => "Pick how to start — you can always add or change anything in Settings.",
        };
        paint_step_header(ui, title, subtitle);
        ui.add_space(20.0);

        let cards: [(StartPath, &str, Icon, Color32, Color32, &str, &str); 3] = [
            (
                StartPath::Stream,
                "onb-path-stream",
                Icon::MusicNote,
                s.primary_container,
                s.on_primary_container,
                match loc {
                    Locale::Ru => "Слушать онлайн",
                    Locale::En => "Stream online",
                },
                match loc {
                    Locale::Ru => "Spotify, YouTube Music и SoundCloud — без заполнения памяти",
                    Locale::En => "Spotify, YouTube Music & SoundCloud — no storage needed",
                },
            ),
            (
                StartPath::Mesh,
                "onb-path-mesh",
                Icon::Computer,
                s.secondary_container,
                s.on_secondary_container,
                match loc {
                    Locale::Ru => "Подключить к ПК или серверу",
                    Locale::En => "Connect to PC or Home Server",
                },
                match loc {
                    Locale::Ru => "Синхронизация библиотеки и стримов через Mesh-сеть",
                    Locale::En => "Sync your library & streams over Mesh",
                },
            ),
            (
                StartPath::Local,
                "onb-path-local",
                Icon::Smartphone,
                s.tertiary_container,
                s.on_tertiary_container,
                match loc {
                    Locale::Ru => "Только музыка на телефоне",
                    Locale::En => "Local music on phone",
                },
                match loc {
                    Locale::Ru => "Офлайн-режим без стримингов и фонового трафика",
                    Locale::En => "Offline-first, no streaming services",
                },
            ),
        ];

        for (path, salt, icon, badge_bg, badge_fg, heading, desc) in cards {
            if choice_card(ui, salt, icon, badge_bg, badge_fg, heading, desc) {
                self.path = Some(path);
                self.apply_path(path, &state.prefs, out);
                let next = match path {
                    StartPath::Local => Step::Finish,
                    StartPath::Stream | StartPath::Mesh => Step::Setup,
                };
                self.go(next, 1.0, now);
            }
            ui.add_space(12.0);
        }
    }

    fn step_stream(&mut self, ui: &mut Ui, state: &ViewState, now: f64, out: &mut Vec<Command>, page: &mut PageOut) {
        let loc = state.prefs.resolved_locale();
        let title = match loc {
            Locale::Ru => "Подключи стриминги",
            Locale::En => "Connect streaming",
        };
        let subtitle = match loc {
            Locale::Ru => "Войди сейчас или нажми «Далее» — подключить сервисы можно в любой момент.",
            Locale::En => "Sign in now, or tap Continue to connect anytime in Settings.",
        };
        ui.add_space(8.0);
        paint_step_header(ui, title, subtitle);
        ui.add_space(16.0);

        // 1) Spotify card (prominent, guided 3-step setup if personal app not yet saved).
        self.spotify_card(ui, state, now, out, page);
        ui.add_space(12.0);

        // 2) YouTube Music quick card.
        quick_service_card(ui, state, Service::Youtube, out);
        ui.add_space(12.0);

        // 3) SoundCloud quick card.
        quick_service_card(ui, state, Service::Soundcloud, out);
        ui.add_space(16.0);

        // 4) Streaming-only vs offline download on like.
        let m = mobile_in(loc);
        let sub = match loc {
            Locale::Ru => "Выключено — треки играют онлайн и не занимают место",
            Locale::En => "Off keeps streaming lightweight without filling phone storage",
        };
        if let Some(on) = standalone_switch_card(ui, "onb-like-dl", Icon::Download, m.like_downloads, sub, self.like_downloads) {
            self.like_downloads = on;
            push_prefs(&state.prefs, out, |n| n.like_downloads = on);
        }
    }

    fn spotify_card(&mut self, ui: &mut Ui, state: &ViewState, now: f64, out: &mut Vec<Command>, page: &mut PageOut) {
        let Some(acc) = state.account(Service::Spotify) else { return };
        let loc = state.prefs.resolved_locale();
        let tabs = settings_tabs_in(loc);
        let m = mobile_in(loc);
        let theme = Theme::get(ui.ctx());
        let s = theme.scheme;

        let card_margin = 16.0;
        let card_w = (ui.available_width() - 2.0 * card_margin).max(160.0);

        // Compute outer frame via Vertical layout inside a rounded container.
        let frame = egui::Frame::new()
            .fill(s.surface_container)
            .corner_radius(CARD_R)
            .inner_margin(egui::Margin::same(16))
            .outer_margin(egui::Margin::symmetric(card_margin as i8, 0));

        frame.show(ui, |ui| {
            ui.set_width((card_w - 32.0).max(120.0));
            ui.spacing_mut().item_spacing.y = 8.0;

            // Header row: icon + "Spotify" + status badge.
            let (hr, _) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::hover());
            let badge = Rect::from_min_size(hr.min, vec2(36.0, 36.0));
            paint::container(ui.painter(), badge, Radii::all(12.0), s.primary_container, Stroke::NONE);
            Icon::MusicNote
                .widget(true, s.on_primary_container, 20.0)
                .paint_at(ui, Rect::from_center_size(badge.center(), vec2(20.0, 20.0)));
            let ts = TypeRole::TitleMedium.emphasized();
            text::paint_line(
                ui,
                pos2(badge.right() + 12.0, hr.center().y - ts.line_height * 0.5),
                "Spotify",
                ts,
                s.on_surface,
                (hr.width() - 150.0).max(48.0),
            );
            let status_text = if !acc.registered {
                String::new()
            } else if let Account::LoggedIn { name, audio, .. } = &acc.account {
                if *audio {
                    format!("✓ {name}")
                } else {
                    name.clone()
                }
            } else if acc.busy || matches!(acc.account, Account::LoggingIn(_)) {
                match loc {
                    Locale::Ru => "Вход…".to_owned(),
                    Locale::En => "Signing in…".to_owned(),
                }
            } else {
                "Premium".to_owned()
            };
            if !status_text.is_empty() {
                let status_col = if acc.account.is_logged_in() { s.primary } else { s.on_surface_variant };
                let sg = text::line(ui, status_text, TypeRole::LabelMedium.emphasized(), status_col, 130.0);
                ui.painter().galley(pos2(hr.right() - sg.size().x, hr.center().y - sg.size().y * 0.5), sg, status_col);
            }

            if !acc.registered {
                ui.label(TypeRole::BodySmall.style().rich(tabs.not_in_this_build, s.error));
                return;
            }

            if acc.busy || matches!(acc.account, Account::LoggingIn(_)) {
                let (lr, _) = ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::hover());
                parts::put(ui, Rect::from_center_size(lr.center(), vec2(28.0, 28.0)), LoadingIndicator::new().size(28.0));
                if let Account::LoggingIn(Some(LoginPrompt::OpenUrl(url))) = &acc.account {
                    let hint = match loc {
                        Locale::Ru => "Заверши вход в браузере — приложение откроется само.",
                        Locale::En => "Finish signing in in your browser — you’ll return automatically.",
                    };
                    ui.label(TypeRole::BodySmall.style().rich_para(hint, s.on_surface_variant));
                    let copied = pair::recent_copy(ui.ctx(), self.copied_at) == Some(CopyKind::LoginUrl);
                    let copy_lbl = match (loc, copied) {
                        (Locale::Ru, true) => "Ссылка скопирована",
                        (Locale::Ru, false) => "Скопировать ссылку входа",
                        (Locale::En, true) => "Sign-in link copied",
                        (Locale::En, false) => "Copy sign-in link",
                    };
                    if ui.add(Button::new(copy_lbl).icon(Icon::ContentCopy).style(Style::Tonal).size(Size::S).id_salt("onb-sp-copy-url")).clicked() {
                        page.copy_text = Some(url.clone());
                        self.copied_at = Some((CopyKind::LoginUrl, now));
                    }
                }
                if ui.add(Button::new(common_in(loc).cancel).style(Style::Text).size(Size::S).id_salt("onb-sp-cancel")).clicked() {
                    out.push(Command::StreamLogout(Service::Spotify));
                }
                return;
            }

            if let Account::LoggedIn { audio, .. } = &acc.account {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                    if !audio
                        && ui
                            .add(Button::new(tabs.enable_sound).icon(Icon::VolumeUp).style(Style::Filled).size(Size::S).id_salt("onb-sp-audio"))
                            .clicked()
                    {
                        out.push(Command::StreamLogin { service: Service::Spotify, input: LoginInput::Playback });
                    }
                    let import_lbl = match loc {
                        Locale::Ru => "Импорт медиатеки",
                        Locale::En => "Import library",
                    };
                    if ui
                        .add(Button::new(import_lbl).icon(Icon::CloudDownload).style(Style::Tonal).size(Size::S).id_salt("onb-sp-import"))
                        .clicked()
                    {
                        out.push(Command::ImportFromService(Service::Spotify));
                    }
                });
                return;
            }

            let saved = state.prefs.spotify_personal_app;
            if saved && !self.spotify_expanded {
                let sign_btn = Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), 48.0));
                let _ = ui.allocate_exact_size(sign_btn.size(), Sense::hover());
                if primary_pill_button(ui, sign_btn, Id::new("onb-sp-signin-saved"), Icon::Login, errors_in(loc).sign_in, true) {
                    out.push(Command::StreamLogin { service: Service::Spotify, input: LoginInput::Browser });
                }
            } else {
                if !self.spotify_expanded {
                    let desc = match loc {
                        Locale::Ru => "Вход через личный ключ Spotify Premium (настройка за 1 минуту).",
                        Locale::En => "Sign in with your Spotify Premium app key (takes ~1 minute).",
                    };
                    ui.label(TypeRole::BodySmall.style().rich_para(desc, s.on_surface_variant));
                    let setup_lbl = match loc {
                        Locale::Ru => "Настроить Spotify",
                        Locale::En => "Set up Spotify",
                    };
                    if ui
                        .add(Button::new(setup_lbl).icon(Icon::Login).style(Style::Tonal).size(Size::S).id_salt("onb-sp-expand"))
                        .clicked()
                    {
                        self.spotify_expanded = true;
                    }
                } else {
                    let step1 = match loc {
                        Locale::Ru => "1. Открой Dashboard и создай приложение (Web API + Web Playback SDK)",
                        Locale::En => "1. Open Dashboard and create an app (Web API + Web Playback SDK)",
                    };
                    ui.label(TypeRole::BodySmall.style().rich_para(step1, s.on_surface_variant));
                    let open_lbl = match loc {
                        Locale::Ru => "Открыть Spotify Dashboard",
                        Locale::En => "Open Spotify Dashboard",
                    };
                    if ui
                        .add(Button::new(open_lbl).icon(Icon::OpenInNew).style(Style::Tonal).size(Size::S).id_salt("onb-sp-dash"))
                        .clicked()
                    {
                        page.open_url = Some(SPOTIFY_DASHBOARD_URL.to_owned());
                    }

                    let step2 = match loc {
                        Locale::Ru => "2. Добавь Redirect URI в настройках приложения:",
                        Locale::En => "2. Add this Redirect URI in your app settings:",
                    };
                    ui.label(TypeRole::BodySmall.style().rich_para(step2, s.on_surface_variant));
                    ui.add(
                        egui::Label::new(
                            TypeRole::BodyMedium
                                .emphasized()
                                .rich_para(SPOTIFY_REDIRECT_URI, s.on_surface),
                        )
                        .wrap(),
                    );
                    let copied = pair::recent_copy(ui.ctx(), self.copied_at) == Some(CopyKind::RedirectUri);
                    let copy_lbl = match (loc, copied) {
                        (Locale::Ru, true) => "Redirect URI скопирован",
                        (Locale::Ru, false) => "Скопировать Redirect URI",
                        (Locale::En, true) => "Redirect URI copied",
                        (Locale::En, false) => "Copy Redirect URI",
                    };
                    let copy_icon = if copied { Icon::Check } else { Icon::ContentCopy };
                    if ui
                        .add(
                            Button::new(copy_lbl)
                                .icon(copy_icon)
                                .style(Style::Outlined)
                                .size(Size::S)
                                .id_salt("onb-sp-copy-uri"),
                        )
                        .clicked()
                    {
                        page.copy_text = Some(SPOTIFY_REDIRECT_URI.to_owned());
                        self.copied_at = Some((CopyKind::RedirectUri, now));
                    }

                    let step3 = match loc {
                        Locale::Ru => "3. Вставь Client ID и нажми «Войти»:",
                        Locale::En => "3. Paste Client ID and tap Sign in:",
                    };
                    ui.label(TypeRole::BodySmall.style().rich_para(step3, s.on_surface_variant));
                    TextField::new(&mut self.spotify_client_id, "Client ID")
                        .placeholder(tabs.chars32)
                        .width(ui.available_width())
                        .id_salt("onb-sp-client")
                        .show(ui);
                    let id = self.spotify_client_id.trim();
                    let valid = is_valid_spotify_client_id(id);
                    if !id.is_empty() && !valid {
                        ui.label(TypeRole::BodySmall.style().rich(tabs.chars32, s.error));
                    }
                    let btn_r = Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), 48.0));
                    let _ = ui.allocate_exact_size(btn_r.size(), Sense::hover());
                    if primary_pill_button(ui, btn_r, Id::new("onb-sp-signin"), Icon::Login, errors_in(loc).sign_in, valid) {
                        out.push(Command::StreamLogin {
                            service: Service::Spotify,
                            input: LoginInput::PersonalApp { client_id: id.to_owned() },
                        });
                    }
                }
            }

            if let Account::Failed(why) = &acc.account {
                ui.label(TypeRole::BodySmall.style().rich_para(why, s.error));
            } else if let Some(err) = &acc.error {
                ui.label(TypeRole::BodySmall.style().rich_para(err, s.error));
            }
            if let Some(hm) = &acc.audio_refused_until_hm {
                let msg = nikgob_core::i18n::settings_tabs::fmt_no_audio_until_in(loc, "Spotify", hm);
                ui.label(TypeRole::BodySmall.style().rich_para(msg, s.error));
                if state.prefs.youtube_enabled {
                    ui.label(TypeRole::BodySmall.style().rich_para(m.spotify_fallback, s.on_surface_variant));
                }
            }
        });
    }

    fn step_mesh(&mut self, ui: &mut Ui, state: &ViewState, now: f64, out: &mut Vec<Command>, page: &mut PageOut) {
        let loc = state.prefs.resolved_locale();
        let m = &state.mesh;
        let ms = mesh_in(loc);
        let s = Theme::get(ui.ctx()).scheme;

        ui.add_space(8.0);
        if m.paired {
            let (slot, _) = ui.allocate_exact_size(vec2(ui.available_width(), 88.0), Sense::hover());
            let card = slot.shrink2(vec2(16.0, 0.0));
            paint::container(ui.painter(), card, Radii::all(CARD_R), s.primary_container, Stroke::NONE);
            Icon::Check
                .widget(true, s.on_primary_container, 28.0)
                .paint_at(ui, Rect::from_center_size(pos2(card.left() + 34.0, card.center().y), vec2(28.0, 28.0)));
            let ok_title = match loc {
                Locale::Ru => "Подключено к Mesh",
                Locale::En => "Connected to Mesh",
            };
            let ok_sub = match loc {
                Locale::Ru => format!("Устройств в сети: {}", m.nodes.len() + 1),
                Locale::En => format!("Devices connected: {}", m.nodes.len() + 1),
            };
            let ts = TypeRole::TitleMedium.emphasized();
            let ss = TypeRole::BodySmall.style();
            let y = card.center().y - (ts.line_height + ss.line_height + 2.0) * 0.5;
            text::paint_line(ui, pos2(card.left() + 62.0, y), ok_title, ts, s.on_primary_container, card.width() - 78.0);
            text::paint_line(ui, pos2(card.left() + 62.0, y + ts.line_height + 2.0), ok_sub, ss, s.on_primary_container, card.width() - 78.0);
            return;
        }

        let (title, subtitle) = match loc {
            Locale::Ru => ("Подключи ПК или сервер", "На другом устройстве открой Mesh и выбери «Добавить устройство»."),
            Locale::En => ("Connect a PC or server", "On the other device, open Mesh and select “Add device”."),
        };
        paint_step_header(ui, title, subtitle);
        ui.add_space(16.0);
        let copied = match pair::recent_copy(ui.ctx(), self.copied_at) {
            Some(CopyKind::Mesh(kind)) => Some(kind),
            _ => None,
        };
        let opts = JoinMePlateOpts {
            qr_size: 184.0,
            inset_x: 16.0,
            ..JoinMePlateOpts::new("onb-mesh-join", copied)
        };
        if let Some((kind, value)) = pair::join_me_plate(ui, m, loc, opts) {
            page.copy_text = Some(value);
            self.copied_at = Some((CopyKind::Mesh(kind), now));
        }
        if m.code.is_none() && m.join_qr_url.is_none() {
            let wait_txt = match loc {
                Locale::Ru => "Получаем код этого телефона…",
                Locale::En => "Generating pairing code…",
            };
            let (slot, _) = ui.allocate_exact_size(vec2(ui.available_width(), 88.0), Sense::hover());
            let card = slot.shrink2(vec2(16.0, 0.0));
            paint::container(ui.painter(), card, Radii::all(CARD_R), s.surface_container_high, Stroke::NONE);
            parts::put(ui, Rect::from_center_size(pos2(card.center().x, card.top() + 30.0), vec2(26.0, 26.0)), LoadingIndicator::new().size(26.0));
            let wg = text::centred(ui, wait_txt, TypeRole::BodySmall.style(), s.on_surface_variant, card.width() - 24.0, 1);
            ui.painter().galley(pos2(card.center().x, card.bottom() - 14.0 - wg.size().y), wg, s.on_surface_variant);
        }
        ui.add_space(16.0);

        match &m.pairing {
            MeshPairing::Working => {
                let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 56.0), Sense::hover());
                parts::put(ui, Rect::from_center_size(r.center(), vec2(32.0, 32.0)), LoadingIndicator::new().size(32.0));
                return;
            }
            MeshPairing::Failed(why) => parts::error(ui, &why.text_in(loc)),
            _ => {}
        }

        let trimmed = self.ticket.trim();
        let invalid = !trimmed.is_empty() && extract_ticket(trimmed).is_none();
        let field_h = if invalid { 84.0 } else { 64.0 };
        let (fr, _) = ui.allocate_exact_size(vec2(ui.available_width(), field_h), Sense::hover());
        let mut fui = ui.new_child(UiBuilder::new().max_rect(fr.shrink2(vec2(16.0, 0.0))));
        let field = TextField::new(&mut self.ticket, mobile_in(loc).invitation)
            .placeholder(ms.qr_paste_placeholder)
            .leading_icon(Icon::Link)
            .error_opt(invalid.then(|| ms.not_a_ticket.to_owned()))
            .width(fr.width() - 32.0)
            .id_salt("onb-mesh-ticket")
            .show(&mut fui);
        let ticket = extract_ticket(self.ticket.trim());
        let (br, _) = ui.allocate_exact_size(vec2(ui.available_width(), 52.0), Sense::hover());
        let mut bui = ui.new_child(
            UiBuilder::new()
                .max_rect(br.shrink2(vec2(16.0, 0.0)))
                .layout(egui::Layout::right_to_left(egui::Align::Center)),
        );
        let clicked = bui
            .add(
                Button::new(mobile_in(loc).connect)
                    .icon(Icon::Link)
                    .style(Style::Tonal)
                    .size(Size::S)
                    .enabled(ticket.is_some())
                    .id_salt("onb-mesh-join"),
            )
            .clicked();
        if (clicked || field.submitted)
            && let Some(t) = ticket
        {
            if is_join_ticket(&t) {
                out.push(Command::MeshAdmitJoinTicket {
                    ticket: t,
                    scope: MeshScope::Owner,
                });
            } else {
                out.push(Command::MeshJoin { ticket: t });
            }
            self.mesh_pairing_submitted = true;
        }
    }

    fn step_finish(&mut self, ui: &mut Ui, state: &ViewState, out: &mut Vec<Command>) {
        let loc = state.prefs.resolved_locale();
        let m = mobile_in(loc);
        let p = &state.prefs;
        let s = Theme::get(ui.ctx()).scheme;

        ui.add_space(16.0);
        let title = match loc {
            Locale::Ru => "Почти готово!",
            Locale::En => "Almost ready!",
        };
        let subtitle = match loc {
            Locale::Ru => "Можешь указать имя для приветствия и выбрать тему оформления.",
            Locale::En => "Add an optional greeting name and pick your preferred theme.",
        };
        paint_step_header(ui, title, subtitle);
        ui.add_space(24.0);

        // Name input card.
        let name_label = match loc {
            Locale::Ru => "Как к тебе обращаться",
            Locale::En => "What should we call you?",
        };
        let name_ph = match loc {
            Locale::Ru => "Необязательно",
            Locale::En => "Optional",
        };
        let (nr, _) = ui.allocate_exact_size(vec2(ui.available_width(), 68.0), Sense::hover());
        let mut nui = ui.new_child(UiBuilder::new().max_rect(nr.shrink2(vec2(16.0, 0.0))));
        TextField::new(&mut self.name, name_label)
            .placeholder(name_ph)
            .leading_icon(Icon::Person)
            .width(nr.width() - 32.0)
            .id_salt("onb-name")
            .show(&mut nui);

        ui.add_space(20.0);

        // Theme picker card (48 dp tall segmented bar).
        let theme_title = match loc {
            Locale::Ru => "Тема оформления",
            Locale::En => "Theme",
        };
        let (tr, _) = ui.allocate_exact_size(vec2(ui.available_width(), 100.0), Sense::hover());
        let card = tr.shrink2(vec2(16.0, 0.0));
        paint::container(ui.painter(), card, Radii::all(CARD_R), s.surface_container, Stroke::NONE);
        let ts = TypeRole::BodyMedium.emphasized();
        text::paint_line(ui, pos2(card.left() + 16.0, card.top() + 14.0), theme_title, ts, s.on_surface, card.width() - 32.0);
        let bar = Rect::from_min_max(pos2(card.left() + 10.0, card.top() + 42.0), pos2(card.right() - 10.0, card.bottom() - 10.0));
        let modes = [ThemeMode::System, ThemeMode::Dark, ThemeMode::Light];
        let at = modes.iter().position(|mode| *mode == p.theme).unwrap_or(0);
        if let Some(i) = segmented_bar(ui, "onb-theme", bar, &[m.theme_system, m.theme_dark, m.theme_light], at) {
            push_prefs(p, out, |n| n.theme = modes[i]);
        }
    }
}

fn paint_step_dots(ui: &mut Ui, center: egui::Pos2, total: usize, active: usize) {
    let s = Theme::get(ui.ctx()).scheme;
    let gap = 6.0;
    let dot_h = 6.0;
    let widths: Vec<f32> = (0..total).map(|i| if i == active { 22.0 } else { 6.0 }).collect();
    let sum: f32 = widths.iter().sum::<f32>() + gap * total.saturating_sub(1) as f32;
    let mut x = center.x - sum * 0.5;
    for (i, w) in widths.into_iter().enumerate() {
        let r = Rect::from_min_size(pos2(x, center.y - dot_h * 0.5), vec2(w, dot_h));
        let col = if i <= active { s.primary } else { s.surface_container_highest };
        paint::container(ui.painter(), r, Radii::all(dot_h * 0.5), col, Stroke::NONE);
        x += w + gap;
    }
}

fn paint_step_header(ui: &mut Ui, title: &str, subtitle: &str) {
    let s = Theme::get(ui.ctx()).scheme;
    let w = (ui.available_width() - 32.0).max(120.0);
    let tg = text::centred(ui, title, TypeRole::HeadlineSmall.emphasized(), s.on_surface, w, 2);
    let (tr, _) = ui.allocate_exact_size(vec2(ui.available_width(), tg.size().y + 6.0), Sense::hover());
    ui.painter().galley(pos2(tr.center().x, tr.top()), tg, s.on_surface);

    let sg = text::centred(ui, subtitle, TypeRole::BodyMedium.style(), s.on_surface_variant, w, 3);
    let (sr, _) = ui.allocate_exact_size(vec2(ui.available_width(), sg.size().y + 4.0), Sense::hover());
    ui.painter().galley(pos2(sr.center().x, sr.top() + 2.0), sg, s.on_surface_variant);
}

#[allow(clippy::too_many_arguments)]
fn choice_card(
    ui: &mut Ui,
    salt: &str,
    icon: Icon,
    badge_bg: Color32,
    badge_fg: Color32,
    title: &str,
    subtitle: &str,
) -> bool {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let id = Id::new(salt);
    let (slot, _) = ui.allocate_exact_size(vec2(ui.available_width(), 96.0), Sense::hover());
    let card = slot.shrink2(vec2(16.0, 0.0));
    let resp = ui.interact(card, id, Sense::click());
    let radii = Radii::all(24.0);
    paint::container(ui.painter(), card, radii, s.surface_container, Stroke::new(1.0, s.outline_variant.gamma_multiply(0.5)));
    let layer = anim::fraction(ui.ctx(), id.with("l"), if resp.is_pointer_button_down_on() { 0.10 } else { 0.0 }, theme.motion.fast_effects);
    paint::state_layer(ui.painter(), card, radii, s.on_surface, layer);

    let badge = Rect::from_center_size(pos2(card.left() + 16.0 + 24.0, card.center().y), vec2(48.0, 48.0));
    paint::container(ui.painter(), badge, Radii::all(16.0), badge_bg, Stroke::NONE);
    icon.widget(true, badge_fg, 24.0).paint_at(ui, Rect::from_center_size(badge.center(), vec2(24.0, 24.0)));

    let chev = Rect::from_center_size(pos2(card.right() - 16.0 - 10.0, card.center().y), vec2(20.0, 20.0));
    Icon::ChevronRight.widget(false, s.on_surface_variant, 20.0).paint_at(ui, chev);

    let tx = badge.right() + 14.0;
    let tw = (chev.left() - 8.0 - tx).max(48.0);
    let ts = TypeRole::TitleMedium.emphasized();
    let ss = TypeRole::BodySmall.style();
    let mut sub_job = ss.job(subtitle, s.on_surface_variant);
    sub_job.wrap = egui::text::TextWrapping { max_width: tw, max_rows: 2, break_anywhere: false, overflow_character: Some('…') };
    let sg = nikgob_md3e::typography::layout(ui.painter(), sub_job);
    let total_h = ts.line_height + 2.0 + sg.size().y;
    let y = card.center().y - total_h * 0.5;
    text::paint_line(ui, pos2(tx, y), title, ts, s.on_surface, tw);
    ui.painter().galley(pos2(tx, y + ts.line_height + 2.0), sg, s.on_surface_variant);
    resp.clicked()
}

fn quick_service_card(ui: &mut Ui, state: &ViewState, service: Service, out: &mut Vec<Command>) {
    let Some(acc) = state.account(service) else { return };
    if !acc.registered {
        return;
    }
    let loc = state.prefs.resolved_locale();
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let key = service.as_str();
    let id = Id::new(("onb-svc", key));
    let (slot, _) = ui.allocate_exact_size(vec2(ui.available_width(), 68.0), Sense::hover());
    let card = slot.shrink2(vec2(16.0, 0.0));
    let logged_in = acc.account.is_logged_in();
    let busy = acc.busy || matches!(acc.account, Account::LoggingIn(_));
    let can_tap = !logged_in && !busy;
    let resp = ui.interact(card, id, if can_tap { Sense::click() } else { Sense::hover() });
    let radii = Radii::all(CARD_R);
    paint::container(ui.painter(), card, radii, s.surface_container, Stroke::NONE);
    if can_tap {
        let layer = anim::fraction(ui.ctx(), id.with("l"), if resp.is_pointer_button_down_on() { 0.10 } else { 0.0 }, theme.motion.fast_effects);
        paint::state_layer(ui.painter(), card, radii, s.on_surface, layer);
    }

    let icon = match service {
        Service::Youtube => Icon::PlayArrow,
        Service::Soundcloud => Icon::CloudDownload,
        _ => Icon::MusicNote,
    };
    let badge = Rect::from_center_size(pos2(card.left() + 16.0 + 18.0, card.center().y), vec2(36.0, 36.0));
    paint::container(ui.painter(), badge, Radii::all(12.0), s.secondary_container, Stroke::NONE);
    icon.widget(true, s.on_secondary_container, 20.0)
        .paint_at(ui, Rect::from_center_size(badge.center(), vec2(20.0, 20.0)));

    let right_x = card.right() - 16.0;
    let action_w = if busy {
        let cancel_btn = Button::new(common_in(loc).cancel)
            .style(Style::Text)
            .size(Size::S)
            .id_salt(("onb-svc-cancel", key));
        let btn_w = cancel_btn.natural_width(ui).ceil().min(120.0);
        let btn_rect = Rect::from_center_size(
            pos2(right_x - btn_w * 0.5, card.center().y),
            vec2(btn_w, Size::S.height()),
        );
        if parts::put(ui, btn_rect, cancel_btn).clicked() {
            out.push(Command::StreamLogout(service));
        }
        parts::put(
            ui,
            Rect::from_center_size(pos2(btn_rect.left() - 14.0, card.center().y), vec2(20.0, 20.0)),
            LoadingIndicator::new().size(20.0),
        );
        btn_w + 32.0
    } else if let Account::LoggedIn { name, .. } = &acc.account {
        let g = text::line(ui, format!("✓ {name}"), TypeRole::LabelLarge.emphasized(), s.primary, 130.0);
        let w = g.size().x;
        ui.painter().galley(pos2(right_x - w, card.center().y - g.size().y * 0.5), g, s.primary);
        w + 12.0
    } else {
        let lbl = errors_in(loc).sign_in;
        let g = text::line(ui, lbl, TypeRole::LabelLarge.emphasized(), s.primary, 110.0);
        let w = g.size().x;
        ui.painter().galley(pos2(right_x - w, card.center().y - g.size().y * 0.5), g, s.primary);
        w + 12.0
    };

    let tx = badge.right() + 12.0;
    let tw = (right_x - action_w - tx).max(48.0);
    let ts = TypeRole::BodyLarge.emphasized();
    let sub = if let Some(err) = &acc.error {
        Some((err.as_str(), s.error))
    } else if let Account::Failed(why) = &acc.account {
        Some((why.as_str(), s.error))
    } else {
        None
    };
    if let Some((err_txt, err_col)) = sub {
        let ss = TypeRole::BodySmall.style();
        let y = card.center().y - (ts.line_height + ss.line_height + 2.0) * 0.5;
        text::paint_line(ui, pos2(tx, y), service.display_name(), ts, s.on_surface, tw);
        text::paint_line(ui, pos2(tx, y + ts.line_height + 2.0), err_txt, ss, err_col, tw);
    } else {
        text::paint_line(ui, pos2(tx, card.center().y - ts.line_height * 0.5), service.display_name(), ts, s.on_surface, tw);
    }

    if can_tap && resp.clicked() {
        out.push(Command::StreamLogin { service, input: LoginInput::Browser });
    }
}

fn standalone_switch_card(ui: &mut Ui, salt: &str, icon: Icon, title: &str, subtitle: &str, value: bool) -> Option<bool> {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let id = Id::new(salt);
    let card_w = (ui.available_width() - 32.0).max(160.0);
    let tw = (card_w - 56.0 - 80.0).max(48.0);
    let ts = TypeRole::BodyLarge.style();
    let ss = TypeRole::BodySmall.style();
    let mut sub_job = ss.job(subtitle, s.on_surface_variant);
    sub_job.wrap = egui::text::TextWrapping {
        max_width: tw,
        max_rows: 2,
        break_anywhere: false,
        overflow_character: Some('…'),
    };
    let sg = nikgob_md3e::typography::layout(ui.painter(), sub_job);
    let text_h = ts.line_height + 2.0 + sg.size().y;
    let card_h = (text_h + 24.0).max(74.0);

    let (slot, _) = ui.allocate_exact_size(vec2(ui.available_width(), card_h), Sense::hover());
    let card = slot.shrink2(vec2(16.0, 0.0));
    let resp = ui.interact(card, id, Sense::click());
    let radii = Radii::all(CARD_R);
    paint::container(ui.painter(), card, radii, s.surface_container, Stroke::NONE);
    let layer = anim::fraction(ui.ctx(), id.with("l"), if resp.is_pointer_button_down_on() { 0.10 } else { 0.0 }, theme.motion.fast_effects);
    paint::state_layer(ui.painter(), card, radii, s.on_surface, layer);

    icon.widget(false, s.on_surface_variant, 24.0)
        .paint_at(ui, Rect::from_center_size(pos2(card.left() + 16.0 + 12.0, card.center().y), vec2(24.0, 24.0)));
    let y = card.center().y - text_h * 0.5;
    text::paint_line(ui, pos2(card.left() + 56.0, y), title, ts, s.on_surface, tw);
    ui.painter().galley(pos2(card.left() + 56.0, y + ts.line_height + 2.0), sg, s.on_surface_variant);

    let mut v = value;
    let sw = Rect::from_min_size(pos2(card.right() - 16.0 - 52.0, card.center().y - 16.0), vec2(52.0, 32.0));
    parts::put(ui, sw, Switch::new(&mut v).id_salt(id.with("sw")));
    if v != value {
        Some(v)
    } else if resp.clicked() {
        Some(!value)
    } else {
        None
    }
}

fn primary_pill_button(ui: &mut Ui, rect: Rect, id: Id, icon: Icon, label: &str, enabled: bool) -> bool {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let resp = ui.interact(rect, id, if enabled { Sense::click() } else { Sense::hover() });
    let radii = Radii::all(rect.height() * 0.5);
    let (fill, ink) = if enabled {
        (s.primary, s.on_primary)
    } else {
        (s.on_surface.gamma_multiply(0.12), s.on_surface.gamma_multiply(0.38))
    };
    paint::container(ui.painter(), rect, radii, fill, Stroke::NONE);
    if enabled {
        let layer = anim::fraction(ui.ctx(), id.with("l"), if resp.is_pointer_button_down_on() { 0.12 } else { 0.0 }, theme.motion.fast_effects);
        paint::state_layer(ui.painter(), rect, radii, ink, layer);
    }
    let g = text::line(ui, label, TypeRole::LabelLarge.emphasized(), ink, (rect.width() - 56.0).max(24.0));
    let total_w = 20.0 + 8.0 + g.size().x;
    let sx = rect.center().x - total_w * 0.5;
    icon.widget(true, ink, 20.0)
        .paint_at(ui, Rect::from_center_size(pos2(sx + 10.0, rect.center().y), vec2(20.0, 20.0)));
    ui.painter().galley(pos2(sx + 28.0, rect.center().y - g.size().y * 0.5), g, ink);
    enabled && resp.clicked()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_ctx() -> egui::Context {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        nikgob_md3e::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        nikgob_md3e::icons::install(&ctx);
        Theme::default().install(&ctx);
        ctx
    }

    #[test]
    fn streaming_path_enables_streams_and_clears_downloaded_only_filters() {
        let mut onb = Onboarding::default();
        let start = Prefs::first_start();
        assert!(start.library_only_downloaded, "first_start starts downloaded-only before onboarding chooses");
        let mut out = Vec::new();
        onb.apply_path(StartPath::Stream, &start, &mut out);
        let [Command::SetPref(PrefPatch::Edit { after, .. })] = out.as_slice() else {
            panic!("expected single prefs edit, got {out:?}");
        };
        assert!(after.spotify_enabled && after.youtube_enabled && after.deezer_enabled && after.soundcloud_enabled);
        assert!(!after.library_only_downloaded, "streaming-only users must see streamed tracks in Library");
        assert!(!after.mixes_downloaded_only);
        assert!(!after.like_downloads, "streaming path defaults to not downloading on like");
    }

    #[test]
    fn local_path_disables_streams_and_skips_setup_step() {
        let ctx = test_ctx();
        let mut onb = Onboarding::default();
        let mut state = ViewState::default();
        state.prefs = Prefs::first_start();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(392.0, 852.0));
        let mut t = 0.0;
        let mut run = |events: Vec<egui::Event>| -> Vec<Command> {
            t += 0.05;
            let mut out = Vec::new();
            let mut done = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), time: Some(t), events, ..Default::default() },
                |root| {
                    egui::CentralPanel::default().frame(egui::Frame::NONE).show(root, |ui| {
                        onb.show(ui, screen, SafeInsets::default(), &state, &mut out);
                    });
                },
            );
            done.textures_delta.clear();
            out
        };

        run(Vec::new());
        let local_pos = ctx.read_response(Id::new("onb-path-local")).expect("local card").rect.center();
        let mut cmds = run(vec![egui::Event::PointerMoved(local_pos)]);
        cmds.extend(run(vec![egui::Event::PointerButton {
            pos: local_pos,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        }]));
        cmds.extend(run(vec![egui::Event::PointerButton {
            pos: local_pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        }]));
        assert_eq!(onb.step, Step::Finish, "Local-only skips step 2 for a 2-step flow");
        assert_eq!(onb.total_steps(), 2);
        let edit = cmds.iter().find_map(|c| match c {
            Command::SetPref(PrefPatch::Edit { after, .. }) => Some(after),
            _ => None,
        });
        let after = edit.expect("local path edits prefs");
        assert!(!after.spotify_enabled && !after.youtube_enabled && !after.soundcloud_enabled && !after.deezer_enabled);
        assert!(after.library_only_downloaded && after.mixes_downloaded_only);
    }

    #[test]
    fn skip_clears_first_run_and_name_prompt() {
        let mut onb = Onboarding::default();
        let mut state = ViewState::default();
        state.prefs = Prefs::first_start();
        let mut out = Vec::new();
        onb.finish(false, &state, &mut out);
        assert!(out.contains(&Command::MeshClearPairing));
        assert!(out.contains(&Command::SetPref(PrefPatch::FirstRun(false))));
        assert!(out.contains(&Command::SetPref(PrefPatch::NamePrompt(false))));
        assert!(
            out.contains(&Command::SetPref(PrefPatch::LibraryOnlyDownloaded(false))),
            "skipping before picking Local must not trap the user in downloaded-only mode"
        );
        assert!(!onb.is_active(&state));

        // Skipping after explicitly choosing Local preserves the downloaded-only filter.
        let mut local_onb = Onboarding { path: Some(StartPath::Local), ..Default::default() };
        let mut local_out = Vec::new();
        local_onb.finish(false, &state, &mut local_out);
        assert!(!local_out.contains(&Command::SetPref(PrefPatch::LibraryOnlyDownloaded(false))));
    }

    #[test]
    fn mesh_step_renders_join_qr_copies_link_and_dispatches_invite_or_admit() {
        use crate::pair::fixtures::{invite_ticket, join_ticket};
        use nikgob_core::mesh_ticket::{pair_deep_link, pair_url};
        use nikgob_view::MeshPairingError;

        let ctx = test_ctx();
        let mut onb = Onboarding::default();
        let mut state = ViewState::default();
        state.prefs = Prefs::first_start();
        state.prefs.language = LangPref::En;
        state.mesh.enabled = true;
        state.mesh.running = true;
        state.mesh.code = Some("042917".into());
        let invite = invite_ticket();
        let join_me = join_ticket();
        state.mesh.join_qr_url = Some(pair_url(&join_me));
        state.mesh.join_deep_link = Some(pair_deep_link(&join_me));
        onb.shot_jump("mesh", 0.0);

        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(392.0, 1200.0));
        let mut t = 1.0;
        let mut run = |onb: &mut Onboarding, state: &ViewState, events: Vec<egui::Event>| {
            t += 0.05;
            let mut out = Vec::new();
            let mut page = PageOut::default();
            let mut done = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), time: Some(t), events, ..Default::default() },
                |root| {
                    egui::CentralPanel::default().frame(egui::Frame::NONE).show(root, |ui| {
                        page = onb.show(ui, screen, SafeInsets::default(), state, &mut out);
                    });
                },
            );
            done.textures_delta.clear();
            (page, out, done.shapes)
        };
        let mut tap_text = |onb: &mut Onboarding, state: &ViewState, label: &str| {
            let (_, _, shapes) = run(onb, state, Vec::new());
            let pos = shapes
                .iter()
                .rev()
                .find_map(|s| match &s.shape {
                    egui::Shape::Text(txt) if txt.galley.text() == label => {
                        Some(txt.galley.rect.translate(txt.pos.to_vec2()).center())
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing {label}"));
            let click = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            run(onb, state, vec![egui::Event::PointerMoved(pos)]);
            run(onb, state, vec![click(true)]);
            let (page, commands, _) = run(onb, state, vec![click(false)]);
            (page, commands)
        };

        let ms = mesh_in(Locale::En);
        let (page, _) = tap_text(&mut onb, &state, ms.qr_join_copy_link);
        assert_eq!(page.copy_text, state.mesh.join_qr_url);
        let (page, _) = tap_text(&mut onb, &state, "042 917");
        assert_eq!(page.copy_text.as_deref(), Some("042917"));

        let connect = mobile_in(Locale::En).connect;
        let pasted = pair_url(&invite);
        onb.ticket = pasted.clone();
        let (_, cmds) = tap_text(&mut onb, &state, connect);
        assert_eq!(cmds, [Command::MeshJoin { ticket: invite.clone() }]);
        assert_eq!(onb.ticket, pasted);

        state.mesh.pairing = MeshPairing::Failed(MeshPairingError::NoLink);
        let (_, cmds) = tap_text(&mut onb, &state, connect);
        assert_eq!(cmds, [Command::MeshJoin { ticket: invite }]);
        assert_eq!(onb.ticket, pasted);

        onb.ticket = join_me.clone();
        let (_, cmds) = tap_text(&mut onb, &state, connect);
        assert_eq!(cmds, [Command::MeshAdmitJoinTicket {
            ticket: join_me.clone(),
            scope: MeshScope::Owner,
        }]);
        assert_eq!(onb.ticket, join_me);
        state.mesh.pairing = MeshPairing::Working;
        run(&mut onb, &state, vec![]);
        assert_eq!(onb.ticket, join_me);
        state.mesh.paired = true;
        state.mesh.pairing = MeshPairing::Done { node_id: "pc".into() };
        run(&mut onb, &state, vec![]);
        assert!(onb.ticket.is_empty());

        let mut out = Vec::new();
        onb.finish(true, &state, &mut out);
        assert!(out.contains(&Command::MeshClearPairing));
    }

    #[test]
    fn run_setup_again_resets_onboarding_back_to_choose_step() {
        let mut onb = Onboarding::default();
        let mut state = ViewState::default();
        state.prefs = Prefs::first_start();
        onb.path = Some(StartPath::Stream);
        onb.go(Step::Finish, 1.0, 0.5);
        let mut out = Vec::new();
        onb.finish(true, &state, &mut out);
        assert!(!onb.is_active(&state));

        // Runtime applies FirstRun(false); is_active must clear stale wizard state.
        state.prefs.first_run = false;
        assert!(!onb.is_active(&state));
        assert_eq!(onb.step, Step::Choose);
        assert_eq!(onb.path, None);
        assert!(!onb.applied_local);

        // User taps "Run setup again" (FirstRun(true)); wizard opens cleanly at Step::Choose.
        state.prefs.first_run = true;
        assert!(onb.is_active(&state));
        assert_eq!(onb.step, Step::Choose);
        assert_eq!(onb.path, None);
    }

    #[test]
    fn back_from_local_and_skip_restores_streaming_flags() {
        let mut onb = Onboarding::default();
        let mut state = ViewState::default();
        state.prefs = Prefs::first_start();
        let mut out = Vec::new();

        onb.path = Some(StartPath::Local);
        onb.apply_path(StartPath::Local, &state.prefs, &mut out);
        for cmd in out.drain(..) {
            if let Command::SetPref(patch) = cmd {
                patch.apply(&mut state.prefs);
            }
        }
        onb.go(Step::Finish, 1.0, 1.0);
        assert!(!state.prefs.spotify_enabled && !state.prefs.youtube_enabled);
        assert!(state.prefs.library_only_downloaded && state.prefs.mixes_downloaded_only);

        // Going back to Choose clears path while remembering Local had been applied.
        assert!(onb.handle_back(2.0));
        assert_eq!(onb.step, Step::Choose);
        assert_eq!(onb.path, None);
        assert!(onb.applied_local);

        // Skipping from Choose restores streaming flags and clears downloaded-only filters.
        onb.finish(false, &state, &mut out);
        for cmd in &out {
            if let Command::SetPref(patch) = cmd {
                patch.apply(&mut state.prefs);
            }
        }
        assert!(
            state.prefs.spotify_enabled
                && state.prefs.youtube_enabled
                && state.prefs.deezer_enabled
                && state.prefs.soundcloud_enabled,
            "Skip after backing out of Local must restore streaming services"
        );
        assert!(!state.prefs.library_only_downloaded);
        assert!(!state.prefs.mixes_downloaded_only);
    }

    #[test]
    fn busy_quick_service_cards_offer_cancel_for_youtube_and_soundcloud() {
        use nikgob_view::AccountView;

        let ctx = test_ctx();
        let mut onb = Onboarding::default();
        let mut state = ViewState::default();
        state.prefs = Prefs::first_start();
        state.prefs.language = LangPref::En;
        state.accounts = [Service::Spotify, Service::Youtube, Service::Soundcloud]
            .into_iter()
            .map(|service| AccountView {
                service,
                registered: true,
                enabled: true,
                account: if service == Service::Spotify {
                    Account::LoggedOut
                } else {
                    Account::LoggingIn(None)
                },
                usable: false,
                busy: service != Service::Spotify,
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
        onb.shot_jump("stream", 0.0);

        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(360.0, 1200.0));
        let mut t = 1.0;
        let mut run = |events: Vec<egui::Event>| {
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
                    egui::CentralPanel::default().frame(egui::Frame::NONE).show(root, |ui| {
                        onb.show(ui, screen, SafeInsets::default(), &state, &mut out);
                    });
                },
            );
            done.textures_delta.clear();
            (out, done.shapes)
        };

        let (_, shapes) = run(Vec::new());
        // Verify Spotify Redirect URI renders cleanly without overflowing 360 dp.
        assert!(shapes.iter().any(|s| match &s.shape {
            egui::Shape::Text(txt) => txt.galley.text() == SPOTIFY_REDIRECT_URI,
            _ => false,
        }));
        for shape in &shapes {
            if let egui::Shape::Text(txt) = &shape.shape {
                let right = txt.pos.x + txt.galley.rect.right();
                assert!(right <= 360.5, "overflow at 360dp: {:?}", txt.galley.text());
            }
        }

        for service in [Service::Youtube, Service::Soundcloud] {
            let (_, shapes) = run(Vec::new());
            let card_rect = ctx
                .read_response(Id::new(("onb-svc", service.as_str())))
                .unwrap_or_else(|| panic!("missing service card for {service:?}"))
                .rect;
            let cancel_label = common_in(Locale::En).cancel;
            let pos = shapes
                .iter()
                .rev()
                .find_map(|s| match &s.shape {
                    egui::Shape::Text(txt) if txt.galley.text() == cancel_label => {
                        let r = txt.galley.rect.translate(txt.pos.to_vec2());
                        card_rect.contains(r.center()).then_some(r.center())
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing cancel button for {service:?}"));
            let click = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            run(vec![egui::Event::PointerMoved(pos)]);
            run(vec![click(true)]);
            let (cmds, _) = run(vec![click(false)]);
            assert_eq!(cmds, vec![Command::StreamLogout(service)]);
        }
    }
}
