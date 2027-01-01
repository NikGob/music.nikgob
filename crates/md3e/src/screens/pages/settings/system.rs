//! «Система»: who the player greets, app updates, startup, network & traffic,
//! the load it puts on the computer, notifications, the library's folders,
//! local API/MCP, and «Для разработчика».

use egui::{Ui, vec2};
use nikgob_core::i18n;
use nikgob_view::{Command, LogExportStatus, LogExportView, Prefs, Service, UpdateStatus, ViewState};

use super::super::PageState;
use super::super::settings_help::SettingId as Id;
use super::preset;
use super::rows::{self, Note, Num, block, child, group, row, row_note, segments, switch};
use crate::{
    Icon, Theme, TypeRole,
    components::{Button, Card, IconButton, LoadingIndicator, Size, Style, Switch, TextField},
};

pub(super) fn show(ui: &mut Ui, state: &ViewState, p: &mut Prefs, pages: &mut PageState, out: &mut Vec<Command>) {
    let loc = rows::current_locale(ui.ctx());
    let st = i18n::settings_tabs_in(loc);
    group(ui, st.g_you);
    user_name(ui, p, pages, out);

    updates_group(ui, state, out);

    diagnostics_group(ui, state, pages, out);

    group(ui, st.g_startup);
    if !p.autostart && autostart_release_only() {
        row_note(ui, Id::Autostart, Some(Note::Blocker(st.autostart_release_only)), |ui| {
            ui.add(Switch::new(&mut p.autostart).enabled(false).id_salt(("set-switch", Id::Autostart)));
        });
    } else {
        switch(ui, Id::Autostart, &mut p.autostart);
    }
    let autostart = p.autostart;
    child(ui, !autostart, |ui| switch(ui, Id::AutostartHidden, &mut p.autostart_hidden));
    row(ui, Id::FirstRun, |ui| {
        if ui.add(Button::new(st.show).style(Style::Tonal).id_salt("set-first-run")).clicked() {
            out.push(Command::SetPref(nikgob_view::PrefPatch::FirstRun(true)));
        }
    });

    if cfg!(windows) {
        group(ui, st.g_links);
        switch(ui, Id::ProtocolNikgob, &mut p.protocol_nikgob);
        switch(ui, Id::ProtocolSpotify, &mut p.protocol_spotify);
    }

    traffic_group(ui, p);

    load(ui, state, p);

    group(ui, st.g_notifications);
    segments(ui, Id::ToastTime, p);
    switch(ui, Id::DownloadToasts, &mut p.download_toasts);

    library(ui, p, out);

    super::net::show_api(ui, state, pages, out);

    super::dev::show(ui, state, p, pages, out);
}

/// «Обновления»: current version, live download progress %, and GitHub Releases check/install.
fn updates_group(ui: &mut Ui, state: &ViewState, out: &mut Vec<Command>) {
    let loc = rows::current_locale(ui.ctx());
    group(ui, i18n::settings_in(loc).g_updates);
    let u = i18n::update_in(loc);
    let up = &state.update;
    let ver = format!("v{}", up.current_version);
    let (note_text, is_error) = match &up.status {
        UpdateStatus::Idle => (ver, false),
        UpdateStatus::Checking => (format!("{ver} · {}", u.checking), false),
        UpdateStatus::UpToDate => (format!("{ver} · {}", u.up_to_date), false),
        UpdateStatus::Available(offer) => (format!("{ver} → v{}", offer.version), false),
        UpdateStatus::Downloading { version, received, total } => {
            let pct = total
                .filter(|t| *t > 0)
                .map(|t| format!(" {}%", (received.saturating_mul(100) / t).min(100)))
                .unwrap_or_default();
            (format!("v{version} · {}{pct}", u.downloading), false)
        }
        UpdateStatus::ReadyToInstall { version, .. } => (format!("v{version} · {}", u.ready_title), false),
        UpdateStatus::Error(err) => (format!("{}: {err}", u.failed_prefix), true),
    };
    let note = if is_error { Note::Error(&note_text) } else { Note::Value(&note_text) };
    row_note(ui, Id::AppUpdates, Some(note), |ui| match &up.status {
        UpdateStatus::Checking | UpdateStatus::Downloading { .. } => {
            ui.add(LoadingIndicator::new().size(20.0));
        }
        UpdateStatus::Available(offer) => {
            let label = if offer.can_auto_install { u.download_btn } else { u.open_release_btn };
            if ui
                .add(Button::new(label).icon(Icon::Download).style(Style::Tonal).size(Size::S).id_salt("set-updates-dl"))
                .clicked()
            {
                out.push(Command::StartUpdateDownload);
            }
        }
        UpdateStatus::ReadyToInstall { .. } => {
            if ui
                .add(Button::new(u.install_restart_btn).style(Style::Filled).size(Size::S).id_salt("set-updates-inst"))
                .clicked()
            {
                out.push(Command::InstallReadyUpdate);
            }
        }
        UpdateStatus::Idle | UpdateStatus::UpToDate | UpdateStatus::Error(_) => {
            if ui
                .add(Button::new(u.check_now_btn).style(Style::Outlined).size(Size::S).id_salt("set-updates-chk"))
                .clicked()
            {
                out.push(Command::CheckForUpdates { manual: true });
            }
        }
    });
}

/// Use the whole column so links, paths and errors can wrap.
fn diagnostics_group(ui: &mut Ui, state: &ViewState, pages: &mut PageState, out: &mut Vec<Command>) {
    let loc = rows::current_locale(ui.ctx());
    let logs = &state.log_export;
    group(ui, i18n::settings_in(loc).g_diagnostics);
    let _ = rows::titled(ui, Id::DiagnosticLogs, |ui| {
        let actions = ui.scope(|ui| {
            log_actions(ui, logs, loc, &mut pages.log_key_open, out, |dir| rows::open_folder(dir).is_ok())
        });
        super::super::settings_help::report_control(ui.ctx(), actions.response.rect);
        if let Some(url) = log_result(ui, logs, loc) {
            ui.ctx().copy_text(url);
        }
        if !pages.log_key_open || edit_log_key(ui, logs, loc, &mut pages.log_upload_key, actions.inner, out) {
            pages.log_upload_key.clear();
            pages.log_key_open = false;
        }
    });
}

impl crate::screens::phone::PhonePages {
    /// The phone shell handles the clipboard and access to its private log folder.
    pub fn diagnostic_logs(
        ui: &mut Ui,
        logs: &LogExportView,
        loc: i18n::Locale,
        draft: &mut Option<String>,
        out: &mut Vec<Command>,
        open_folder: impl FnOnce(&std::path::Path) -> bool,
    ) -> Option<String> {
        let mut open = draft.is_some();
        let focus = log_actions(ui, logs, loc, &mut open, out, open_folder);
        let copy = log_result(ui, logs, loc);
        if !open || edit_log_key(ui, logs, loc, draft.get_or_insert_with(String::new), focus, out) {
            *draft = None;
        }
        copy
    }
}

/// Stable button IDs across layout changes, including when a result appears.
fn log_buttons<R>(ui: &mut Ui, id: egui::Id, wrap: bool, add: impl FnOnce(&mut Ui) -> R) -> R {
    let mut bounds = ui.available_rect_before_wrap();
    bounds.set_height(Size::S.height());
    let layout = egui::Layout::left_to_right(egui::Align::Center).with_main_wrap(wrap);
    ui.scope_builder(egui::UiBuilder::new().id(id).max_rect(bounds).layout(layout), add).inner
}

fn log_actions(
    ui: &mut Ui,
    logs: &LogExportView,
    loc: i18n::Locale,
    key_open: &mut bool,
    out: &mut Vec<Command>,
    open_folder: impl FnOnce(&std::path::Path) -> bool,
) -> bool {
    let st = i18n::settings_tabs_in(loc);
    let busy = matches!(logs.status, LogExportStatus::Working);
    let s = Theme::get(ui.ctx()).scheme;
    let note = if logs.has_key { st.logs_key_saved } else { st.logs_key_not_set };
    ui.label(TypeRole::BodyMedium.style().rich(note, s.on_surface_variant));
    let action_id = egui::Id::new("set-logs-operation");
    let mut focus_key = false;
    log_buttons(ui, egui::Id::new("log-actions"), true, |ui| {
        ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
        let mut upload = Button::new(st.logs_upload_btn).style(Style::Tonal).id_salt("set-logs-upload");
        let mut save = Button::new(st.logs_save_btn).style(Style::Outlined).id_salt("set-logs-save");
        let mut folder = Button::new(st.open_folder).style(Style::Outlined).id_salt("set-logs-folder");
        let key = IconButton::new(Icon::Tune).tooltip(st.logs_key_btn).id_salt("set-logs-key-toggle");
        let folder_width = if logs.log_dir.is_some() { folder.natural_width(ui) + 8.0 } else { 0.0 };
        let pair = upload.natural_width(ui) + 8.0 + save.natural_width(ui);
        let total = pair + folder_width + 8.0 + key.natural_width();
        let icon = Size::S.button_icon() + Size::S.gap();
        let room = ui.available_width();
        let split = total > room;
        let icons = if logs.log_dir.is_some() { 3.0 } else { 2.0 };
        if total + icons * icon <= room || (split && logs.log_dir.is_some() && pair + 2.0 * icon <= room) {
            upload = upload.icon(Icon::UploadFile);
            save = save.icon(Icon::Download);
            folder = folder.icon(Icon::Folder);
        }
        if ui.add_enabled(!busy, upload.enabled(!busy)).clicked() {
            if logs.has_key {
                ui.ctx().data_mut(|d| d.insert_temp(action_id, true));
                out.push(Command::ExportLogsUpload);
            } else {
                *key_open = true;
                focus_key = true;
            }
        }
        if split && logs.log_dir.is_none() {
            ui.end_row();
        }
        if ui.add_enabled(!busy, save.enabled(!busy)).clicked() {
            ui.ctx().data_mut(|d| d.insert_temp(action_id, false));
            out.push(Command::ExportLogsSave(None));
        }
        if let Some(dir) = &logs.log_dir {
            if split {
                ui.end_row();
            }
            if ui.add(folder).clicked() {
                let failed = !open_folder(dir);
                ui.ctx().data_mut(|d| d.insert_temp(egui::Id::new("set-logs-folder-error"), failed));
            }
        }
        if ui.add(key.selected(*key_open)).clicked() {
            *key_open = !*key_open;
            focus_key = *key_open;
        }
    });
    focus_key
}

/// Returns a clipboard request only on a fresh upload or an explicit copy.
fn log_result(ui: &mut Ui, logs: &LogExportView, loc: i18n::Locale) -> Option<String> {
    let st = i18n::settings_tabs_in(loc);
    let s = Theme::get(ui.ctx()).scheme;
    let ctx = ui.ctx().clone();
    let folder_error = egui::Id::new("set-logs-folder-error");
    if ctx.data(|d| d.get_temp::<bool>(folder_error)).unwrap_or(false)
        && log_strip(ui, folder_error, loc, st.logs_folder_error, true, None, None).0
    {
        ctx.data_mut(|d| d.remove::<bool>(folder_error));
        ctx.request_repaint();
    }

    let dismissed = egui::Id::new("set-logs-dismissed");
    let copied = egui::Id::new("set-logs-auto-copied");
    let result = egui::Id::new("log-result");
    let key = match &logs.status {
        LogExportStatus::Uploaded { url, .. } => Some(egui::util::hash(("uploaded", url))),
        LogExportStatus::Saved { path, .. } => Some(egui::util::hash(("saved", path))),
        LogExportStatus::Error(err) => Some(egui::util::hash(("error", err))),
        LogExportStatus::Idle | LogExportStatus::Working => None,
    };
    if let Some(previous) = ctx.data(|d| d.get_temp::<u64>(dismissed)) {
        if Some(previous) == key {
            return None;
        }
        ctx.data_mut(|d| d.remove::<u64>(dismissed));
    }
    let mut copy = None;
    let close = match &logs.status {
        LogExportStatus::Idle => return None,
        LogExportStatus::Working => {
            let upload = ctx.data(|d| d.get_temp::<bool>(egui::Id::new("set-logs-operation")));
            let label = match upload {
                Some(true) => st.logs_uploading,
                Some(false) => st.logs_saving,
                None => st.logs_working,
            };
            ui.horizontal(|ui| {
                ui.add(LoadingIndicator::new().size(20.0));
                ui.label(TypeRole::BodyMedium.style().rich(label, s.on_surface_variant));
            });
            return None;
        }
        LogExportStatus::Uploaded { url, .. } => {
            let fresh = ctx.data(|d| d.get_temp::<String>(copied)).as_ref() != Some(url);
            if fresh {
                ctx.data_mut(|d| {
                    d.insert_temp(copied, url.clone());
                    d.remove::<f64>(result.with("recopied"));
                });
            }
            let (close, manual) = log_strip(ui, result, loc, st.logs_link_copied, false, Some(url), Some(st.logs_copy_link));
            if fresh || manual {
                copy = Some(url.clone());
            }
            close
        }
        LogExportStatus::Saved { path, .. } => log_strip(ui, result, loc, st.logs_saved, false, Some(&path.to_string_lossy()), None).0,
        LogExportStatus::Error(err) => log_strip(ui, result, loc, err, true, None, None).0,
    };
    if close && let Some(key) = key {
        ctx.data_mut(|d| d.insert_temp(dismissed, key));
        ctx.request_repaint();
    }
    copy
}

fn log_strip(
    ui: &mut Ui,
    id: egui::Id,
    loc: i18n::Locale,
    title: &str,
    error: bool,
    detail: Option<&str>,
    copy_label: Option<&str>,
) -> (bool, bool) {
    let s = Theme::get(ui.ctx()).scheme;
    let width = ui.available_width().min(640.0);
    Card::outlined().padding(12.0).width(width).id_salt(id).show(ui, |ui| {
        ui.spacing_mut().item_spacing = vec2(8.0, 2.0);
        log_buttons(ui, id, false, |ui| {
            let slot = Size::S.height() + ui.spacing().item_spacing.x;
            let actions = if copy_label.is_some() { 2.0 * slot } else { slot };
            ui.vertical(|ui| {
                ui.set_width((ui.available_width() - actions).max(1.0));
                let ink = if error { s.error } else { s.primary };
                ui.add(egui::Label::new(TypeRole::LabelLarge.emphasized().rich_para(title, ink)).wrap());
                if let Some(detail) = detail {
                    ui.add(egui::Label::new(TypeRole::BodyMedium.style().rich_para(detail, s.on_surface_variant)).wrap());
                }
            });
            let mut copy = false;
            if let Some(label) = copy_label {
                let now = ui.ctx().input(|i| i.time);
                let at = id.with("recopied");
                let recent = ui.ctx().data(|d| d.get_temp::<f64>(at)).is_some_and(|t| now - t < 2.5);
                let icon = if recent { Icon::Check } else { Icon::ContentCopy };
                copy = ui.add(IconButton::new(icon).tooltip(label).id_salt("set-logs-copy-url")).clicked();
                if copy {
                    ui.ctx().data_mut(|d| d.insert_temp(at, now));
                    ui.ctx().request_repaint_after(std::time::Duration::from_millis(2500));
                }
            }
            let button = IconButton::new(Icon::Close).tooltip(i18n::common_in(loc).close).id_salt("set-logs-close");
            (ui.add(button).clicked(), copy)
        })
    }).inner
}

fn edit_log_key(
    ui: &mut Ui,
    logs: &LogExportView,
    loc: i18n::Locale,
    draft: &mut String,
    focus: bool,
    out: &mut Vec<Command>,
) -> bool {
    let st = i18n::settings_tabs_in(loc);
    let common = i18n::common_in(loc);
    let s = Theme::get(ui.ctx()).scheme;
    let width = ui.available_width().min(720.0);
    Card::outlined().width(width).id_salt("set-logs-key-card").show(ui, |ui| {
        ui.spacing_mut().item_spacing = vec2(8.0, 10.0);
        ui.add(egui::Label::new(TypeRole::BodyMedium.style().rich_para(st.logs_key_help, s.on_surface_variant)).wrap());
        let field = TextField::new(draft, st.logs_key_btn)
            .password(true)
            .placeholder(st.logs_key_placeholder)
            .request_focus(focus)
            .width(ui.available_width())
            .id_salt("set-logs-key-input")
            .show(ui);
        if focus && !ui.clip_rect().contains_rect(field.rect) {
            field.response.scroll_to_me(Some(egui::Align::Center));
        }
        let can_save = !draft.trim().is_empty();
        log_buttons(ui, egui::Id::new("log-key-actions"), true, |ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
            let save = Button::new(common.save).style(Style::Tonal).enabled(can_save).id_salt("set-logs-key-save");
            let save_clicked = ui.add_enabled(can_save, save).clicked();
            let clear = logs.has_key && ui.add(Button::new(st.logs_clear_key).style(Style::Text).id_salt("set-logs-key-clear")).clicked();
            if clear || (can_save && (save_clicked || field.submitted)) {
                let key = if clear { String::new() } else { draft.trim().to_owned() };
                out.push(Command::SetLogUploadKey(key));
                return true;
            }
            false
        })
    }).inner
}

/// «Сеть и трафик»: Data saver and granular background network toggles.
fn traffic_group(ui: &mut Ui, p: &mut Prefs) {
    let loc = rows::current_locale(ui.ctx());
    group(ui, i18n::settings_in(loc).g_network_traffic);
    switch(ui, Id::LowBandwidth, &mut p.low_bandwidth);
    let saver = p.low_bandwidth;
    child(ui, saver, |ui| {
        switch(ui, Id::NetBgRecs, &mut p.net_bg_recs);
        switch(ui, Id::NetBgEnrichment, &mut p.net_bg_enrichment);
        switch(ui, Id::NetBgUpgrades, &mut p.net_bg_upgrades);
        switch(ui, Id::NetBgPreviews, &mut p.net_bg_previews);
    });
}

/// True when running from a debug build with no sibling release binary,
/// so Windows/Linux autostart refuses to register a `target/debug` exe.
fn autostart_release_only() -> bool {
    if cfg!(test) {
        return false;
    }
    std::env::current_exe().ok().is_some_and(|exe| {
        (cfg!(debug_assertions) || nikgob_view::is_debug_exe_path(&exe))
            && nikgob_view::sibling_release_exe(&exe).is_none()
    })
}

/// «Как к тебе обращаться»: kept when the field is left or Enter pressed.
fn user_name(ui: &mut Ui, p: &Prefs, pages: &mut PageState, out: &mut Vec<Command>) {
    let loc = rows::current_locale(ui.ctx());
    if !pages.name_synced {
        pages.name_draft = p.user_name.clone();
        pages.name_synced = true;
    }
    block(ui, Id::UserName, |ui| {
        let field = TextField::new(&mut pages.name_draft, Id::UserName.label_in(loc))
            .placeholder(i18n::settings_tabs_in(loc).name_hint)
            .leading_icon(Icon::Person)
            .width((ui.available_width() - super::super::settings_help::BTN - 8.0).clamp(1.0, 480.0))
            .id_salt("set-user-name")
            .show(ui);
        let name = nikgob_view::user_name(&pages.name_draft);
        if (field.submitted || field.response.lost_focus()) && name != p.user_name {
            out.push(Command::SetPref(nikgob_view::PrefPatch::UserName(name.clone())));
            pages.name_draft = name;
        }
    });
}

/// «Нагрузка»: frames, the tray, downloads at once, the analysis of
/// streams, the voice models' heavy work. Background work shows how far it
/// is as a bar under its switch, without words.
fn load(ui: &mut Ui, state: &ViewState, p: &mut Prefs) {
    let loc = rows::current_locale(ui.ctx());
    group(ui, i18n::settings_tabs_in(loc).g_load);
    // Тихо · Обычно · Быстро · Свои: while one is under the pointer the rows
    // show what it would give.
    let mut preview = preset::row(ui, nikgob_view::presets::Area::Load, p);
    let p: &mut Prefs = preview.as_mut().unwrap_or(p);
    if let Some(v) = rows::slider(ui, Id::FpsLimit, p.fps_limit as f32, Num::new(30.0, 144.0, 1.0, 0, "")) {
        p.fps_limit = v as u32;
    }
    // Where the window cannot hide (Wayland) it always closes to the tray
    // and is made again: the switch would do nothing.
    if super::super::window_can_hide(ui.ctx()) {
        switch(ui, Id::TrayKeepWindow, &mut p.tray_keep_window);
    }
    let n = p.auto_download_limit.clamp(1, 8) as f32;
    if let Some(v) = rows::slider(ui, Id::AutoDownloads, n, Num::new(1.0, 8.0, 1.0, 0, "")) {
        p.auto_download_limit = v as u32;
    }
    let a = &state.analysis;
    let youtube = state.account(Service::Youtube).is_none_or(|a| a.enabled);
    let streams = (p.stream_analysis && youtube && a.streams_total > 0 && a.streams_done < a.streams_total)
        .then(|| a.streams_done as f32 / a.streams_total as f32);
    // It takes the streams' sound from YouTube Music.
    let blocked = (p.stream_analysis && !youtube).then_some(Note::Blocker(i18n::settings_tabs_in(loc).need_youtube));
    rows::switch_with_progress(ui, Id::StreamAnalysis, &mut p.stream_analysis, streams, blocked);
    switch(ui, Id::LyricsSeparate, &mut p.lyrics_separate);
    switch(ui, Id::LyricsDeep, &mut p.lyrics_deep);
    let al = &state.align;
    let words = (p.lyrics_words_all && al.total > 0 && al.done < al.total).then(|| al.done as f32 / al.total as f32);
    rows::switch_with_progress(ui, Id::LyricsWordsAll, &mut p.lyrics_words_all, words, None);
}

/// The path shown by both the Storage overview and the folder controls.
pub(super) fn masters_dir(p: &Prefs) -> std::path::PathBuf {
    if p.masters_dir.as_os_str().is_empty() {
        p.library_dir.join(".musiclib").join("masters")
    } else {
        p.masters_dir.clone()
    }
}

/// «Библиотека»: the folders (the path is the row's value) with «Открыть»,
/// the FLAC archive's move, the Trash, the export.
fn library(ui: &mut Ui, p: &mut Prefs, out: &mut Vec<Command>) {
    let loc = rows::current_locale(ui.ctx());
    let st = i18n::settings_tabs_in(loc);
    group(ui, i18n::nav_in(loc).library);
    let library = p.library_dir.display().to_string();
    row_note(ui, Id::LibraryDir, Some(Note::Value(&library)), |ui| {
        if ui.add(Button::new(i18n::common_in(loc).open).style(Style::Outlined).id_salt("open-lib")).clicked() {
            let _ = rows::open_folder(&p.library_dir);
        }
    });
    let masters_dir = masters_dir(p);
    let masters = masters_dir.display().to_string();
    row_note(ui, Id::MastersDir, Some(Note::Value(&masters)), |ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        if ui.add(Button::new(st.move_btn).style(Style::Tonal).id_salt("move-masters")).clicked() {
            super::super::dialogs::folder(|d| d.set_title(st.masters_dir_title), Command::MoveMastersDir, out);
        }
        if ui.add(Button::new(i18n::common_in(loc).open).style(Style::Outlined).id_salt("open-masters")).clicked() {
            let _ = rows::open_folder(&masters_dir);
        }
    });
    let inbox = p.inbox_dir.display().to_string();
    row_note(ui, Id::Inbox, Some(Note::Value(&inbox)), |ui| {
        if ui.add(Button::new(i18n::common_in(loc).open).style(Style::Outlined).id_salt("open-inbox")).clicked() {
            let _ = rows::open_folder(&p.inbox_dir);
        }
    });
    let trash = p.library_dir.parent().map_or_else(|| p.library_dir.join("Trash"), |d| d.join("Trash"));
    row_note(ui, Id::Trash, None, |ui| {
        ui.spacing_mut().item_spacing.x = 12.0;
        ui.add(Switch::new(&mut p.use_trash).id_salt(("set-switch", Id::Trash)));
        if ui.add(Button::new(st.open_folder).style(Style::Outlined).id_salt("open-trash")).clicked() {
            let _ = rows::open_folder(&trash);
        }
    });
    let userdata = p.library_dir.join(".musiclib").join("userdata");
    row_note(ui, Id::ExportData, None, |ui| {
        if ui.add(Button::new(st.open_folder).style(Style::Outlined).id_salt("open-userdata")).clicked() {
            let _ = rows::open_folder(&userdata);
        }
    });
}

#[cfg(test)]
mod tests {
    use egui::{Context, Rect, pos2, vec2};

    use super::*;
    use crate::{Theme, typography};

    fn context() -> Context {
        let ctx = Context::default();
        let mut fonts = egui::FontDefinitions::default();
        typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        crate::icons::install(&ctx);
        Theme::default().install(&ctx);
        ctx
    }

    #[test]
    fn system_draws_updates_traffic_first_run_and_api_by_level() {
        let ctx = context();
        let state = ViewState::default();
        let mut pages = PageState::default();
        let mut prefs = Prefs::default();
        let mut out = Vec::new();
        let mut run = |deep: bool, t: f64| -> Vec<Id> {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 1400.0))),
                time: Some(t),
                ..Default::default()
            };
            let mut done = ctx.run_ui(input, |ui| {
                super::super::rows::set_mode(ui.ctx(), super::super::rows::Mode { deep, dev: false, opacity: 1.0, stage: false });
                show(ui, &state, &mut prefs, &mut pages, &mut out);
            });
            done.textures_delta.clear();
            super::super::settings_help::drawn_rows(&ctx).1.into_iter().map(|r| r.id).collect()
        };

        let simple = run(false, 0.1);
        for id in [Id::UserName, Id::AppUpdates, Id::DiagnosticLogs, Id::LowBandwidth, Id::LibraryDir] {
            assert!(simple.contains(&id), "Simple missing {id:?}: {simple:?}");
        }
        for id in [Id::NetBgPreviews, Id::FirstRun, Id::ApiEnabled] {
            assert!(!simple.contains(&id), "Simple should hide {id:?}: {simple:?}");
        }

        let deep = run(true, 0.2);
        assert!(!simple.contains(&Id::Storage) && !deep.contains(&Id::Storage));
        for id in [
            Id::UserName,
            Id::AppUpdates,
            Id::LibraryDir,
            Id::MastersDir,
            Id::DiagnosticLogs,
            Id::FirstRun,
            Id::LowBandwidth,
            Id::NetBgRecs,
            Id::NetBgEnrichment,
            Id::NetBgUpgrades,
            Id::NetBgPreviews,
            Id::ApiEnabled,
            Id::ApiAccess,
            Id::ApiPort,
            Id::ApiTokens,
        ] {
            assert!(deep.contains(&id), "Deep missing {id:?}: {deep:?}");
        }
    }

    #[test]
    fn diagnostics_group_renders_uploaded_url_and_key_panel_cleanly() {
        let mut state = ViewState::default();
        state.log_export.has_key = true;
        state.log_export.log_dir = Some("logs".into());
        let url = "https://share.nikgob.com/abc12345";
        state.log_export.status = LogExportStatus::Uploaded {
            url: url.into(),
            bytes: 2048,
            truncated: true,
        };
        for loc in [i18n::Locale::Ru, i18n::Locale::En] {
            let st = i18n::settings_tabs_in(loc);
            for deep in [false, true] {
                for width in [320.0, 420.0, 540.0, 900.0] {
                    let ctx = context();
                    let mut pages = PageState::default();
                    pages.log_key_open = true;
                    let mut out = Vec::new();
                    for frame in 0..3 {
                        let input = egui::RawInput {
                            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 1400.0))),
                            time: Some(f64::from(frame) * 0.1),
                            ..Default::default()
                        };
                        let mut done = ctx.run_ui(input, |ui| {
                            rows::set_mode(ui.ctx(), rows::Mode { deep, dev: false, opacity: 1.0, stage: false });
                            rows::set_locale(ui.ctx(), loc);
                            ui.spacing_mut().item_spacing.y = 8.0;
                            diagnostics_group(ui, &state, &mut pages, &mut out);
                        });
                        done.textures_delta.clear();
                        let copied: Vec<_> = done.platform_output.commands.iter().filter_map(|command| match command {
                            egui::OutputCommand::CopyText(value) => Some(value.as_str()),
                            _ => None,
                        }).collect();
                        if frame == 0 {
                            assert_eq!(copied, [url]);
                        } else {
                            assert!(copied.is_empty(), "repeated clipboard write on frame {frame}");
                        }
                        let drawn = super::super::settings_help::drawn_rows(&ctx).1;
                        let row = drawn.iter().find(|r| r.id == Id::DiagnosticLogs).expect("diagnostics row");
                        let controls = row.control.expect("diagnostics controls");
                        assert!(controls.right() <= width + 0.5, "{loc:?} {width} {controls:?}");
                        assert!(!controls.intersects(row.button), "{loc:?} {width} {controls:?} {:?}", row.button);
                        let texts: Vec<_> = done.shapes.iter().filter_map(|s| match &s.shape {
                            egui::Shape::Text(t) => {
                                assert!(t.pos.x + t.galley.rect.right() <= width + 0.5, "{loc:?} {width} {:?}", t.galley.text());
                                Some(t.galley.text())
                            }
                            _ => None,
                        }).collect();
                        for label in [
                            url, st.logs_upload_btn, st.logs_link_copied, st.logs_save_btn, st.open_folder,
                            st.logs_key_saved, st.logs_key_help, st.logs_clear_key,
                        ] {
                            assert!(texts.contains(&label), "{loc:?} {width} missing {label}: {texts:?}");
                        }
                        let title = i18n::settings_in(loc).g_diagnostics;
                        assert_eq!(texts.iter().filter(|&&text| text == title).count(), 1);
                    }
                    assert!(out.is_empty());
                }
            }
        }
    }

    #[test]
    fn dismissed_log_results_stay_hidden_until_the_next_export() {
        let ctx = context();
        let loc = i18n::Locale::En;
        let st = i18n::settings_tabs_in(loc);
        let mut time = 0.0;
        let mut frame = |logs: &LogExportView, events| {
            time += 0.05;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(420.0, 400.0))),
                time: Some(time),
                events,
                ..Default::default()
            };
            let mut done = ctx.run_ui(input, |ui| {
                let _ = log_result(ui, logs, loc);
            });
            done.textures_delta.clear();
            done.shapes.iter().filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
                _ => None,
            }).collect::<Vec<_>>()
        };
        let mut logs = LogExportView::default();
        for (status, title) in [
            (LogExportStatus::Uploaded { url: "https://example.org/logs".into(), bytes: 42, truncated: true }, st.logs_link_copied),
            (LogExportStatus::Saved { path: "logs/player.log".into(), bytes: 42, truncated: true }, st.logs_saved),
            (LogExportStatus::Error("Upload failed".into()), "Upload failed"),
        ] {
            logs.status = status.clone();
            let visible = |texts: Vec<String>| texts.iter().any(|t| t == title);
            assert!(visible(frame(&logs, vec![])));
            frame(&logs, vec![]);
            let id = egui::Id::new("log-result").with(egui::Id::new("set-logs-close"));
            let pos = ctx.read_response(id).unwrap().rect.center();
            frame(&logs, vec![egui::Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                frame(&logs, vec![egui::Event::PointerButton {
                    pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
                }]);
            }
            assert!(!visible(frame(&logs, vec![])));
            logs.status = LogExportStatus::Working;
            frame(&logs, vec![]);
            logs.status = status;
            assert!(visible(frame(&logs, vec![])));
        }
    }
}
