//! «Сервисы»: Spotify, YouTube Music,
//! SoundCloud and the Deezer catalogue — each its switch and account, in
//! «Подробно» also the fallback sign-ins, Spotify's own key and sound, the
//! import of playlists and history —, the likes sent back, playlist sync,
//! the export files and the stream cache. A service that asked to wait
//! says until when (a blocker); nothing else explains itself.

use egui::{Sense, Stroke, Ui, Widget as _, vec2};
use nikgob_core::{
    i18n,
    streaming::{SPOTIFY_PREMIUM_REQUIRED, premium_required_in},
};
use nikgob_view::{
    Account, AccountView, Command, LoginInput, LoginPrompt, Prefs, Service, SoloistAction, SoloistPhase, SoloistStatus, ViewState,
};

use super::super::PageState;
use super::super::settings_help::{self, SettingId as Id};
use super::rows::{self, Note, dimmed, group, item, row, row_note, segments, switch};
use crate::{
    Icon, Theme, TypeRole,
    components::{Button, Card, Dialog, DialogAction, LoadingIndicator, Size, Style, Switch, TextField},
};

/// Where the user's own Spotify app is made and what it must allow.
const DASHBOARD: &str = "https://developer.spotify.com/dashboard";
const REDIRECT_URI: &str = "http://127.0.0.1:8989/login";
/// Where each user makes their own Spotify Soloist key (Premium only).
const SOLOIST_KEY_PAGE: &str = "https://developer.spotify.com/dashboard/soloist";

/// The step of Soloist's setup a dialog asks about.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SoloistDialog {
    #[default]
    None,
    Download,
    Key,
    Pair,
}

pub(super) fn show(ui: &mut Ui, state: &ViewState, p: &mut Prefs, pages: &mut PageState, out: &mut Vec<Command>) {
    let loc = rows::current_locale(ui.ctx());
    spotify(ui, state, p, pages, out);
    youtube(ui, state, p, pages, out);
    soundcloud(ui, state, p, pages, out);
    deezer(ui, state, p);
    integrations(ui, p, pages, out);

    let st = i18n::settings_tabs_in(loc);
    group(ui, st.g_likes);
    switch(ui, Id::PushLikes, &mut p.push_likes);
    segments(ui, Id::AlbumLike, p);
    segments(ui, Id::SingleLike, p);

    group(ui, st.g_playlists);
    segments(ui, Id::PlaylistSync, p);

    imports(ui, p, out);

    group(ui, st.g_streaming);
    super::storage::cache_jump_card(ui, state, p, pages, Id::StreamCache);
}

/// An account as its row's value: who is signed in, or why it cannot be
/// (not built in); nothing while signing in or signed out (the buttons
/// say it), and a failure shows under the row.
fn account_note(a: Option<&AccountView>, loc: i18n::Locale) -> Option<Note<'_>> {
    let Some(a) = a.filter(|a| a.registered) else {
        return Some(Note::Blocker(i18n::settings_tabs_in(loc).not_in_this_build));
    };
    match &a.account {
        Account::LoggedIn { name, .. } => Some(Note::Value(name.as_str())),
        _ => None,
    }
}

fn logged_in(a: Option<&AccountView>) -> bool {
    a.is_some_and(|a| a.account.is_logged_in())
}

/// Spotify works with Premium only: connected, its
/// sound, the import and «Выйти»; not connected, the steps to connect it
/// (the user's own key, then the sign-in) — in «Просто» one «Подключить»
/// that opens them.
fn spotify(ui: &mut Ui, state: &ViewState, p: &mut Prefs, pages: &mut PageState, out: &mut Vec<Command>) {
    let loc = rows::current_locale(ui.ctx());
    let st = i18n::settings_tabs_in(loc);
    let acc = state.account(Service::Spotify);
    let registered = acc.is_some_and(|a| a.registered);
    group(ui, "Spotify");
    switch(ui, Id::SpotifyEnabled, &mut p.spotify_enabled);
    let steps_shown = rows::shown(ui.ctx(), Id::SpotifyPersonal);
    let inline_steps_key = egui::Id::new("set-sp-simple-steps");
    let mut inline_steps = !steps_shown && ui.ctx().data(|d| d.get_temp::<bool>(inline_steps_key)).unwrap_or(false);
    dimmed(ui, !p.spotify_enabled, |ui| {
        let busy = acc.is_some_and(|a| a.busy || matches!(a.account, Account::LoggingIn(_)));
        let signed = logged_in(acc);
        row_note(ui, Id::Spotify, account_note(acc, loc), |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if busy {
                ui.add(LoadingIndicator::new().size(32.0));
            }
            if signed {
                if ui.add(Button::new(st.logout).icon(Icon::Logout).style(Style::Outlined).id_salt("sp-logout")).clicked() {
                    out.push(Command::StreamLogout(Service::Spotify));
                }
            } else if !busy
                && !steps_shown
                && ui
                    .add(
                        Button::new(st.connect)
                            .icon(Icon::Login)
                            .style(Style::Filled)
                            .selected(inline_steps)
                            .enabled(registered)
                            .id_salt("sp-connect"),
                    )
                    .clicked()
            {
                inline_steps = !inline_steps;
                ui.ctx().data_mut(|d| d.insert_temp(inline_steps_key, inline_steps));
            }
        });
        if let Some(a) = acc {
            login_prompt(ui, a, out);
            login_error(ui, a);
            paused_line(ui, a);
            refused_line(ui, a, !busy, out);
        }
        if !signed {
            if steps_shown {
                setup_steps(ui, p, pages, registered && !busy, out);
            } else if inline_steps {
                ui.add_space(4.0);
                Card::outlined().id_salt("sp-simple-setup-card").show(ui, |ui| {
                    ui.set_width(ui.available_width().min(620.0));
                    spotify_steps(ui, p, pages, registered && !busy, out);
                });
                ui.add_space(8.0);
            }
            return;
        }
        if inline_steps {
            ui.ctx().data_mut(|d| d.remove::<bool>(inline_steps_key));
        }
        // Signed in means Premium: the sound is one more consent away, or on.
        pages.sp_client_id.clear();
        let audio = acc.is_some_and(|a| a.audio);
        let soloist = acc.and_then(|a| a.soloist.clone()).filter(|s| s.phase != SoloistPhase::Unsupported);
        let on_soloist = soloist.as_ref().is_some_and(SoloistStatus::ready);
        dimmed(ui, on_soloist, |ui| {
            row(ui, Id::SpotifyPlayback, |ui| {
                if audio {
                    // Granted: the switch says so (it is not taken back here).
                    let mut on = true;
                    ui.add(Switch::new(&mut on).enabled(false).id_salt("sp-playback-on"));
                } else if ui
                    .add(
                        Button::new(st.enable_sound)
                            .icon(Icon::VolumeUp)
                            .style(Style::Tonal)
                            .enabled(!busy && !on_soloist)
                            .id_salt("sp-playback"),
                    )
                    .clicked()
                {
                    out.push(Command::StreamLogin { service: Service::Spotify, input: LoginInput::Playback });
                }
            });
        });
        // Only while Spotify is switched on: it is never downloaded otherwise.
        if let Some(st) = &soloist {
            soloist_row(ui, st, p.spotify_enabled, pages);
            if p.spotify_enabled {
                soloist_dialogs(ui, st, pages, out);
            }
        }
        import_row(ui, state, Service::Spotify, out);
        if let Some(a) = acc {
            reconnect_line(ui, a, !busy, out);
        }
    });
}

/// «Spotify Soloist»: the current setup step and any way to recover from it.
fn soloist_row(ui: &mut Ui, st: &SoloistStatus, can: bool, pages: &mut PageState) {
    let loc = rows::current_locale(ui.ctx());
    let t = i18n::settings_tabs_in(loc);
    let note = match &st.phase {
        SoloistPhase::NeedsKey if st.has_key => Some(Note::Error(t.key_rejected)),
        SoloistPhase::Pairing => Some(Note::Blocker(t.solo_waiting_pair)),
        SoloistPhase::Ready => Some(Note::Value(t.connected)),
        SoloistPhase::Failed(why) => Some(Note::Error(why.as_str())),
        _ => None,
    };
    row_note(ui, Id::SpotifySoloist, note, |ui| {
        let button = |ui: &mut Ui, label: &str, style: Style, salt: &str| {
            ui.add(Button::new(label).style(style).size(Size::S).enabled(can).id_salt(salt)).clicked()
        };
        let retry = |pages: &mut PageState| {
            pages.soloist_action = Some(SoloistAction::Retry);
            pages.soloist_flow = true;
            pages.soloist_pair_since = None;
        };
        match &st.phase {
            SoloistPhase::Downloading { done, total } => match total {
                Some(t) if *t > 0 => {
                    crate::components::wavy_progress(ui, "solo-download-progress", *done as f32 / *t as f32, 96.0);
                }
                _ => {
                    ui.add(LoadingIndicator::new().size(32.0));
                }
            },
            SoloistPhase::Starting => {
                ui.add(LoadingIndicator::new().size(32.0));
            }
            SoloistPhase::Absent | SoloistPhase::Unsupported => {
                if button(ui, t.download, Style::Tonal, "solo-download") {
                    pages.soloist_dialog = SoloistDialog::Download;
                }
            }
            SoloistPhase::NeedsKey => {
                if button(ui, t.enter_key, Style::Tonal, "solo-key") {
                    pages.soloist_dialog = SoloistDialog::Key;
                }
            }
            SoloistPhase::Pairing | SoloistPhase::Failed(_) => {
                let layout = egui::Layout::left_to_right(egui::Align::Center).with_main_wrap(true);
                ui.allocate_ui_with_layout(vec2(rows::column_room(ui), Size::S.height()), layout, |ui| {
                    ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                    if st.phase == SoloistPhase::Pairing {
                        if button(ui, t.connect, Style::Tonal, "solo-pair") {
                            pages.soloist_dialog = SoloistDialog::Pair;
                        }
                        if button(ui, t.reconnect, Style::Text, "solo-reconnect") {
                            retry(pages);
                        }
                    } else {
                        if button(ui, i18n::common_in(loc).retry, Style::Tonal, "solo-retry") {
                            retry(pages);
                        }
                        if st.has_key && button(ui, t.solo_change_key, Style::Text, "solo-change-key") {
                            pages.soloist_dialog = SoloistDialog::Key;
                        }
                    }
                });
            }
            SoloistPhase::Ready => {
                if button(ui, t.turn_off, Style::Outlined, "solo-off") {
                    pages.soloist_action = Some(SoloistAction::Disable);
                }
            }
            SoloistPhase::Off => {
                if button(ui, t.turn_on, Style::Tonal, "solo-on") {
                    pages.soloist_action = Some(SoloistAction::Enable);
                    pages.soloist_dialog = SoloistDialog::Pair;
                }
            }
        }
    });
}

/// Whether a recently submitted key was rejected fast enough that the UI never
/// saw an intermediate `Starting` frame (`NeedsKey -> NeedsKey`).
fn key_rejected_since_submit(submitted: Option<u64>, phase: &SoloistPhase, key_rejections: u64) -> bool {
    submitted.is_some_and(|n| *phase == SoloistPhase::NeedsKey && key_rejections > n)
}

impl SoloistDialog {
    /// Done and Retry can leave the old phase on screen until the runtime
    /// responds. Only a new request for the key, a newly incremented key
    /// rejection, or a new failure should reopen.
    fn advance(self, phase: &SoloistPhase, flow: bool, phase_changed: bool, key_reopen: bool) -> Self {
        match (self, phase) {
            (Self::None, SoloistPhase::NeedsKey) if flow && (phase_changed || key_reopen) => Self::Key,
            (Self::None, SoloistPhase::Pairing) if flow => Self::Pair,
            (Self::None, SoloistPhase::Failed(_)) if flow && phase_changed => Self::Pair,
            (Self::Pair, SoloistPhase::NeedsKey) => Self::Key,
            (Self::Pair, SoloistPhase::Ready) => Self::None,
            _ => self,
        }
    }
}

/// The setup's dialogs: the download asked first (also once by itself after
/// a Premium sign-in), then the key, then choosing the device in Spotify;
/// each opens by itself when the step before is done.
fn soloist_dialogs(ui: &mut Ui, st: &SoloistStatus, pages: &mut PageState, out: &mut Vec<Command>) {
    let loc = rows::current_locale(ui.ctx());
    let t = i18n::settings_tabs_in(loc);
    let c = i18n::common_in(loc);
    let phase_changed = pages.soloist_last_phase.as_ref() != Some(&st.phase);
    if st.phase == SoloistPhase::Pairing && pages.soloist_action != Some(SoloistAction::Retry) {
        pages.soloist_pair_since.get_or_insert_with(std::time::Instant::now);
    } else {
        pages.soloist_pair_since = None;
    }
    if !pages.soloist_flow || st.phase != SoloistPhase::NeedsKey {
        pages.soloist_key_submitted = None;
    }
    if let Some(a) = pages.soloist_action.take() {
        out.push(Command::Soloist(a));
    }
    let ctx = ui.ctx().clone();
    let key_reopen = key_rejected_since_submit(pages.soloist_key_submitted, &st.phase, st.key_rejections);
    if key_reopen {
        pages.soloist_key_submitted = None;
    }
    pages.soloist_dialog = pages.soloist_dialog.advance(&st.phase, pages.soloist_flow, phase_changed, key_reopen);
    if st.ready() {
        pages.soloist_flow = false;
    }
    if st.offer && !pages.soloist_offered && st.phase == SoloistPhase::Absent {
        pages.soloist_offered = true;
        pages.soloist_dialog = SoloistDialog::Download;
    }
    let mut open = true;
    match pages.soloist_dialog {
        SoloistDialog::None => {}
        SoloistDialog::Download => {
            let size = st
                .size
                .map_or_else(String::new, |b| i18n::settings_tabs::fmt_solo_size_in(loc, b));
            let r = Dialog::new("solo-dl-dialog", t.solo_sound_title)
                .icon(Icon::Download)
                .supporting(i18n::settings_tabs::fmt_solo_need_in(loc, &size))
                .action(t.not_now)
                .action(t.download)
                .show(&ctx, &mut open);
            if r.action == Some(1) {
                out.push(Command::Soloist(SoloistAction::Download));
                pages.soloist_flow = true;
            } else if r.action.is_some() || r.dismissed || !open {
                if st.offer {
                    out.push(Command::Soloist(SoloistAction::AnswerOffer));
                }
                pages.soloist_flow = false;
            }
            if r.action.is_some() || r.dismissed || !open {
                pages.soloist_dialog = SoloistDialog::None;
            }
        }
        SoloistDialog::Key => {
            let typed = pages.soloist_key.trim().to_owned();
            let valid = (8..=4096).contains(&typed.len()) && typed.bytes().all(|b| b.is_ascii_graphic());
            let refused = st.has_key && st.phase == SoloistPhase::NeedsKey;
            let r = Dialog::new("solo-key-dialog", t.solo_key_title)
                .max_width(480.0)
                .action(t.not_now)
                .action_with(DialogAction::new(c.done).enabled(valid))
                .show_with(&ctx, &mut open, |ui| {
                    soloist_steps(ui, false, |ui| soloist_key_steps(ui, &mut pages.soloist_key, refused));
                });
            if r.action == Some(1) && valid {
                out.push(Command::Soloist(SoloistAction::SetKey(typed)));
                pages.soloist_key.clear();
                pages.soloist_flow = true;
                pages.soloist_key_submitted = Some(st.key_rejections);
            } else if r.action.is_some() || r.dismissed || !open {
                pages.soloist_key.clear();
                pages.soloist_flow = false;
                pages.soloist_key_submitted = None;
            }
            if r.action.is_some() || r.dismissed || !open {
                pages.soloist_dialog = SoloistDialog::None;
            }
        }
        SoloistDialog::Pair => {
            let retry = if matches!(st.phase, SoloistPhase::Failed(_)) { c.retry } else { t.reconnect };
            let labels = [c.close, t.solo_change_key, retry];
            // Dialog's footer is one unwrapped row. Keep its 24 dp margins
            // inside and outside the card, and stack only when needed.
            let width = (ctx.content_rect().width() - 48.0).clamp(crate::components::dialog::MIN_WIDTH, 480.0);
            let actions_w = labels.iter().map(|&label| Button::new(label).natural_width(ui)).sum::<f32>() + 16.0;
            let stacked = actions_w > width - 48.0;
            let mut dialog = Dialog::new("solo-pair-dialog", t.solo_pair_title).max_width(480.0);
            if !stacked {
                dialog = dialog.action(c.close).action(t.solo_change_key).action(retry);
            }
            let mut stacked_action = None;
            let r = dialog.show_with(&ctx, &mut open, |ui| {
                soloist_steps(ui, stacked, |ui| {
                    soloist_pair_steps(ui, st, pages.soloist_pair_since);
                    if !stacked {
                        return;
                    }
                    ui.add_space(24.0);
                    ui.with_layout(egui::Layout::top_down(egui::Align::Max), |ui| {
                        ui.spacing_mut().item_spacing.y = 8.0;
                        for (i, label) in labels.into_iter().enumerate().rev() {
                            let b = Button::new(label).style(Style::Text).size(Size::S).id_salt(("solo-pair-action", i));
                            if ui.add(b).clicked() {
                                stacked_action = Some(i);
                            }
                        }
                    });
                });
            });
            soloist_pair_action(pages, out, r.action.or(stacked_action), r.dismissed || !open);
        }
    }
    pages.soloist_last_phase = Some(st.phase.clone());
}

/// Dialog clears open for every action, including Retry and Change key.
fn soloist_pair_action(pages: &mut PageState, out: &mut Vec<Command>, action: Option<usize>, closed: bool) {
    match action {
        Some(1) => {
            pages.soloist_dialog = SoloistDialog::Key;
            pages.soloist_flow = true;
        }
        Some(2) => {
            out.push(Command::Soloist(SoloistAction::Retry));
            pages.soloist_flow = true;
            pages.soloist_pair_since = None;
        }
        _ if action == Some(0) || closed => {
            pages.soloist_dialog = SoloistDialog::None;
            pages.soloist_flow = false;
        }
        _ => {}
    }
}

/// On narrow screens the stacked actions scroll with the steps. Otherwise
/// the dialog reserves its own footer below the scroll area.
fn soloist_steps(ui: &mut Ui, stacked: bool, add: impl FnOnce(&mut Ui)) {
    ui.add_space(12.0);
    let footer = if stacked { 0.0 } else { 24.0 + Size::S.height() };
    let room = ui.ctx().content_rect().height() - crate::ime_bottom(ui.ctx()) - ui.min_rect().height();
    // Give up the outer margins first when the keyboard leaves little room.
    let available = (room - 48.0 - footer).max(1.0);
    let body_h = (available - 32.0).max(60.0).min(available);
    egui::ScrollArea::vertical()
        .id_salt("solo-steps")
        .min_scrolled_height(body_h)
        .max_height(body_h)
        .auto_shrink([false, true])
        .show(ui, add);
}

fn soloist_key_steps(ui: &mut Ui, key: &mut String, refused: bool) {
    let loc = rows::current_locale(ui.ctx());
    let s = Theme::get(ui.ctx()).scheme;
    let t = i18n::settings_tabs_in(loc);
    step(ui, 1, t.solo_login_premium);
    numbered(ui, 2, 20.0, |ui| {
        ui.label(TypeRole::BodyMedium.style().rich_para(t.solo_create_key, s.on_surface));
        ui.add_space(4.0);
        let mut link = Button::new(t.solo_open_key_page).style(Style::Tonal).id_salt("solo-key-page");
        let spare = ui.available_width() - link.natural_width(ui);
        if spare >= Size::S.button_icon() + Size::S.gap() {
            link = link.icon(Icon::OpenInNew);
        } else if spare < 0.0 {
            link = link.width_delta(spare.max(-16.0));
        }
        if ui.add(link).clicked() {
            open_url(SOLOIST_KEY_PAGE);
        }
    });
    numbered(ui, 3, 20.0, |ui| {
        ui.label(TypeRole::BodyMedium.style().rich_para(t.solo_paste_here, s.on_surface));
        ui.add_space(4.0);
        let mut field = TextField::new(key, t.key_label).password(true);
        if refused {
            field = field.error(t.key_rejected);
        }
        let edit = field.width(ui.available_width().min(380.0)).id_salt("solo-key-field").show(ui);
        if edit.response.has_focus() && crate::ime_bottom(ui.ctx()) > 0.0 {
            ui.scroll_to_rect(edit.rect, None);
        }
    });
}

fn soloist_pair_steps(ui: &mut Ui, st: &SoloistStatus, since: Option<std::time::Instant>) {
    let loc = rows::current_locale(ui.ctx());
    let s = Theme::get(ui.ctx()).scheme;
    let t = i18n::settings_tabs_in(loc);
    step(ui, 1, t.solo_pair_step1);
    step(ui, 2, &i18n::settings_tabs::fmt_pick_device_in(loc, &st.device_name));
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        if let SoloistPhase::Failed(why) = &st.phase {
            Icon::Error.widget(false, s.error, 18.0).ui(ui);
            ui.add(egui::Label::new(TypeRole::BodyMedium.style().rich_para(why, s.error)).wrap());
        } else {
            ui.add(LoadingIndicator::new().size(20.0));
            ui.add(egui::Label::new(TypeRole::BodyMedium.style().rich_para(t.solo_pair_waiting, s.on_surface_variant)).wrap());
            ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));
        }
    });
    if since.is_some_and(|start| start.elapsed() >= std::time::Duration::from_secs(25)) {
        ui.add_space(8.0);
        ui.add(egui::Label::new(TypeRole::BodySmall.style().rich_para(t.solo_pair_slow_hint, s.on_surface_variant)).wrap());
    }
}

/// Not connected: the numbered steps to it — the user's own app on Spotify
/// for Developers (Spotify lets it work only for a Premium owner), its
/// Client ID, the sign-in in the browser. What it takes is in the ⓘ.
fn setup_steps(ui: &mut Ui, p: &Prefs, pages: &mut PageState, can: bool, out: &mut Vec<Command>) {
    rows::titled(ui, Id::SpotifyPersonal, |ui| {
        ui.set_max_width(ui.available_width().min(640.0));
        ui.add_space(8.0);
        spotify_steps(ui, p, pages, can, out);
        ui.add_space(8.0);
    });
}

/// The steps themselves, numbered (the first run shows them too).
pub(crate) fn spotify_steps(ui: &mut Ui, p: &Prefs, pages: &mut PageState, can: bool, out: &mut Vec<Command>) {
    let loc = rows::current_locale(ui.ctx());
    let s = Theme::get(ui.ctx()).scheme;
    let t = i18n::settings_tabs_in(loc);
    numbered(ui, 1, 32.0, |ui| {
        if ui.add(Button::new(t.open_dashboard).icon(Icon::OpenInNew).style(Style::Tonal).id_salt("sp-dash")).clicked() {
            open_url(DASHBOARD);
        }
    });
    numbered(ui, 2, 20.0, |ui| {
        ui.label(TypeRole::BodyMedium.style().rich_para(t.create_app, s.on_surface));
        ui.allocate_ui_with_layout(vec2(ui.available_width(), 36.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.label(TypeRole::BodyMedium.emphasized().rich(REDIRECT_URI, s.on_surface));
            copy_button(ui, "sp-redirect-copy", REDIRECT_URI);
        });
        ui.label(TypeRole::BodyMedium.style().rich_para(t.mark_apis, s.on_surface));
    });
    numbered(ui, 3, 20.0, |ui| {
        ui.label(TypeRole::BodyMedium.style().rich_para(t.copy_client_id, s.on_surface));
        ui.add_space(4.0);
        let placeholder = if p.spotify_personal_app { t.saved } else { t.chars32 };
        TextField::new(&mut pages.sp_client_id, "Client ID")
            .placeholder(placeholder)
            .width(ui.available_width().min(420.0))
            .id_salt("sp-client-id")
            .show(ui);
    });
    let id = pages.sp_client_id.trim().to_owned();
    let typed = id.len() >= 16;
    numbered(ui, 4, 40.0, |ui| {
        if ui
            .add(
                Button::new(t.login_spotify)
                    .icon(Icon::Login)
                    .style(Style::Filled)
                    .size(Size::M)
                    .enabled(can && (typed || p.spotify_personal_app))
                    .id_salt("sp-login"),
            )
            .clicked()
        {
            // The typed key, else the saved one; it is kept once the
            // sign-in works.
            let input = if typed { LoginInput::PersonalApp { client_id: id.clone() } } else { LoginInput::Browser };
            out.push(Command::StreamLogin { service: Service::Spotify, input });
        }
    });
}

/// A numbered step of text.
pub(crate) fn step(ui: &mut Ui, n: u32, text: &str) {
    let s = Theme::get(ui.ctx()).scheme;
    numbered(ui, n, 20.0, |ui| {
        ui.label(TypeRole::BodyMedium.style().rich_para(text, s.on_surface));
    });
}

/// A numbered step: the number in a small tonal circle, centred on the
/// first line (`line` high), and the step's content beside it.
pub(crate) fn numbered(ui: &mut Ui, n: u32, line: f32, add: impl FnOnce(&mut Ui)) {
    let s = Theme::get(ui.ctx()).scheme;
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 12.0;
        let (r, _) = ui.allocate_exact_size(vec2(24.0, line.max(24.0)), Sense::hover());
        let c = egui::pos2(r.center().x, r.top() + line.max(24.0) / 2.0);
        ui.painter().circle_filled(c, 12.0, s.secondary_container);
        ui.painter().text(c, egui::Align2::CENTER_CENTER, n.to_string(), TypeRole::LabelLarge.font_id(), s.on_secondary_container);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            add(ui);
        });
    });
    ui.add_space(12.0);
}

/// «Spotify просит подождать до 14:05»: the service paused our calls (a
/// blocker: its search and pages are silent until then).
pub(crate) fn paused_line(ui: &mut Ui, a: &AccountView) {
    let loc = rows::current_locale(ui.ctx());
    let s = Theme::get(ui.ctx()).scheme;
    if let Some(hm) = &a.paused_until_hm {
        let w = ui.available_width();
        ui.allocate_ui_with_layout(vec2(w, 20.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            Icon::HourglassEmpty.widget(false, s.on_surface_variant, 18.0).ui(ui);
            ui.add(
                egui::Label::new(
                    TypeRole::BodyMedium
                        .style()
                        .rich_para(i18n::settings_tabs::fmt_asks_wait_until_in(loc, &a.service.display_name(), hm), s.on_surface_variant),
                )
                .wrap(),
            );
        });
        ui.add_space(8.0);
    }
}

/// The service keeps refusing this account's sound (Spotify's audio keys):
/// until when (an error), and «Повторить» to ask again now.
fn refused_line(ui: &mut Ui, a: &AccountView, can: bool, out: &mut Vec<Command>) {
    let loc = rows::current_locale(ui.ctx());
    let s = Theme::get(ui.ctx()).scheme;
    let Some(hm) = &a.audio_refused_until_hm else { return };
    let w = ui.available_width();
    ui.allocate_ui_with_layout(vec2(w, Size::S.height()), egui::Layout::left_to_right(egui::Align::Center), |ui| {
        Icon::Error.widget(false, s.error, 18.0).ui(ui);
        let text = i18n::settings_tabs::fmt_no_audio_until_in(loc, &a.service.display_name(), hm);
        ui.add(egui::Label::new(TypeRole::BodyMedium.style().rich_para(text, s.error)).wrap());
        if ui
            .add(Button::new(i18n::common_in(loc).retry).style(Style::Text).size(Size::S).enabled(can).id_salt(("retry-audio", a.service.as_str())))
            .clicked()
        {
            out.push(Command::RetryStreamAudio(a.service));
        }
    });
    ui.add_space(8.0);
}

/// A feed of the service's suggestions that needs a new sign-in: why (a
/// blocker), with a quiet way to do it. How the feed goes otherwise is not
/// said.
fn reconnect_line(ui: &mut Ui, a: &AccountView, can: bool, out: &mut Vec<Command>) {
    let loc = rows::current_locale(ui.ctx());
    let s = Theme::get(ui.ctx()).scheme;
    let Some(note) = &a.suggestions_note else { return };
    let w = ui.available_width();
    ui.allocate_ui_with_layout(vec2(w, Size::S.height()), egui::Layout::left_to_right(egui::Align::Center), |ui| {
        Icon::Info.widget(false, s.on_surface_variant, 18.0).ui(ui);
        ui.add(egui::Label::new(TypeRole::BodyMedium.style().rich_para(note, s.on_surface_variant)).wrap());
        if ui
            .add(Button::new(i18n::settings_tabs_in(loc).reconnect).style(Style::Text).size(Size::S).enabled(can).id_salt(("reconnect", a.service.as_str())))
            .clicked()
        {
            out.push(Command::StreamLogin { service: a.service, input: LoginInput::Browser });
        }
    });
    ui.add_space(8.0);
}

/// «Плейлисты и история» of a signed-in service: its own playlists and
/// recent plays (its likes come by themselves after the sign-in).
fn import_row(ui: &mut Ui, state: &ViewState, service: Service, out: &mut Vec<Command>) {
    let loc = rows::current_locale(ui.ctx());
    let id = match service {
        Service::Spotify => Id::ImportSpotify,
        Service::Youtube | Service::Deezer => Id::ImportYouTube,
        Service::Soundcloud => Id::ImportSoundCloud,
    };
    let ready = state.prefs.service_enabled(service);
    row(ui, id, |ui| {
        if ui
            .add(Button::new(i18n::settings_tabs_in(loc).import).icon(Icon::Download).style(Style::Tonal).enabled(ready).id_salt(("import", service.as_str())))
            .clicked()
        {
            out.push(Command::ImportFromService(service));
        }
    });
}

/// The browser step of a running login: the link (the browser may not
/// have opened by itself) with «Открыть» and «Копировать», or a device code.
pub(crate) fn login_prompt(ui: &mut Ui, a: &AccountView, out: &mut Vec<Command>) {
    let loc = rows::current_locale(ui.ctx());
    let s = Theme::get(ui.ctx()).scheme;
    let t = i18n::settings_tabs_in(loc);
    let c = i18n::common_in(loc);
    let Account::LoggingIn(Some(prompt)) = &a.account else { return };
    let salt = a.service.as_str();
    let (url, code) = match prompt {
        LoginPrompt::OpenUrl(u) => (u.as_str(), None),
        LoginPrompt::DeviceCode { url, code } => (url.as_str(), Some(code.as_str())),
        LoginPrompt::Window(text) => {
            window_prompt(ui, a, text, out);
            return;
        }
    };
    Card::outlined().id_salt(("login-prompt", salt)).show(ui, |ui| {
        ui.set_width(ui.available_width().min(640.0));
        ui.label(TypeRole::TitleSmall.style().rich(t.finish_in_browser, s.on_surface));
        ui.label(TypeRole::BodyMedium.style().rich_para(
            match code {
                Some(_) => t.open_page_enter_code,
                None => t.browser_not_opened,
            },
            s.on_surface_variant,
        ));
        if let Some(c) = code {
            ui.add_space(4.0);
            ui.label(TypeRole::HeadlineSmall.emphasized().rich(c, s.primary));
        }
        ui.add_space(4.0);
        ui.add(egui::Label::new(TypeRole::BodySmall.style().rich(url, s.primary)).truncate());
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if ui.add(Button::new(c.open).icon(Icon::OpenInNew).style(Style::Tonal).size(Size::S).id_salt(("login-open", salt))).clicked() {
                open_url(url);
            }
            copy_button(ui, ("login-copy", salt), code.unwrap_or(url));
            if ui.add(Button::new(c.cancel).style(Style::Text).size(Size::S).id_salt(("login-cancel", salt))).clicked() {
                out.push(Command::StreamLogout(a.service));
            }
        });
    });
    ui.add_space(8.0);
}

/// The app's own sign-in window is open: what to do there, and «Отмена»
/// (closes it; the window's saved Google session stays).
fn window_prompt(ui: &mut Ui, a: &AccountView, text: &str, out: &mut Vec<Command>) {
    let loc = rows::current_locale(ui.ctx());
    let s = Theme::get(ui.ctx()).scheme;
    let t = i18n::settings_tabs_in(loc);
    let salt = a.service.as_str();
    Card::outlined().id_salt(("login-window", salt)).show(ui, |ui| {
        ui.set_width(ui.available_width().min(640.0));
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            Icon::OpenInNew.widget(false, s.primary, 20.0).ui(ui);
            ui.label(TypeRole::TitleSmall.style().rich(t.finish_in_window, s.on_surface));
        });
        ui.add_space(4.0);
        ui.label(TypeRole::BodyMedium.style().rich_para(text, s.on_surface_variant));
        ui.add_space(8.0);
        if ui.add(Button::new(i18n::common_in(loc).cancel).style(Style::Text).size(Size::S).id_salt(("login-window-cancel", salt))).clicked() {
            out.push(Command::StreamLogout(a.service));
        }
    });
    ui.add_space(8.0);
}

pub(crate) fn login_error(ui: &mut Ui, a: &AccountView) {
    let s = Theme::get(ui.ctx()).scheme;
    let text = a.error.clone().or_else(|| match &a.account {
        Account::Failed(m) => Some(m.clone()),
        _ => None,
    });
    if let Some(t) = text {
        // No Premium is not a fault to fix here: said quietly in every locale.
        let is_premium_note = t == SPOTIFY_PREMIUM_REQUIRED
            || t == premium_required_in(i18n::Locale::Ru)
            || t == premium_required_in(i18n::Locale::En);
        let (icon, color) = if is_premium_note { (Icon::Info, s.on_surface_variant) } else { (Icon::Error, s.error) };
        ui.horizontal(|ui| {
            icon.widget(false, color, 18.0).ui(ui);
            ui.add(egui::Label::new(TypeRole::BodyMedium.style().rich_para(t, color)).wrap());
        });
        ui.add_space(8.0);
    }
}

/// Deezer: a catalogue without an account; one switch (and the line of a
/// pause).
fn deezer(ui: &mut Ui, state: &ViewState, p: &mut Prefs) {
    group(ui, "Deezer");
    switch(ui, Id::DeezerEnabled, &mut p.deezer_enabled);
    if p.deezer_enabled
        && let Some(a) = state.account(Service::Deezer)
    {
        paused_line(ui, a);
    }
}

/// Discord Rich Presence and Scrobbling (ListenBrainz + Last.fm).
fn integrations(ui: &mut Ui, p: &mut Prefs, pages: &mut PageState, out: &mut Vec<Command>) {
    let loc = rows::current_locale(ui.ctx());
    let st = i18n::settings_tabs_in(loc);
    group(ui, st.g_integrations);

    switch(ui, Id::DiscordRpc, &mut p.discord_rpc);

    // ListenBrainz scrobbling.
    switch(ui, Id::ScrobbleListenbrainz, &mut p.scrobble_listenbrainz);
    if p.scrobble_listenbrainz && rows::shown(ui.ctx(), Id::ScrobbleListenbrainz) {
        let s = Theme::get(ui.ctx()).scheme;
        Card::outlined().id_salt("lb-scrobble-card").show(ui, |ui| {
            ui.set_width(ui.available_width().min(640.0));
            ui.label(TypeRole::BodySmall.style().rich_para(st.lb_token_hint, s.on_surface_variant));
            ui.add_space(6.0);
            rows::block(ui, Id::ListenbrainzToken, |ui| {
                let mut field = TextField::new(&mut pages.listenbrainz_token, st.token_label).password(true);
                if p.listenbrainz_configured {
                    field = field.placeholder(st.saved);
                }
                field.width(ui.available_width().min(420.0)).id_salt("svc-lb-token").show(ui);
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if ui
                        .add(
                            Button::new(i18n::common_in(loc).save)
                                .style(Style::Tonal)
                                .size(Size::S)
                                .enabled(!pages.listenbrainz_token.trim().is_empty())
                                .id_salt("svc-lb-save"),
                        )
                        .clicked()
                    {
                        out.push(Command::SetListenbrainzToken(std::mem::take(&mut pages.listenbrainz_token).trim().to_owned()));
                    }
                    if p.listenbrainz_configured
                        && ui
                            .add(Button::new(st.remove_token).style(Style::Text).size(Size::S).id_salt("svc-lb-clear"))
                            .clicked()
                    {
                        pages.listenbrainz_token.clear();
                        out.push(Command::SetListenbrainzToken(String::new()));
                    }
                });
            });
        });
        ui.add_space(6.0);
    }

    // Last.fm scrobbling.
    switch(ui, Id::ScrobbleLastfm, &mut p.scrobble_lastfm);
    let lfm_note = if p.lastfm_session_configured {
        Some(Note::Value(st.connected))
    } else if p.lastfm_auth_pending {
        Some(Note::Value(st.lfm_waiting_browser))
    } else {
        None
    };
    let has_lfm_creds = p.lastfm_configured || p.lastfm_secret_configured;
    fn clear_lfm_creds(p: &Prefs, pages: &mut PageState, out: &mut Vec<Command>) {
        pages.lastfm_key.clear();
        pages.lastfm_secret.clear();
        if p.lastfm_session_configured || p.lastfm_auth_pending {
            out.push(Command::LastfmLogout);
        }
        if p.lastfm_configured {
            out.push(Command::SetLastfmKey(String::new()));
        }
        if p.lastfm_secret_configured {
            out.push(Command::SetLastfmSecret(String::new()));
        }
    }
    if rows::shown(ui.ctx(), Id::ScrobbleLastfm)
        && (p.scrobble_lastfm || p.lastfm_session_configured || p.lastfm_auth_pending)
    {
        row_note(ui, Id::LastfmAuth, lfm_note, |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if p.lastfm_session_configured {
                if ui
                    .add(Button::new(st.logout).icon(Icon::Logout).style(Style::Outlined).id_salt("lfm-logout"))
                    .clicked()
                {
                    out.push(Command::LastfmLogout);
                }
                if has_lfm_creds
                    && ui
                        .add(Button::new(st.remove_keys).style(Style::Text).size(Size::S).id_salt("lfm-clear-creds"))
                        .clicked()
                {
                    clear_lfm_creds(p, pages, out);
                }
            } else {
                let can_auth = p.lastfm_configured && p.lastfm_secret_configured;
                if p.lastfm_auth_pending {
                    if ui
                        .add(Button::new(st.lfm_confirm_signin).icon(Icon::Check).style(Style::Filled).id_salt("lfm-auth-finish"))
                        .clicked()
                    {
                        out.push(Command::LastfmAuthFinish);
                    }
                }
                let start_lbl = if p.lastfm_auth_pending { st.lfm_open_again } else { st.lfm_signin };
                let btn_style = if p.lastfm_auth_pending { Style::Text } else { Style::Filled };
                if ui
                    .add(Button::new(start_lbl).icon(Icon::Login).style(btn_style).enabled(can_auth).id_salt("lfm-auth-start"))
                    .clicked()
                {
                    out.push(Command::LastfmAuthStart);
                }
            }
        });

        if !p.lastfm_session_configured {
            let s = Theme::get(ui.ctx()).scheme;
            Card::outlined().id_salt("lfm-scrobble-card").show(ui, |ui| {
                ui.set_width(ui.available_width().min(640.0));
                ui.label(TypeRole::BodySmall.style().rich_para(st.lfm_api_hint, s.on_surface_variant));
                ui.add_space(6.0);
                rows::block(ui, Id::LastfmKey, |ui| {
                    let mut key_field = TextField::new(&mut pages.lastfm_key, st.api_key_label).password(true);
                    if p.lastfm_configured {
                        key_field = key_field.placeholder(st.saved);
                    }
                    key_field.width(ui.available_width().min(420.0)).id_salt("svc-lfm-key").show(ui);
                });
                ui.add_space(6.0);
                rows::block(ui, Id::LastfmSecret, |ui| {
                    let mut sec_field = TextField::new(&mut pages.lastfm_secret, "Shared Secret").password(true);
                    if p.lastfm_secret_configured {
                        sec_field = sec_field.placeholder(st.saved);
                    }
                    sec_field.width(ui.available_width().min(420.0)).id_salt("svc-lfm-secret").show(ui);
                });
                ui.add_space(6.0);
                let can_save = !pages.lastfm_key.trim().is_empty() || !pages.lastfm_secret.trim().is_empty();
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if ui
                        .add(Button::new(i18n::common_in(loc).save).style(Style::Tonal).size(Size::S).enabled(can_save).id_salt("svc-lfm-save"))
                        .clicked()
                    {
                        let k = std::mem::take(&mut pages.lastfm_key).trim().to_owned();
                        if !k.is_empty() {
                            out.push(Command::SetLastfmKey(k));
                        }
                        let sec = std::mem::take(&mut pages.lastfm_secret).trim().to_owned();
                        if !sec.is_empty() {
                            out.push(Command::SetLastfmSecret(sec));
                        }
                    }
                    if has_lfm_creds
                        && ui
                            .add(Button::new(st.remove_keys).style(Style::Text).size(Size::S).id_salt("svc-lfm-clear"))
                            .clicked()
                    {
                        clear_lfm_creds(p, pages, out);
                    }
                    if ui
                        .add(Button::new("last.fm/api").icon(Icon::OpenInNew).style(Style::Text).size(Size::S).id_salt("svc-lfm-open"))
                        .clicked()
                    {
                        open_url("https://www.last.fm/api/account/create");
                    }
                });
            });
            ui.add_space(6.0);
        }
    }
}

fn youtube(ui: &mut Ui, state: &ViewState, p: &mut Prefs, pages: &mut PageState, out: &mut Vec<Command>) {
    let loc = rows::current_locale(ui.ctx());
    let st = i18n::settings_tabs_in(loc);
    let acc = state.account(Service::Youtube);
    let registered = acc.is_some_and(|a| a.registered);
    group(ui, "YouTube Music");
    switch(ui, Id::YouTubeEnabled, &mut p.youtube_enabled);
    let fallback = rows::shown(ui.ctx(), Id::YouTubeCookies);
    dimmed(ui, !p.youtube_enabled, |ui| {
        let busy = acc.is_some_and(|a| a.busy || matches!(a.account, Account::LoggingIn(_)));
        row_note(ui, Id::YouTube, account_note(acc, loc), |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if busy {
                ui.add(LoadingIndicator::new().size(32.0));
            }
            if logged_in(acc) {
                if ui.add(Button::new(st.logout).icon(Icon::Logout).style(Style::Outlined).id_salt("yt-logout")).clicked() {
                    out.push(Command::StreamLogout(Service::Youtube));
                }
            } else if !busy {
                // The Google window first (lined up with the other
                // controls), the cookies form as the smaller fallback
                // («Подробно»).
                if ui
                    .add(Button::new(st.login_google).icon(Icon::Login).style(Style::Filled).enabled(registered).id_salt("yt-login"))
                    .clicked()
                {
                    pages.yt_form = false;
                    out.push(Command::StreamLogin { service: Service::Youtube, input: LoginInput::Browser });
                }
                if fallback
                    && ui
                        .add(
                            Button::new(st.paste_cookies)
                                .style(Style::Text)
                                .size(Size::S)
                                .selected(pages.yt_form)
                                .enabled(registered)
                                .id_salt("yt-cookies-open"),
                        )
                        .clicked()
                {
                    pages.yt_form = !pages.yt_form;
                }
            }
        });
        if let Some(a) = acc {
            login_prompt(ui, a, out);
            login_error(ui, a);
            paused_line(ui, a);
        }
        if logged_in(acc) {
            import_row(ui, state, Service::Youtube, out);
        }
        if let Some(a) = acc {
            reconnect_line(ui, a, !busy, out);
        }
        if !logged_in(acc) && (pages.yt_form || p.youtube_cookies_set) {
            cookies_form(ui, p, pages, registered && !busy, out);
        }
    });
}

/// SoundCloud: the switch, the account (its sign-in window; the token as
/// the fallback in «Подробно»), the import.
fn soundcloud(ui: &mut Ui, state: &ViewState, p: &mut Prefs, pages: &mut PageState, out: &mut Vec<Command>) {
    let loc = rows::current_locale(ui.ctx());
    let st = i18n::settings_tabs_in(loc);
    let acc = state.account(Service::Soundcloud);
    let registered = acc.is_some_and(|a| a.registered);
    group(ui, "SoundCloud");
    switch(ui, Id::SoundCloudEnabled, &mut p.soundcloud_enabled);
    let fallback = rows::shown(ui.ctx(), Id::SoundCloudToken);
    dimmed(ui, !p.soundcloud_enabled, |ui| {
        let busy = acc.is_some_and(|a| a.busy || matches!(a.account, Account::LoggingIn(_)));
        row_note(ui, Id::SoundCloud, account_note(acc, loc), |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if busy {
                ui.add(LoadingIndicator::new().size(32.0));
            }
            if logged_in(acc) {
                if ui.add(Button::new(st.logout).icon(Icon::Logout).style(Style::Outlined).id_salt("sc-logout")).clicked() {
                    out.push(Command::StreamLogout(Service::Soundcloud));
                }
            } else if !busy {
                if ui
                    .add(
                        Button::new(st.login)
                            .icon(Icon::Login)
                            .style(Style::Filled)
                            .enabled(registered && p.soundcloud_enabled)
                            .id_salt("sc-login"),
                    )
                    .clicked()
                {
                    pages.sc_form = false;
                    out.push(Command::StreamLogin { service: Service::Soundcloud, input: LoginInput::Browser });
                }
                if fallback
                    && ui
                        .add(
                            Button::new(st.paste_token)
                                .style(Style::Text)
                                .size(Size::S)
                                .selected(pages.sc_form)
                                .enabled(registered && p.soundcloud_enabled)
                                .id_salt("sc-token-open"),
                        )
                        .clicked()
                {
                    pages.sc_form = !pages.sc_form;
                }
            }
        });
        if let Some(a) = acc {
            login_prompt(ui, a, out);
            login_error(ui, a);
            paused_line(ui, a);
        }
        if logged_in(acc) {
            import_row(ui, state, Service::Soundcloud, out);
        }
        if let Some(a) = acc {
            reconnect_line(ui, a, !busy, out);
        }
        if !logged_in(acc) && pages.sc_form {
            let can = registered && !busy && p.soundcloud_enabled;
            item(ui, Id::SoundCloudToken, |ui| {
                token_fields(ui, pages, can, true, out);
                ui.add_space(8.0);
            });
        }
    });
}

/// SoundCloud's token login: the field (its ⓘ beside it with `help`) and
/// «Войти» — Настройки' and the first run's.
pub(crate) fn token_fields(ui: &mut Ui, pages: &mut PageState, can: bool, help: bool, out: &mut Vec<Command>) {
    let loc = rows::current_locale(ui.ctx());
    ui.allocate_ui_with_layout(
        vec2(ui.available_width(), crate::components::textfield::HEIGHT),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            TextField::new(&mut pages.sc_token, "oauth_token")
                .password(true)
                .width(ui.available_width().min(420.0))
                .id_salt("sc-token")
                .show(ui);
            if help {
                settings_help::help_button(ui, Id::SoundCloudToken);
            }
        },
    );
    ui.add_space(8.0);
    let text = pages.sc_token.trim().to_owned();
    if ui.add(Button::new(i18n::settings_tabs_in(loc).login).style(Style::Filled).enabled(can && !text.is_empty()).id_salt("sc-token-login")).clicked() {
        out.push(Command::StreamLogin { service: Service::Soundcloud, input: LoginInput::Cookies(text) });
        pages.sc_token.clear();
        pages.sc_form = false;
    }
}

/// The cookies login: how to get them, a paste field and a file picker.
fn cookies_form(ui: &mut Ui, p: &Prefs, pages: &mut PageState, can: bool, out: &mut Vec<Command>) {
    let loc = rows::current_locale(ui.ctx());
    let s = Theme::get(ui.ctx()).scheme;
    item(ui, Id::YouTubeCookies, |ui| {
        Card::filled().id_salt("yt-cookies").show(ui, |ui| {
            ui.set_width(ui.available_width().min(640.0));
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.label(TypeRole::TitleSmall.style().rich(i18n::settings_tabs_in(loc).cookies_title, s.on_surface));
                settings_help::help_button(ui, Id::YouTubeCookies);
            });
            ui.add_space(4.0);
            cookies_fields(ui, p, pages, can, out);
        });
        ui.add_space(8.0);
    });
}

/// The cookies login's steps, paste field, file picker and «Войти» —
/// Настройки' card and the first run's.
pub(crate) fn cookies_fields(ui: &mut Ui, p: &Prefs, pages: &mut PageState, can: bool, out: &mut Vec<Command>) {
    let loc = rows::current_locale(ui.ctx());
    let s = Theme::get(ui.ctx()).scheme;
    let t = i18n::settings_tabs_in(loc);
    step(ui, 1, t.cookies_step1);
    step(ui, 2, t.cookies_step2);
    step(ui, 3, t.cookies_step3);
    ui.add_space(4.0);
    let frame = egui::Frame::new()
        .fill(s.surface_container_low)
        .stroke(Stroke::new(1.0, s.outline_variant))
        .corner_radius(egui::CornerRadius::same(8))
        .inner_margin(egui::Margin::same(10));
    frame.show(ui, |ui| {
        // Saved ones are not shown back: the field says they are there.
        let hint = if p.youtube_cookies_set { t.cookies_saved } else { "# Netscape HTTP Cookie File\n.youtube.com\tTRUE\t/\tTRUE\t…" };
        ui.add(
            egui::TextEdit::multiline(&mut pages.yt_cookies)
                .id_salt("yt-cookies-text")
                .hint_text(TypeRole::BodyMedium.style().rich(hint, s.on_surface_variant))
                .font(TypeRole::BodySmall.font_id())
                .text_color(s.on_surface)
                .frame(egui::Frame::NONE)
                .desired_rows(4)
                .desired_width(f32::INFINITY),
        );
    });
    ui.add_space(8.0);
    let pick_key = egui::Id::new("yt-cookies-picked-file");
    if let Some(f) = super::super::dialogs::take_picked_file(ui.ctx(), pick_key) {
        match read_cookies_file_capped(&f) {
            Ok(text) => pages.yt_cookies = text,
            Err(e) => log::warn!("cannot read {}: {e}", f.display()),
        }
    }
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        if ui
            .add(Button::new(t.pick_cookies_file).icon(Icon::UploadFile).style(Style::Outlined).id_salt("yt-cookies-file"))
            .clicked()
        {
            let title = t.cookies_file_title.to_owned();
            super::super::dialogs::pick_file_into(ui.ctx(), pick_key, move |d| {
                d.set_title(title).add_filter("cookies.txt", &["txt"])
            });
        }
        let text = pages.yt_cookies.trim().to_owned();
        if ui.add(Button::new(t.login).style(Style::Filled).enabled(can && !text.is_empty()).id_salt("yt-cookies-login")).clicked() {
            out.push(Command::StreamLogin { service: Service::Youtube, input: LoginInput::Cookies(text) });
            pages.yt_cookies.clear();
            pages.yt_form = false;
        }
        if p.youtube_cookies_set && ui.add(Button::new(t.forget_cookies).style(Style::Text).id_salt("yt-cookies-clear")).clicked() {
            out.push(Command::SetStreamSecrets { spotify_client_id: None, youtube_cookies: Some(String::new()) });
        }
    });
}

/// «Импорт истории»: the export files (years of listening; with a brief inline
/// format hint and full instructions in the ⓘ) and the YouTube Music library's songs.
fn imports(ui: &mut Ui, p: &mut Prefs, out: &mut Vec<Command>) {
    let loc = rows::current_locale(ui.ctx());
    let t = i18n::settings_tabs_in(loc);
    let exp = i18n::export_import_in(loc);
    let hint = match loc {
        i18n::Locale::Ru => "Подходит .zip или папка: Spotify («Расширенная история стриминга») и Google Takeout (YouTube / YouTube Music).",
        i18n::Locale::En => "Accepts a .zip or folder: Spotify (“Extended streaming history”) and Google Takeout (YouTube / YouTube Music).",
    };
    group(ui, t.g_import_history);
    row(ui, Id::ImportFiles, |ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        if ui.add(Button::new(t.folder_btn).icon(Icon::Folder).style(Style::Tonal).id_salt("import-dir")).clicked() {
            super::super::dialogs::folder(|d| d.set_title(t.import_dir_title), Command::PreviewExportFiles, out);
        }
        if ui.add(Button::new(exp.pick_file_btn).icon(Icon::UploadFile).style(Style::Outlined).id_salt("import-zip")).clicked() {
            super::super::dialogs::file(
                |d| {
                    d.set_title(exp.pick_file_title)
                        .add_filter(exp.pick_file_filter, &["zip", "json", "csv", "html", "htm", "m3u", "m3u8"])
                },
                Command::PreviewExportFiles,
                out,
            );
        }
    });
    if rows::shown(ui.ctx(), Id::ImportFiles) {
        let s = Theme::get(ui.ctx()).scheme;
        ui.add(egui::Label::new(TypeRole::BodySmall.style().rich_para(hint, s.on_surface_variant)).wrap());
    }
    switch(ui, Id::ImportSavedSongs, &mut p.import_saved_songs);
}

const MAX_COOKIES_FILE_BYTES: u64 = 2 * 1024 * 1024;

fn read_cookies_file_capped(path: &std::path::Path) -> Result<String, String> {
    use std::io::Read as _;
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut buf = Vec::new();
    file.take(MAX_COOKIES_FILE_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| e.to_string())?;
    if buf.len() as u64 > MAX_COOKIES_FILE_BYTES {
        return Err(format!("cookies file exceeds {} MiB limit", MAX_COOKIES_FILE_BYTES / (1024 * 1024)));
    }
    String::from_utf8(buf).map_err(|e| e.to_string())
}

fn is_safe_http_url(url: &str) -> bool {
    let u = url.trim();
    let ok_scheme = u.get(..8).is_some_and(|p| p.eq_ignore_ascii_case("https://"))
        || u.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("http://"));
    ok_scheme && !u.chars().any(|c| c.is_control() || c.is_whitespace())
}

/// Opens a web page in the default browser.
pub(crate) fn open_url(url: &str) {
    let url = url.trim();
    if !is_safe_http_url(url) {
        log::warn!("refusing to open non-http(s) url");
        return;
    }
    // A test must never launch a program on the user's desktop.
    if cfg!(test) {
        panic!("a test tried to launch an external program");
    }
    let opener = if cfg!(windows) { "explorer" } else { "xdg-open" };
    match std::process::Command::new(opener).arg(url).spawn() {
        // Reaped in the background, or the finished opener stays a zombie.
        #[cfg(unix)]
        Ok(mut child) => {
            let _ = std::thread::Builder::new().name("opener".into()).spawn(move || {
                let _ = child.wait();
            });
        }
        #[cfg(not(unix))]
        Ok(_) => {}
        Err(e) => log::warn!("cannot open {url}: {e}"),
    }
}

#[cfg(test)]
mod cookies_and_url_tests {
    use super::{MAX_COOKIES_FILE_BYTES, is_safe_http_url, open_url, read_cookies_file_capped};

    #[test]
    fn open_url_rejects_non_http_schemes_and_control_chars() {
        assert!(is_safe_http_url("https://accounts.spotify.com/authorize?client_id=abc"));
        assert!(is_safe_http_url("http://127.0.0.1:8989/login"));
        for bad in [
            "",
            "file:///C:/Windows/System32/calc.exe",
            "cmd.exe",
            "javascript:alert(1)",
            "https://example.com/a\nb",
            "https://example.com/a b",
            "ms-msdt:/id",
        ] {
            assert!(!is_safe_http_url(bad), "expected rejected: {bad:?}");
            // Must return early without hitting the test panic guard.
            open_url(bad);
        }
    }

    #[test]
    fn cookies_file_read_enforces_size_cap() {
        let dir = tempfile::tempdir().unwrap();
        let ok_path = dir.path().join("cookies.txt");
        std::fs::write(&ok_path, "# Netscape HTTP Cookie File\n").unwrap();
        assert_eq!(read_cookies_file_capped(&ok_path).unwrap(), "# Netscape HTTP Cookie File\n");

        let big_path = dir.path().join("huge.txt");
        std::fs::write(&big_path, vec![b'a'; (MAX_COOKIES_FILE_BYTES + 16) as usize]).unwrap();
        assert!(read_cookies_file_capped(&big_path).is_err());
    }
}

/// A small «Копировать» that reads «Скопировано» for a moment.
pub(super) fn copy_button(ui: &mut Ui, salt: impl std::hash::Hash + std::fmt::Debug, text: &str) {
    let loc = rows::current_locale(ui.ctx());
    let key = egui::Id::new(("copied", &salt));
    let now = ui.ctx().input(|i| i.time);
    let at: Option<f64> = ui.ctx().data(|d| d.get_temp(key));
    let fresh = at.is_some_and(|t| now - t < 1.6);
    if fresh {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
    }
    let b = Button::new(if fresh { i18n::settings_tabs_in(loc).copied } else { i18n::common_in(loc).copy })
        .icon(if fresh { Icon::Check } else { Icon::ContentCopy })
        .style(Style::Text)
        .size(Size::S)
        .id_salt(("copy-btn", salt));
    if ui.add(b).clicked() {
        ui.ctx().copy_text(text.to_owned());
        ui.ctx().data_mut(|d| d.insert_temp(key, now));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn soloist_setup_advances_without_reopening_a_submitted_step() {
        use SoloistDialog::{Key, None, Pair};
        use SoloistPhase::{Failed, NeedsKey, Pairing, Ready};

        assert_eq!(None.advance(&NeedsKey, true, true, false), Key);
        assert_eq!(None.advance(&NeedsKey, true, false, false), None);
        assert_eq!(None.advance(&NeedsKey, true, false, true), Key);
        assert_eq!(None.advance(&NeedsKey, false, false, true), None);
        assert_eq!(None.advance(&Pairing, true, false, false), Pair);
        assert_eq!(None.advance(&Pairing, false, true, false), None);
        assert_eq!(Pair.advance(&NeedsKey, false, false, false), Key);
        assert_eq!(Pair.advance(&Ready, true, true, false), None);
        assert_eq!(Key.advance(&Pairing, true, true, false), Key);

        let failed = Failed("offline".into());
        assert_eq!(None.advance(&failed, true, true, false), Pair);
        assert_eq!(None.advance(&failed, true, false, false), None);
        assert_eq!(None.advance(&failed, false, true, false), None);
    }

    #[test]
    fn fast_key_rejection_between_frames_reopens_key_dialog() {
        use SoloistDialog::{Key, None};
        use SoloistPhase::{NeedsKey, Starting};

        // Unchanged rejection count while still NeedsKey (same frame or slow acceptance): never reopens.
        assert!(!key_rejected_since_submit(Some(0), &NeedsKey, 0));
        assert!(!key_rejected_since_submit(Some(1), &NeedsKey, 1));
        assert_eq!(None.advance(&NeedsKey, true, false, false), None);

        // Backend rejected the submitted key before UI rendered an intermediate Starting frame.
        let reopen_first = key_rejected_since_submit(Some(0), &NeedsKey, 1);
        assert!(reopen_first);
        assert_eq!(None.advance(&NeedsKey, true, false, reopen_first), Key);

        let reopen_repeat = key_rejected_since_submit(Some(1), &NeedsKey, 2);
        assert!(reopen_repeat);
        assert_eq!(None.advance(&NeedsKey, true, false, reopen_repeat), Key);

        // Not in NeedsKey or no pending submit: never triggers key_reopen.
        assert!(!key_rejected_since_submit(Some(0), &Starting, 1));
        assert!(!key_rejected_since_submit(Option::None, &NeedsKey, 2));
    }

    #[test]
    fn soloist_pair_actions_take_precedence_over_dialog_auto_close() {
        let mut pages = PageState {
            soloist_dialog: SoloistDialog::Pair,
            soloist_pair_since: Some(std::time::Instant::now()),
            ..Default::default()
        };
        let mut out = Vec::new();
        soloist_pair_action(&mut pages, &mut out, Some(2), true);
        assert_eq!(out, [Command::Soloist(SoloistAction::Retry)]);
        assert_eq!(pages.soloist_dialog, SoloistDialog::Pair);
        assert!(pages.soloist_flow);
        assert!(pages.soloist_pair_since.is_none());

        soloist_pair_action(&mut pages, &mut out, Some(1), true);
        assert_eq!(pages.soloist_dialog, SoloistDialog::Key);
        assert!(pages.soloist_flow);

        for (action, closed) in [(Some(0), false), (None, true)] {
            pages.soloist_dialog = SoloistDialog::Pair;
            pages.soloist_flow = true;
            soloist_pair_action(&mut pages, &mut out, action, closed);
            assert_eq!(pages.soloist_dialog, SoloistDialog::None);
            assert!(!pages.soloist_flow);
        }
        assert_eq!(out.len(), 1);
    }
}
