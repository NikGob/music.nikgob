//! «Музыка»: the sound, the queue, the recommendations and what is not
//! liked. No stage: a preset here shows what it changes in its rows.

use egui::Ui;
use nikgob_core::i18n;
use nikgob_view::presets::Area;
use nikgob_view::{ListKind, Prefs, RadioKind, RadioNewShare, Route, ViewState};

use super::super::settings_help::{self, SettingId as Id};
use super::preset;
use super::rows::{self, Note, Num, child, dimmed, group, menu, row, row_note, sub, switch, switch_enabled};
use super::super::PageState;
use crate::components::{Button, Menu, Size, Style, Switch};

pub(super) fn show(ui: &mut Ui, state: &ViewState, p: &mut Prefs, pages: &mut PageState) {
    let loc = rows::current_locale(ui.ctx());
    sound(ui, state, p);

    group(ui, i18n::common_in(loc).queue);
    switch(ui, Id::Autoplay, &mut p.autoplay);
    let autoplay = p.autoplay;
    child(ui, !autoplay, |ui| switch(ui, Id::AutoplayWorld, &mut p.autoplay_continue_world));
    menu(ui, Id::SearchPlay, p);
    menu(ui, Id::RadioNoRepeat, p);
    // How a new list starts, by its kind; radio and autoplay on their own.
    sub(ui, i18n::settings_tabs_in(loc).g_shuffle);
    for kind in ListKind::ALL {
        menu(ui, Id::ListShuffle(kind), p);
    }
    switch(ui, Id::ShuffleRadio, &mut p.shuffle_radio);

    albums(ui, p);
    recommendations(ui, state, p);
    dislikes(ui, p, pages);
}

/// «Звук»: the device, gaps, crossfade, loudness, the equalizer, the speed
/// of tracks.
fn sound(ui: &mut Ui, state: &ViewState, p: &mut Prefs) {
    let loc = rows::current_locale(ui.ctx());
    let st = i18n::settings_tabs_in(loc);
    group(ui, st.g_sound);
    row(ui, Id::OutputDevice, |ui| {
        let default = st.system_default;
        let mut options = vec![(default.to_owned(), p.output_device.is_none())];
        options.extend(p.output_devices.iter().map(|d| (d.clone(), p.output_device.as_deref() == Some(d.as_str()))));
        let cur = p.output_device.as_deref().unwrap_or(default).to_owned();
        if let Some(n) = rows::dropdown(ui, "set-device", &cur, &options) {
            p.output_device = if n == 0 { None } else { p.output_devices.get(n - 1).cloned() };
        }
    });
    // A track Spotify Soloist plays is a live stream of another player:
    // nothing can overlap it.
    let soloist = state.player.soloist;
    dimmed(ui, soloist, |ui| {
        switch_enabled(ui, Id::Gapless, &mut p.gapless, !soloist);
        ui.add_enabled_ui(!soloist, |ui| {
            if let Some(v) = rows::slider(ui, Id::Crossfade, p.crossfade_s, Num::new(0.0, 12.0, 1.0, 0, st.suffix_sec)) {
                p.crossfade_s = v;
            }
        });
    });
    switch(ui, Id::Normalization, &mut p.normalization);
    let norm = p.normalization;
    child(ui, !norm, |ui| {
        row(ui, Id::NormalizationMode, |ui| {
            ui.add_enabled_ui(norm, |ui| rows::choice_menu(ui, Id::NormalizationMode, p));
        });
    });
    volume_boost_row(ui, p);
    row(ui, Id::Equalizer, |ui| {
        ui.spacing_mut().item_spacing.x = 12.0;
        ui.add(Switch::new(&mut p.eq_on).id_salt(("set-switch", Id::Equalizer)));
        if ui.add(Button::new(st.configure).style(Style::Text).id_salt("set-eq-open")).clicked() {
            super::super::sound::open(ui.ctx(), super::super::sound::Tab::Equalizer, None);
        }
    });
    switch(ui, Id::TrackSpeed, &mut p.speed_enabled);
    let speed = p.speed_enabled;
    child(ui, !speed, |ui| switch(ui, Id::KeepTimbre, &mut p.keep_timbre));
}

/// «Усиление громкости»: raising past 100% requires explicit confirmation
/// via a warning dialog; lowering applies immediately.
fn volume_boost_row(ui: &mut Ui, p: &mut Prefs) {
    let loc = rows::current_locale(ui.ctx());
    let pending_id = egui::Id::new("set-volume-boost-pending");
    let ctx = ui.ctx().clone();
    let current = p.volume_boost;
    row(ui, Id::VolumeBoost, |ui| {
        let choices = Id::VolumeBoost.choices_in(loc);
        let chosen = Id::VolumeBoost.chosen(p);
        let cur_label = choices.get(chosen).map_or("", |c| c.label);
        let options: Vec<(String, bool)> = choices
            .iter()
            .enumerate()
            .map(|(i, c)| (c.label.to_owned(), i == chosen))
            .collect();
        let pick = rows::dropdown(ui, "set-volume-boost", cur_label, &options);
        if let Some(rects) = Menu::item_rects(ui.ctx(), ("set-volume-boost", "menu")) {
            settings_help::report_menu(ui.ctx(), rects);
        }
        if let Some(n) = pick {
            let next = nikgob_view::VolumeBoost::ALL[n.min(nikgob_view::VolumeBoost::ALL.len() - 1)];
            if next.percent() > current.percent() && next.percent() > 100 {
                ctx.data_mut(|d| d.insert_temp(pending_id, next));
            } else {
                p.volume_boost = next;
                ctx.data_mut(|d| d.remove_temp::<nikgob_view::VolumeBoost>(pending_id));
            }
        }
    });
    if let Some(target) = ctx.data(|d| d.get_temp::<nikgob_view::VolumeBoost>(pending_id)) {
        let misc = i18n::settings::settings_misc_in(loc);
        let common = i18n::common_in(loc);
        let mut open = true;
        let res = crate::components::Dialog::new("md3e-volume-boost-confirm", misc.volume_boost_warn_title)
            .icon(crate::Icon::VolumeUp)
            .supporting(misc.volume_boost_warn_body)
            .action(common.cancel)
            .action(misc.volume_boost_confirm)
            .show(&ctx, &mut open);
        if res.action == Some(1) {
            p.volume_boost = target;
            ctx.data_mut(|d| d.remove_temp::<nikgob_view::VolumeBoost>(pending_id));
        } else if res.action == Some(0) || res.dismissed || !open {
            ctx.data_mut(|d| d.remove_temp::<nikgob_view::VolumeBoost>(pending_id));
        }
    }
}


/// «Песни из альбомов»: what an album shows and plays (added to the library: whole,
/// not added: the user's songs of it, or always one of them), and whether
/// the other versions of its songs play with it. All «Подробно»; the
/// switch of an album's «Другие версии» wins.
fn albums(ui: &mut Ui, p: &mut Prefs) {
    let loc = rows::current_locale(ui.ctx());
    group(ui, i18n::settings_tabs_in(loc).g_album_songs);
    menu(ui, Id::AlbumOpens, p);
    switch(ui, Id::AlbumVersions, &mut p.album_other_versions);
}

/// «Рекомендации»: how much new music, from where, how much of it at
/// random, the unheard, the listeners' graph.
fn recommendations(ui: &mut Ui, state: &ViewState, p: &mut Prefs) {
    let loc = rows::current_locale(ui.ctx());
    group(ui, i18n::settings_tabs_in(loc).g_recs);
    // While a preset is under the pointer the rows show what it would give.
    let mut preview = preset::row(ui, Area::Recs, p);
    let p: &mut Prefs = preview.as_mut().unwrap_or(p);
    switch(ui, Id::MixesDownloadedOnly, &mut p.mixes_downloaded_only);
    let downloaded = p.mixes_downloaded_only;
    dimmed(ui, downloaded, |ui| {
        row(ui, Id::RadioNewShare, |ui| {
            ui.add_enabled_ui(!downloaded, |ui| rows::choice(ui, Id::RadioNewShare, p));
        });
        child(ui, false, |ui| {
            for kind in [RadioKind::Track, RadioKind::Artist, RadioKind::Mix, RadioKind::Autoplay] {
                let id = Id::NewShareBy(kind);
                row(ui, id, |ui| {
                    ui.add_enabled_ui(!downloaded, |ui| rows::choice_menu(ui, id, p));
                });
            }
        });
        row(ui, Id::MixesWithNew, |ui| {
            ui.add_enabled(!downloaded, crate::components::Switch::new(&mut p.mixes_with_new).id_salt(("set-switch", Id::MixesWithNew)));
        });
    });
    // Random picks come only within the share of new music: with no new
    // music in any kind of radio the row has nothing to do.
    let no_new = p.mixes_downloaded_only
        || [RadioKind::Track, RadioKind::Artist, RadioKind::Mix, RadioKind::Autoplay]
            .into_iter()
            .all(|kind| p.new_share_of(kind) == RadioNewShare::None);
    dimmed(ui, no_new, |ui| {
        row(ui, Id::RadioExplore, |ui| {
            ui.add_enabled_ui(!no_new, |ui| rows::choice_menu(ui, Id::RadioExplore, p));
        });
    });
    menu(ui, Id::RadioUnheard, p);
    switch(ui, Id::GraphUse, &mut p.graph_use);
    menu(ui, Id::MixCardsWave, p);
    sound_model(ui, state, p);
}

/// «Нейросетевой анализ звука» and where it runs: the download's (or the
/// library's) progress under the menu while it goes, an error when the
/// model could not be had.
fn sound_model(ui: &mut Ui, state: &ViewState, p: &mut Prefs) {
    let loc = rows::current_locale(ui.ctx());
    let m = &state.sound_model;
    let mode = p.sound_neural_or(m.ready);
    let progress = match m.downloading {
        Some(pct) => Some(f32::from(pct) / 100.0),
        None => (mode.library() && m.ready && m.total > 0 && m.done < m.total).then(|| m.done as f32 / m.total as f32),
    };
    let note = (mode.library() && m.failed).then_some(Note::Error(i18n::settings_tabs_in(loc).model_failed));
    row_note(ui, Id::SoundNeural, note, |ui| {
        if let Some(f) = progress {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 6.0;
                rows::choice_menu(ui, Id::SoundNeural, p);
                crate::components::wavy_progress(ui, ("set-progress", Id::SoundNeural), f, 96.0);
            });
        } else {
            rows::choice_menu(ui, Id::SoundNeural, p);
        }
    });
    let off = !mode.library();
    dimmed(ui, off, |ui| {
        row(ui, Id::SoundDevice, |ui| {
            ui.add_enabled_ui(!off, |ui| rows::choice_menu(ui, Id::SoundDevice, p));
        });
    });
}

/// «Не нравится»: the button, the skips, and the page of the marks (the
/// speeds of tracks too).
fn dislikes(ui: &mut Ui, p: &mut Prefs, pages: &mut PageState) {
    let loc = rows::current_locale(ui.ctx());
    group(ui, i18n::settings_tabs_in(loc).g_dislikes);
    switch(ui, Id::DislikeButton, &mut p.dislike_button);
    switch(ui, Id::DislikeSkips, &mut p.dislike_skips);
    let skips = p.dislike_skips;
    child(ui, !skips, |ui| switch(ui, Id::DislikeSkipEverywhere, &mut p.dislike_skip_everywhere));
    row(ui, Id::Marks, |ui| {
        if ui.add(Button::new(i18n::common_in(loc).open).style(Style::Outlined).size(Size::S).id_salt("set-marks")).clicked() {
            pages.pending_nav = Some(Route::Marks);
        }
    });
}
