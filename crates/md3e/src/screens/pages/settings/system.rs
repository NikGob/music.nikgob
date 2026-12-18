//! «Система»: who the player greets, app updates, startup, network & traffic,
//! the load it puts on the computer, notifications, the library's folders,
//! local API/MCP, and «Для разработчика».

use egui::Ui;
use nikgob_core::i18n;
use nikgob_view::{Command, Prefs, Service, UpdateStatus, ViewState};

use super::super::PageState;
use super::super::settings_help::SettingId as Id;
use super::preset;
use super::rows::{self, Note, Num, block, child, group, row, row_note, segments, switch};
use crate::{
    Icon,
    components::{Button, LoadingIndicator, Size, Style, Switch, TextField},
};

pub(super) fn show(ui: &mut Ui, state: &ViewState, p: &mut Prefs, pages: &mut PageState, out: &mut Vec<Command>) {
    let st = i18n::settings_tabs();
    group(ui, st.g_you);
    user_name(ui, p, pages, out);

    updates_group(ui, state, out);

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
    group(ui, i18n::settings().g_updates);
    let u = i18n::update();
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

/// «Сеть и трафик»: Data saver and granular background network toggles.
fn traffic_group(ui: &mut Ui, p: &mut Prefs) {
    group(ui, i18n::settings().g_network_traffic);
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
    if !pages.name_synced {
        pages.name_draft = p.user_name.clone();
        pages.name_synced = true;
    }
    block(ui, Id::UserName, |ui| {
        let field = TextField::new(&mut pages.name_draft, Id::UserName.label())
            .placeholder(i18n::settings_tabs().name_hint)
            .leading_icon(Icon::Person)
            .width(480.0)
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
    group(ui, i18n::settings_tabs().g_load);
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
    let blocked = (p.stream_analysis && !youtube).then_some(Note::Blocker(i18n::settings_tabs().need_youtube));
    rows::switch_with_progress(ui, Id::StreamAnalysis, &mut p.stream_analysis, streams, blocked);
    switch(ui, Id::LyricsSeparate, &mut p.lyrics_separate);
    switch(ui, Id::LyricsDeep, &mut p.lyrics_deep);
    let al = &state.align;
    let words = (p.lyrics_words_all && al.total > 0 && al.done < al.total).then(|| al.done as f32 / al.total as f32);
    rows::switch_with_progress(ui, Id::LyricsWordsAll, &mut p.lyrics_words_all, words, None);
}

/// «Библиотека»: the folders (the path is the row's value) with «Открыть»,
/// the FLAC archive's move, the Trash, the export.
fn library(ui: &mut Ui, p: &mut Prefs, out: &mut Vec<Command>) {
    let st = i18n::settings_tabs();
    group(ui, i18n::nav().library);
    let library = p.library_dir.display().to_string();
    row_note(ui, Id::LibraryDir, Some(Note::Value(&library)), |ui| {
        if ui.add(Button::new(i18n::common().open).style(Style::Outlined).id_salt("open-lib")).clicked() {
            let _ = rows::open_folder(&p.library_dir);
        }
    });
    let masters_dir = if p.masters_dir.as_os_str().is_empty() { p.library_dir.join(".musiclib").join("masters") } else { p.masters_dir.clone() };
    let masters = masters_dir.display().to_string();
    row_note(ui, Id::MastersDir, Some(Note::Value(&masters)), |ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        if ui.add(Button::new(st.move_btn).style(Style::Tonal).id_salt("move-masters")).clicked() {
            super::super::dialogs::folder(|d| d.set_title(st.masters_dir_title), Command::MoveMastersDir, out);
        }
        if ui.add(Button::new(i18n::common().open).style(Style::Outlined).id_salt("open-masters")).clicked() {
            let _ = rows::open_folder(&masters_dir);
        }
    });
    let inbox = p.inbox_dir.display().to_string();
    row_note(ui, Id::Inbox, Some(Note::Value(&inbox)), |ui| {
        if ui.add(Button::new(i18n::common().open).style(Style::Outlined).id_salt("open-inbox")).clicked() {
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
        for id in [Id::UserName, Id::AppUpdates, Id::LowBandwidth] {
            assert!(simple.contains(&id), "Simple missing {id:?}: {simple:?}");
        }
        for id in [Id::NetBgPreviews, Id::FirstRun, Id::ApiEnabled] {
            assert!(!simple.contains(&id), "Simple should hide {id:?}: {simple:?}");
        }

        let deep = run(true, 0.2);
        for id in [
            Id::UserName,
            Id::AppUpdates,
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
}
