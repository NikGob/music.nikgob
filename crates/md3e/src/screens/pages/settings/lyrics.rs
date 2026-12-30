//! «Тексты»: the models that listen to the voice, how the lyrics look,
//! where texts come from and what lights up by itself. The stage beside
//! the rows shows the lyrics.

use egui::{ScrollArea, Ui};
use nikgob_core::i18n;
use nikgob_view::{Command, LYRICS_BY_LETTERS, Prefs, ViewState};

use super::super::{PageState, settings_help::SettingId as Id};
use super::preset;
use super::rows::{self, Note, Num, child, dimmed, group, menu, segments, sub, switch};
use super::{out_push, size_label, take_pushed};
use crate::{
    Icon, Theme, TypeRole,
    components::{Button, Dialog, IconButton, Size, Style},
};

pub(super) fn show(ui: &mut Ui, state: &ViewState, p: &mut Prefs, pages: &mut PageState, out: &mut Vec<Command>) {
    let st = i18n::settings_tabs();
    look(ui, p);

    group(ui, st.g_lyrics_search);
    switch(ui, Id::LyricsFromStreams, &mut p.lyrics_from_streams);
    switch(ui, Id::LyricsGenius, &mut p.lyrics_genius);
    switch(ui, Id::SaveLyrics, &mut p.save_found_lyrics);
    switch(ui, Id::LyricsCheck, &mut p.lyrics_check);
    switch(ui, Id::LyricsKeepMisfits, &mut p.lyrics_keep_misfits);

    group(ui, st.g_lyrics_auto);
    switch(ui, Id::LyricsWordsPlaying, &mut p.lyrics_words_playing);
    switch(ui, Id::LyricsLinesAuto, &mut p.lyrics_lines_auto);
    switch(ui, Id::LyricsStreams, &mut p.lyrics_streams);
    let streams = p.lyrics_streams;
    child(ui, !streams, |ui| segments(ui, Id::LyricsStreamKeep, p));
    switch(ui, Id::LyricsRecognize, &mut p.lyrics_recognize);

    group(ui, st.models);
    models(ui, state, out);

    if state.karaoke.available {
        karaoke(ui, state, p, pages, out);
    }
}

/// Karaoke model and memory status, stem cache limit and usage, a link
/// to Storage and the optional quick mic button.
fn karaoke(ui: &mut Ui, state: &ViewState, p: &mut Prefs, pages: &mut PageState, out: &mut Vec<Command>) {
    let loc = rows::current_locale(ui.ctx());
    let k = i18n::karaoke_in(loc);
    group(ui, k.title);
    segments(ui, Id::KaraokeModel, p);
    karaoke_model_memory_row(ui, loc, state.karaoke.loaded_model, out);

    let used = state.karaoke.cache_bytes;
    let entries = state.karaoke.cache_entries;
    let usage = if used > 0 {
        let sz = nikgob_view::size_in(loc, used);
        if entries > 0 {
            format!("{} · {sz}", i18n::tracks_count_in(loc, u64::from(entries)))
        } else {
            match loc {
                i18n::Locale::Ru => format!("Занято: {sz}"),
                i18n::Locale::En => format!("Used: {sz}"),
            }
        }
    } else if p.karaoke_cache_mb == nikgob_view::KARAOKE_CACHE_MB_OFF {
        k.cache_off_note.to_owned()
    } else {
        match loc {
            i18n::Locale::Ru => "Пусто".to_owned(),
            i18n::Locale::En => "Empty".to_owned(),
        }
    };
    let open = IconButton::new(Icon::ArrowForward)
        .tooltip(i18n::storage_in(loc).tip_open_karaoke_in_storage)
        .id_salt("karaoke-cache-storage");
    let target = crate::tokens::spacing::TARGET;
    let unlimited_stop = (nikgob_view::KARAOKE_CACHE_MB_MAX + 128) as f32;
    let slider_val = if p.karaoke_cache_mb == nikgob_view::KARAOKE_CACHE_MB_UNLIMITED {
        unlimited_stop
    } else {
        p.karaoke_cache_mb as f32
    };
    let num = Num::new(0.0, unlimited_stop, 128.0, 0, "")
        .zero(k.cache_off)
        .max_label(k.cache_unlimited)
        .mb_auto_gb();
    if let Some(v) = rows::slider_note_with(
        ui,
        Id::KaraokeCache,
        Some(Note::Value(&usage)),
        slider_val,
        num,
        target + 8.0,
        |ui| {
            if ui.add_sized([target, target], open).clicked() {
                super::storage::open_category(pages, Id::KaraokeCache);
            }
        },
    ) {
        p.karaoke_cache_mb = if v >= (nikgob_view::KARAOKE_CACHE_MB_MAX + 64) as f32 {
            nikgob_view::KARAOKE_CACHE_MB_UNLIMITED
        } else if v < 64.0 {
            nikgob_view::KARAOKE_CACHE_MB_OFF
        } else {
            nikgob_view::clamp_karaoke_cache_mb(v.round() as u32)
        };
    }

    switch(ui, Id::KaraokeShowButton, &mut p.karaoke_show_button);
}

fn karaoke_loaded_status(
    loc: i18n::Locale,
    loaded: Option<nikgob_view::LoadedStemModel>,
) -> String {
    let k = i18n::karaoke_in(loc);
    match loaded {
        Some(m) => {
            let name = match m.model {
                nikgob_view::StemModelUsed::RoFormer => k.model_roformer,
                nikgob_view::StemModelUsed::KimVocal2 => k.model_kim,
            };
            let where_loaded = if m.on_gpu {
                k.model_loaded_gpu
            } else {
                k.model_loaded_cpu
            };
            format!("{name} · {where_loaded}")
        }
        None => k.model_unloaded.to_owned(),
    }
}

fn karaoke_model_memory_row(
    ui: &mut Ui,
    loc: i18n::Locale,
    loaded: Option<nikgob_view::LoadedStemModel>,
    out: &mut Vec<Command>,
) {
    let k = i18n::karaoke_in(loc);
    let s = Theme::get(ui.ctx()).scheme;
    let status = karaoke_loaded_status(loc, loaded);
    let status_col = if loaded.is_some() {
        s.on_surface
    } else {
        s.on_surface_variant
    };
    let unload_btn = Button::new(k.unload_model)
        .style(Style::Tonal)
        .size(Size::S)
        .enabled(loaded.is_some())
        .id_salt("karaoke-unload-model");
    let full = rows::column_room(ui);
    let btn_w = unload_btn.natural_width(ui);
    let narrow = crate::is_phone(ui.ctx()) || full < btn_w + 180.0;
    let can_unload = loaded.is_some();
    if narrow {
        ui.vertical(|ui| {
            ui.set_max_width(full);
            ui.spacing_mut().item_spacing.y = 6.0;
            ui.label(TypeRole::BodyMedium.style().rich(status, status_col));
            if ui.add_enabled(can_unload, unload_btn).clicked() && can_unload {
                out.push(Command::KaraokeUnloadModel);
            }
        });
    } else {
        ui.allocate_ui_with_layout(
            egui::vec2(full, Size::S.height()),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                let text_w = (full - btn_w - 12.0).max(80.0);
                ui.add_sized(
                    egui::vec2(text_w, 20.0),
                    egui::Label::new(TypeRole::BodyMedium.style().rich(status, status_col))
                        .truncate(),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add_enabled(can_unload, unload_btn).clicked() && can_unload {
                        out.push(Command::KaraokeUnloadModel);
                    }
                });
            },
        );
    }
    ui.add_space(4.0);
}

/// «Вид текста», under its subtitles: the line being sung (the animation,
/// its step and how it moves), the whole text (the size, the lines around,
/// the edges), the pause in the song.
fn look(ui: &mut Ui, p: &mut Prefs) {
    let st = i18n::settings_tabs();
    group(ui, st.g_lyrics_look);
    // «Караоке · Спокойно · Прыжок · Чётко» (and «Свои»): live tiles; the
    // one under the pointer is shown in the rows and on the stage.
    let mut preview = preset::row(ui, nikgob_view::presets::Area::Lyrics, p);
    let p: &mut Prefs = preview.as_mut().unwrap_or(p);

    sub(ui, st.g_sung_line);
    segments(ui, Id::LyricsStyle, p);
    segments(ui, Id::LyricsUnit, p);
    // Focus by letters brightens the whole line: nothing to smooth, nothing
    // lights up by itself.
    let whole_line = p.lyrics_style == 1 && p.lyrics_unit == LYRICS_BY_LETTERS;
    child(ui, whole_line, |ui| {
        if let Some(v) = rows::slider(ui, Id::LyricsSmooth, p.lyrics_smooth, Num::pct(0.0, 1.0, 0.05)) {
            p.lyrics_smooth = v;
        }
        if let Some(v) = rows::slider(ui, Id::LightSpeed, p.lyrics_light_speed, Num::pct(0.0, 1.0, 0.05)) {
            p.lyrics_light_speed = v;
        }
    });
    // The jump is the wave's.
    child(ui, p.lyrics_style != 2, |ui| {
        if let Some(v) = rows::slider(ui, Id::WaveJump, p.lyrics_wave_jump, Num::new(0.0, 2.0, 0.1, 1, "")) {
            p.lyrics_wave_jump = v;
        }
        if let Some(v) = rows::slider(ui, Id::JumpSpeed, p.lyrics_jump_speed, Num::pct(0.5, 2.0, 0.05)) {
            p.lyrics_jump_speed = v;
        }
    });
    // The sung words float up under karaoke.
    child(ui, p.lyrics_style != 0, |ui| {
        if let Some(v) = rows::slider(ui, Id::LyricsLift, p.lyrics_lift, Num::pct(0.0, 1.0, 0.05)) {
            p.lyrics_lift = v;
        }
    });
    if let Some(v) = rows::slider(ui, Id::LyricsLead, p.lyrics_lead, Num::new(-0.5, 0.5, 0.05, 2, st.suffix_sec).signed()) {
        p.lyrics_lead = v;
    }
    switch(ui, Id::LyricsGlow, &mut p.lyrics_glow);
    // Every look and unit falls back but Focus by letters, which is the
    // calm Focus already.
    dimmed(ui, whole_line, |ui| menu(ui, Id::WaveFallback, p));

    sub(ui, st.g_full_text);
    if let Some(v) = rows::slider(ui, Id::LyricsScale, p.lyrics_scale, Num::pct(0.8, 1.4, 0.05)) {
        p.lyrics_scale = v;
    }
    if let Some(v) = rows::slider(ui, Id::LyricsDim, p.lyrics_dim, Num::pct(0.0, 1.0, 0.05)) {
        p.lyrics_dim = v;
    }
    switch(ui, Id::LyricsCascade, &mut p.lyrics_cascade);
    switch(ui, Id::LyricsSoftEdges, &mut p.lyrics_soft_edges);
    let soft = p.lyrics_soft_edges;
    child(ui, !soft, |ui| {
        if let Some(v) = rows::slider(ui, Id::LyricsSoftDepth, p.lyrics_soft_depth, Num::pct(0.08, 0.4, 0.01)) {
            p.lyrics_soft_depth = v;
        }
        if let Some(v) = rows::slider(ui, Id::LyricsSoftFade, p.lyrics_soft_fade, Num::pct(0.0, 1.0, 0.05)) {
            p.lyrics_soft_fade = v;
        }
        if let Some(v) = rows::slider(ui, Id::LyricsSoftStrength, p.lyrics_soft_strength, Num::pct(0.0, 1.5, 0.05)) {
            p.lyrics_soft_strength = v;
        }
    });
    if let Some(v) = rows::slider(ui, Id::LyricsReturn, p.lyrics_return_s, Num::new(1.0, 15.0, 1.0, 0, st.suffix_sec)) {
        p.lyrics_return_s = v;
    }

    sub(ui, st.g_song_pause);
    menu(ui, Id::LyricsGap, p);
    // The waves are the wavy rings'; crest count adapts automatically by
    // default, or stays fixed at the user's chosen number when adaptive is off.
    let wavy = matches!(p.lyrics_gap_style, 1 | 3);
    child(ui, false, |ui| {
        dimmed(ui, !wavy, |ui| {
            switch(ui, Id::LyricsGapWavesAuto, &mut p.lyrics_gap_waves_auto);
            let auto_waves = p.lyrics_gap_waves_auto;
            child(ui, wavy && auto_waves, |ui| {
                if let Some(v) = rows::slider(ui, Id::LyricsGapWaves, p.lyrics_gap_waves, Num::new(3.0, 16.0, 1.0, 0, "")) {
                    p.lyrics_gap_waves = v.round();
                    p.lyrics_gap_waves_auto = false;
                }
            });
            if let Some(v) = rows::slider(ui, Id::LyricsGapHeight, p.lyrics_gap_height, Num::pct(0.5, 2.0, 0.05)) {
                p.lyrics_gap_height = v;
            }
        });
        if let Some(v) = rows::slider(ui, Id::LyricsGapSize, p.lyrics_gap_size, Num::pct(0.8, 1.5, 0.05)) {
            p.lyrics_gap_size = v;
        }
    });
    switch(ui, Id::LyricsCountdown, &mut p.lyrics_countdown);
}

/// Orders alignment/separation models for the Models dialog, surfacing both
/// karaoke vocal separators (`separator` / Kim Vocal 2 and `separator-deep` /
/// Mel-Band RoFormer) near the top whenever karaoke is available.
fn ordered_models<'a>(
    models: &'a [nikgob_view::AlignModel],
    karaoke_available: bool,
) -> Vec<&'a nikgob_view::AlignModel> {
    if !karaoke_available {
        return models.iter().collect();
    }
    let priority = |key: &str| match key {
        "runtime" => 0usize,
        "separator" => 1,
        "separator-deep" => 2,
        _ => 3,
    };
    let mut out: Vec<(usize, usize, &'a nikgob_view::AlignModel)> = models
        .iter()
        .enumerate()
        .map(|(i, m)| (priority(&m.key), i, m))
        .collect();
    out.sort_by_key(|(p, i, _)| (*p, *i));
    out.into_iter().map(|(_, _, m)| m).collect()
}

/// «Модели»: a compact row (how many are here, how much they weigh) that
/// opens the list. The list used to sit at the bottom of the tab.
fn models(ui: &mut Ui, state: &ViewState, out: &mut Vec<Command>) {
    let a = &state.align;
    let loc = rows::current_locale(ui.ctx());
    let st = i18n::settings_tabs_in(loc);
    let common = i18n::common_in(loc);
    let open_id = egui::Id::new("lyrics-models-open");
    let ready = a.models.iter().filter(|m| m.state == nikgob_view::ModelState::Ready).count();
    let bytes: u64 = a.models.iter().map(|m| m.size).sum();
    let summary =
        i18n::settings_tabs::fmt_models_summary_in(loc, ready, a.models.len(), &size_label(bytes));
    rows::titled(ui, Id::LyricsModels, |ui| {
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), Size::S.height()),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                ui.label(
                    TypeRole::BodyLarge
                        .style()
                        .rich(summary, Theme::get(ui.ctx()).scheme.on_surface),
                );
                if ui
                    .add(
                        Button::new(common.open)
                            .style(Style::Outlined)
                            .size(Size::S)
                            .id_salt("lyrics-models-open"),
                    )
                    .clicked()
                {
                    ui.ctx().data_mut(|d| d.insert_temp(open_id, true));
                }
            },
        );
        if let Some(e) = &a.error {
            ui.label(TypeRole::BodyMedium.style().rich(e, Theme::get(ui.ctx()).scheme.error));
        }
    });
    if ui.ctx().data(|d| d.get_temp::<bool>(open_id)).unwrap_or(false) {
        let mut open = true;
        let s = Theme::get(ui.ctx()).scheme;
        let ordered = ordered_models(&state.align.models, state.karaoke.available);
        let r = Dialog::new("lyrics-models", st.models)
            .max_width(560.0)
            .action(common.close)
            .show_with(ui.ctx(), &mut open, |ui| {
                if let Some(e) = &state.align.error {
                    ui.label(TypeRole::BodyMedium.style().rich(e, s.error));
                    ui.add_space(8.0);
                }
                ScrollArea::vertical().max_height(420.0).show(ui, |ui| {
                    crate::components::segmented_list(ui, ordered.len(), |i| {
                        let m = ordered[i];
                        let key = m.key.clone();
                        let model_state = m.state;
                        let item = crate::components::ListItem::new(m.label.clone())
                            .supporting(size_label(m.size))
                            .id_salt(("align-model", m.key.as_str()));
                        item.trailing(move |ui: &mut Ui| match model_state {
                            nikgob_view::ModelState::Ready => {
                                if ui
                                    .add(
                                        IconButton::new(Icon::Delete)
                                            .tooltip(common.delete)
                                            .id_salt(("align-model-del", key.clone())),
                                    )
                                    .clicked()
                                {
                                    out_push(
                                        ui,
                                        Command::AlignModel {
                                            key: key.clone(),
                                            download: false,
                                        },
                                    );
                                }
                            }
                            nikgob_view::ModelState::Downloading(f) => {
                                crate::components::wavy_progress(
                                    ui,
                                    ("align-model-dl", key.clone()),
                                    f,
                                    96.0,
                                );
                            }
                            nikgob_view::ModelState::Missing => {
                                if ui
                                    .add(
                                        Button::new(st.download)
                                            .style(Style::Tonal)
                                            .size(Size::Xs)
                                            .id_salt(("align-model-get", key.clone())),
                                    )
                                    .clicked()
                                {
                                    out_push(
                                        ui,
                                        Command::AlignModel {
                                            key: key.clone(),
                                            download: true,
                                        },
                                    );
                                }
                            }
                        })
                    });
                });
            });
        for c in take_pushed(ui) {
            out.push(c);
        }
        if r.action.is_some() || r.dismissed || !open {
            ui.ctx().data_mut(|d| d.remove::<bool>(open_id));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Modifiers, PointerButton, Pos2, RawInput, Rect, vec2};
    use nikgob_view::{AlignModel, LoadedStemModel, ModelState, StemModelUsed};

    fn test_ctx() -> egui::Context {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        crate::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        crate::icons::install(&ctx);
        Theme::default().with_reduced_motion(true).install(&ctx);
        ctx
    }

    #[test]
    fn karaoke_loaded_status_formats_gpu_cpu_and_unloaded() {
        let gpu = karaoke_loaded_status(
            i18n::Locale::Ru,
            Some(LoadedStemModel {
                model: StemModelUsed::RoFormer,
                on_gpu: true,
            }),
        );
        assert!(
            gpu.contains("Mel-Band RoFormer") && gpu.contains("GPU"),
            "{gpu}"
        );

        let cpu = karaoke_loaded_status(
            i18n::Locale::En,
            Some(LoadedStemModel {
                model: StemModelUsed::KimVocal2,
                on_gpu: false,
            }),
        );
        assert!(cpu.contains("Kim Vocal 2") && cpu.contains("CPU"), "{cpu}");

        assert_eq!(
            karaoke_loaded_status(i18n::Locale::Ru, None),
            i18n::karaoke_in(i18n::Locale::Ru).model_unloaded
        );
    }

    #[test]
    fn karaoke_unload_button_emits_command_only_when_model_is_loaded() {
        let ctx = test_ctx();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(620.0, 420.0));
        let mut t = 0.0;
        let label = i18n::karaoke_in(i18n::Locale::Ru).unload_model;
        let click = |pos: Pos2, pressed: bool| {
            vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                },
            ]
        };

        let mut run =
            |loaded: Option<LoadedStemModel>, events: Vec<Event>| -> (Option<Pos2>, Vec<Command>) {
                t += 0.1;
                let mut cmds = Vec::new();
                let mut out = ctx.run_ui(
                    RawInput {
                        screen_rect: Some(screen),
                        time: Some(t),
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        rows::set_column_right(ui.ctx(), 560.0);
                        karaoke_model_memory_row(ui, i18n::Locale::Ru, loaded, &mut cmds);
                    },
                );
                out.textures_delta.clear();
                let btn_pos = out.shapes.iter().find_map(|s| match &s.shape {
                    egui::Shape::Text(txt) if txt.galley.text() == label => {
                        Some(txt.pos + txt.galley.size() * 0.5)
                    }
                    _ => None,
                });
                (btn_pos, cmds)
            };

        // Disabled when no model is loaded: clicking must emit nothing.
        let (btn_pos, _) = run(None, Vec::new());
        let pos = btn_pos.expect("unload button visible");
        run(None, click(pos, true));
        let (_, cmds) = run(None, click(pos, false));
        assert!(
            cmds.is_empty(),
            "disabled unload button must not emit: {cmds:?}"
        );

        // Enabled when a model is loaded: clicking emits Command::KaraokeUnloadModel.
        let loaded = Some(LoadedStemModel {
            model: StemModelUsed::RoFormer,
            on_gpu: true,
        });
        let (btn_pos, _) = run(loaded, Vec::new());
        let pos = btn_pos.expect("enabled unload button");
        run(loaded, click(pos, true));
        let (_, cmds) = run(loaded, click(pos, false));
        assert_eq!(cmds, vec![Command::KaraokeUnloadModel]);
    }

    #[test]
    fn ordered_models_always_surfaces_both_karaoke_separators() {
        let sample = |key: &str| AlignModel {
            key: key.to_owned(),
            label: key.to_owned(),
            size: 100,
            state: ModelState::Missing,
        };
        let list = vec![
            sample("runtime"),
            sample("separator"),
            sample("ru"),
            sample("en"),
            sample("whisper"),
            sample("separator-deep"),
            sample("sound"),
        ];
        let keys: Vec<&str> = ordered_models(&list, true)
            .into_iter()
            .map(|m| m.key.as_str())
            .collect();
        assert_eq!(&keys[..3], ["runtime", "separator", "separator-deep"]);
        assert_eq!(keys.len(), list.len());
    }
}
