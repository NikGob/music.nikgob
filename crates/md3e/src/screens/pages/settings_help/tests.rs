    use super::*;

    #[test]
    fn glow_pulses_then_fades_out() {
        assert_eq!(glow_at(-0.1), 0.0);
        assert!(glow_at(0.0) < 0.05);
        assert!(glow_at(0.2) > 0.5);
        // A dip between the two pulses.
        assert!(glow_at(0.375) < glow_at(0.75));
        assert!(glow_at(1.4) < 0.2);
        assert_eq!(glow_at(FOCUS_S as f32), 0.0);
    }

    #[test]
    fn group_tint_comes_up_holds_and_eases_out() {
        assert_eq!(group_tint_at(-0.1, false), 0.0);
        assert_eq!(group_tint_at(0.1, false), 0.0, "waits for the page to land");
        assert!(group_tint_at(0.3, false) > 0.5);
        assert!(group_tint_at(1.0, false) > 0.99);
        assert!(group_tint_at(2.2, false) < 0.2);
        assert_eq!(group_tint_at(GROUP_S as f32, false), 0.0);
        let mut was = 1.0;
        for ms in 1200..2400 {
            let v = group_tint_at(ms as f32 / 1000.0, false);
            assert!(v <= was);
            was = v;
        }
        // Reduced motion: there at once, then only the fade.
        assert_eq!(group_tint_at(0.0, true), 1.0);
        assert_eq!(group_tint_at(1.0, true), 1.0);
        assert!(group_tint_at(2.2, true) < 0.2);
    }

    /// Every row knows its tab, level, name and ⓘ text.
    #[test]
    fn every_row_has_a_tab_a_level_a_name_and_help() {
        for &id in ALL {
            assert!(id.tab() < TABS.len(), "{id:?}");
            assert!(!id.label().is_empty(), "{id:?}");
            assert!(!id.help().is_empty(), "{id:?}");
            // A name says the thing, never its value.
            assert!(!id.label().contains(':') && !id.label().ends_with(" с"), "{id:?}: {}", id.label());
        }
    }

    /// «Просто» has the everyday controls users look for first (audio, boost,
    /// streaming/Spotify, lyrics look + models, theme, data saver, phone sync,
    /// download mode); «Подробно» adds fine-grained tuning and technical rows.
    #[test]
    fn simple_has_the_thing_and_deep_its_tuning() {
        use SettingId as S;
        for id in [
            // Core audio & recs.
            S::OutputDevice, S::VolumeBoost, S::MixesDownloadedOnly,
            // Core lyrics look & models.
            S::LyricsStyle, S::LyricsUnit, S::LyricsScale, S::LyricsLead, S::LyricsGlow,
            S::LyricsWordsPlaying, S::LyricsModels,
            S::KaraokeModel, S::KaraokeCache, S::KaraokeShowButton,
            // Core look & appearance.
            S::Language, S::Theme, S::Scheme, S::CoverShape, S::Ambient, S::BgShapes,
            S::ShowBitrate, S::NpVolume, S::HiddenMixes,
            // Core services, streaming, downloads & mesh.
            S::SpotifyEnabled, S::Spotify, S::SpotifyPlayback, S::ImportSpotify, S::ImportFiles, S::StreamCache,
            S::LikeDownload, S::Preset(v::presets::Area::Seeding), S::DownloadLimit,
            S::DownloadSource(v::SourceKey::Bandcamp),
            S::MeshEnabled, S::MeshDevices, S::LowBandwidth, S::AppUpdates, S::Storage, S::DiagnosticLogs,
            S::DownloadToasts, S::Trash,
        ] {
            assert_eq!(id.level(), Level::Simple, "{id:?}");
        }
        for id in [
            S::LyricsSmooth, S::LightSpeed, S::WaveJump, S::JumpSpeed, S::LyricsLift, S::LyricsDim, S::LyricsSoftDepth,
            S::LyricsSoftStrength, S::LyricsSoftFade, S::LyricsGapWavesAuto, S::LyricsGapWaves, S::LyricsGapHeight, S::LyricsGapSize, S::LyricsReturn, S::WaveFallback,
            S::CoverDir, S::CoverSpinSpeed, S::CoverPulseStrength, S::RingStyle,
            S::AmbientStrength, S::BgCount, S::NpVolumeHold, S::TapWait, S::ToastTime,
            S::DiscordRpc, S::LastfmKey, S::ListenbrainzToken, S::Prowlarr, S::Soulseek, S::ApiEnabled, S::SeedRatio, S::FpsLimit, S::FirstRun,
        ] {
            assert_eq!(id.level(), Level::Deep, "{id:?}");
        }
        // A row that hangs on another shows no earlier than it does.
        for (child, parent) in [
            (S::RingStyle, S::Ring),
            (S::AutostartHidden, S::Autostart),
            (S::LyricsSoftDepth, S::LyricsSoftEdges),
            (S::LyricsGapWavesAuto, S::LyricsGap),
            (S::LyricsGapWaves, S::LyricsGapWavesAuto),
            (S::LyricsGapSize, S::LyricsGap),
            (S::LyricsStreamKeep, S::LyricsStreams),
            (S::KeepTimbre, S::TrackSpeed),
            (S::AutoplayWorld, S::Autoplay),
            (S::CoverSpinSpeed, S::CoverSpin),
            (S::CoverPulseStrength, S::CoverPulse),
            (S::AmbientStrength, S::Ambient),
            (S::BgCount, S::BgShapes),
            (S::NpVolumeHold, S::NpVolume),
        ] {
            assert!(child.level() >= parent.level(), "{child:?} under {parent:?}");
        }
    }

    /// Links from other screens land on the tab that has the row now.
    #[test]
    fn linked_rows_know_their_new_tab() {
        use SettingId as S;
        for (id, tab) in [
            (S::LyricsStyle, TAB_LYRICS),
            (S::LyricsUi, TAB_SYSTEM),
            (S::LyricsModels, TAB_LYRICS),
            (S::KaraokeModel, TAB_LYRICS),
            (S::KaraokeCache, TAB_STORAGE),
            (S::KaraokeShowButton, TAB_LYRICS),
            (S::BgHue, TAB_LOOK),
            (S::MixesProfiles, TAB_LOOK),
            (S::HiddenMixes, TAB_LOOK),
            (S::LikedAlbumsPlace, TAB_LOOK),
            (S::CoverClickPause, TAB_LOOK),
            (S::Prowlarr, TAB_DOWNLOADS),
            (S::NoSeed, TAB_DOWNLOADS),
            (S::SeedRatio, TAB_DOWNLOADS),
            (S::UploadLimit, TAB_DOWNLOADS),
            (S::Soulseek, TAB_DOWNLOADS),
            (S::SoulseekUpload, TAB_DOWNLOADS),
            (S::DownloadSource(v::SourceKey::Torrents), TAB_DOWNLOADS),
            (S::LikeDownload, TAB_DOWNLOADS),
            (S::Spotify, TAB_SERVICES),
            (S::SpotifyPlayback, TAB_SERVICES),
            (S::YouTube, TAB_SERVICES),
            (S::PlaylistSync, TAB_SERVICES),
            (S::StreamAnalysis, TAB_SYSTEM),
            (S::MusicBrainz, TAB_SYSTEM),
            (S::Autoplay, TAB_MUSIC),
            (S::SearchPlay, TAB_MUSIC),
            (S::RadioSource, TAB_MUSIC),
            (S::NewShareBy(v::RadioKind::Mix), TAB_MUSIC),
            (S::DislikeButton, TAB_MUSIC),
            (S::Marks, TAB_MUSIC),
            (S::ListShuffle(v::ListKind::OwnPlaylist), TAB_MUSIC),
            (S::AlbumOpens, TAB_MUSIC),
            (S::AlbumVersions, TAB_MUSIC),
            (S::PlayerButton(v::PlayerButton::Sound), TAB_LOOK),
            (S::NavRoot, TAB_LOOK),
            (S::ApiEnabled, TAB_SYSTEM),
            (S::ApiTokens, TAB_SYSTEM),
            (S::AppUpdates, TAB_SYSTEM),
            (S::Storage, TAB_STORAGE),
            (S::StreamCache, TAB_STORAGE),
            (S::DiagnosticLogs, TAB_SYSTEM),
            (S::LowBandwidth, TAB_SYSTEM),
            (S::NetBgPreviews, TAB_SYSTEM),
            (S::FirstRun, TAB_SYSTEM),
            (S::LastfmKey, TAB_SERVICES),
            (S::ListenbrainzToken, TAB_SERVICES),
            (S::MeshKeepMasters, TAB_NET),
            (S::MeshDevices, TAB_NET),
            (S::CloudBackupEnabled, TAB_NET),
        ] {
            assert_eq!(id.tab(), tab, "{id:?}");
        }
        assert_eq!(TABS[TAB_LYRICS], nikgob_core::i18n::settings_in(Locale::Ru).tab_lyrics);
        assert_eq!(TABS[TAB_STORAGE], nikgob_core::i18n::settings_in(Locale::Ru).tab_storage);
        assert!(!stage_tab(TAB_STORAGE));
        assert!(stage_tab(TAB_LYRICS) && stage_tab(TAB_LOOK) && !stage_tab(TAB_SYSTEM));
    }

    #[test]
    fn all_contains_no_duplicate_setting_ids() {
        let mut seen = std::collections::HashSet::new();
        for &id in ALL {
            assert!(seen.insert(id), "duplicate SettingId in ALL: {id:?}");
        }
    }

    /// A link to a developer row in a handout build, or to its group, goes
    /// to a row users see; every other row is its own neighbour.
    #[test]
    fn no_link_ends_on_a_developer_row() {
        for &id in ALL {
            let n = id.user_neighbour();
            assert_ne!(n.level(), Level::Dev, "{id:?} → {n:?}");
            if id.level() != Level::Dev {
                assert_eq!(n, id);
            }
        }
        assert_eq!(SettingId::LyricsUi.user_neighbour(), SettingId::LyricsStyle);
        assert_eq!(SettingId::LyricsGpu.user_neighbour(), SettingId::LyricsModels);
    }

    /// «Ненастоящий FLAC» reads and writes the three old prefs, and nothing
    /// starts out making MP3 by itself.
    #[test]
    fn fake_flac_is_one_choice_over_three_prefs() {
        let id = SettingId::FakeFlac;
        for p in [Prefs::default(), Prefs::first_start()] {
            assert_ne!(id.chosen(&p), 3);
        }
        let mut p = Prefs::default();
        id.choose(&mut p, 3);
        assert!(p.check_fake_lossless && p.convert_fake_lossless && p.fake_flac_auto);
        id.choose(&mut p, 0);
        assert!(!p.check_fake_lossless);
        assert_eq!(id.chosen(&p), 0);
        id.choose(&mut p, 1);
        assert!(p.check_fake_lossless && !p.convert_fake_lossless);
        id.choose(&mut p, 2);
        assert!(p.check_fake_lossless && p.convert_fake_lossless && !p.fake_flac_auto);
    }

    #[test]
    fn every_choice_round_trips_through_prefs() {
        use SettingId as S;
        for id in [
            S::Language, S::Theme, S::Contrast, S::Scheme, S::CoverShape, S::CoverDir, S::AlbumDate, S::RingStyle, S::Ambient,
            S::BgShapes, S::BgColors, S::LyricsStyle, S::LyricsUnit, S::WaveFallback, S::LyricsGap, S::NpMotion, S::DblClickShape,
            S::OpusBitrate, S::NpVolume, S::LikeDownload, S::AlbumLike, S::SingleLike, S::LikedAlbumsPlace, S::PlaylistSync, S::RadioNewShare, S::RadioSource,
            S::NewShareBy(v::RadioKind::Track), S::NewShareBy(v::RadioKind::Autoplay), S::ProfileNames, S::BackgroundCards,
            S::RadioNoRepeat, S::RadioExplore, S::RadioUnheard, S::SoundNeural, S::SoundDevice, S::MixCardsWave, S::LyricsGpu, S::LyricsUi, S::ToastTime, S::LyricsStreamKeep,
            S::UpgradeEvery, S::UpgradeBar, S::UpgradeAuto, S::FakeFlac, S::ListShuffle(v::ListKind::Mix),
            S::ListShuffle(v::ListKind::Album), S::AlbumOpens, S::SearchPlay, S::KaraokeModel,
        ] {
            assert!(id.choices().len() >= 2, "{id:?}");
            for i in 0..id.choices().len() {
                let mut p = Prefs::default();
                id.choose(&mut p, i);
                assert_eq!(id.chosen(&p), i, "{id:?} option {i}");
                assert!(!id.choices()[i].help.is_empty());
            }
        }
    }

    #[test]
    fn language_setting_uses_prefs_only_and_exposes_native_endonyms() {
        use nikgob_core::i18n::{LangPref, Locale};
        let id = SettingId::Language;
        assert_eq!(id.tab(), TAB_LOOK);
        assert_eq!(id.level(), Level::Simple);
        assert_eq!(id.label_in(Locale::Ru), "Язык");
        assert_eq!(id.label_in(Locale::En), "Language");
        let ru_labels: Vec<&str> = id.choices_in(Locale::Ru).iter().map(|c| c.label).collect();
        let en_labels: Vec<&str> = id.choices_in(Locale::En).iter().map(|c| c.label).collect();
        assert_eq!(ru_labels, ["Системный", "Русский", "English"]);
        assert_eq!(en_labels, ["System", "Русский", "English"]);

        let before_global = nikgob_core::i18n::locale();
        for (i, pref) in LangPref::ALL.iter().enumerate() {
            let mut p = Prefs::default();
            id.choose(&mut p, i);
            assert_eq!(p.language, *pref);
            assert_eq!(id.chosen(&p), i);
        }
        assert_eq!(nikgob_core::i18n::locale(), before_global);
    }

    /// Presets preview the settings below them and have no help button.
    #[test]
    fn presets_round_trip_without_a_help_button() {
        use v::presets::Area;
        let ctx = egui::Context::default();
        for area in Area::ALL.into_iter().filter(|a| !a.names().is_empty()) {
            let id = SettingId::Preset(area);
            for loc in [Locale::Ru, Locale::En] {
                let labels: Vec<_> = id.choices_in(loc).iter().map(|c| c.label).collect();
                assert_eq!(labels, area.names_in(loc), "{area:?} {loc:?}");
            }
            for i in 0..area.names().len() {
                let mut p = Prefs::default();
                id.choose(&mut p, i);
                assert_eq!(id.chosen(&p), i, "{area:?} {i}");
            }
            assert_eq!(id.level(), Level::Simple);
            assert_eq!(preset_title(area), id.label());
            ctx.run_ui(egui::RawInput::default(), |ui| {
                item(ui, id, id.label(), |ui| ui.add_space(40.0));
            }).drop_without_applying_deltas();
            assert_eq!(drawn_rows(&ctx).1[0].button, Rect::NOTHING);
            assert!(ctx.read_response(egui::Id::new(("settings-help-btn", id))).is_none());
        }
        let mut own = Prefs::first_start();
        own.fps_limit = 75;
        assert_eq!(SettingId::Preset(Area::Load).chosen(&own), 3, "«Свои»");
    }

    #[test]
    fn preset_field_values_use_the_settings_units() {
        use v::presets::{Field, FieldValue};
        assert_eq!(field_text_in(Locale::Ru, Field::SeedRatio, &FieldValue::F32(0.0)), "без предела");
        assert_eq!(field_text_in(Locale::Ru, Field::SeedLimitGb, &FieldValue::U32(0)), "без лимита");
        assert_eq!(field_text_in(Locale::Ru, Field::SeedRatio, &FieldValue::F32(3.5)), "3,5");
        assert_eq!(field_text_in(Locale::Ru, Field::Ambient, &FieldValue::Ambient(v::Ambient::Reactive)), "Под звук");
        assert_eq!(field_text_in(Locale::Ru, Field::CoverShape, &FieldValue::Shape(v::CoverShape::Original)), "Квадрат");
        assert_eq!(field_text_in(Locale::Ru, Field::LyricsStyle, &FieldValue::U8(2)), "Волна");
        assert_eq!(field_text_in(Locale::Ru, Field::LyricsUnit, &FieldValue::U8(nikgob_view::LYRICS_BY_SYLLABLES)), "Слоги");
        assert_eq!(field_text_in(Locale::Ru, Field::LyricsLift, &FieldValue::F32(0.0)), "0 %");
        assert_eq!(field_text_in(Locale::Ru, Field::LyricsLightSpeed, &FieldValue::F32(0.55)), "55 %");
    }

    #[test]
    fn help_options_are_read_only_and_the_rest_of_the_row_dismisses() {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        crate::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        crate::icons::install(&ctx);
        crate::Theme::default().install(&ctx);
        let id = SettingId::UpgradeEvery;
        assert_eq!(base_body(id), Body::All);
        let prefs = Prefs::default();
        let loc = prefs.resolved_locale();
        let choices = id.choices_in(loc);
        let other = choices[(id.chosen(&prefs) + 1) % choices.len()].label;
        let mut time = 0.0;
        let mut enabled = false;
        let mut run = |events| {
            time += 0.1;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(840.0, 900.0))),
                time: Some(time),
                events,
                ..Default::default()
            };
            let mut dismissed = false;
            let mut output = ctx.run_ui(input, |ui| {
                item(ui, id, id.label_in(loc), |ui| {
                    ui.horizontal(|ui| {
                        help_button(ui, id);
                        ui.allocate_exact_size(vec2(580.0, 56.0), egui::Sense::hover());
                        let switch = ui.add(crate::components::Switch::new(&mut enabled));
                        report_control(ui.ctx(), switch.rect);
                    });
                });
                dismissed = crate::components::slider::press_dismisses(ui.ctx());
                finish(ui, &prefs, false);
            });
            output.textures_delta.clear();
            let option = output.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == other => Some(t.pos + t.galley.size() * 0.5),
                _ => None,
            });
            (option, dismissed, enabled)
        };
        let click = |pos, pressed| vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE },
        ];
        run(vec![]);
        let row = &drawn_rows(&ctx).1[0];
        run(click(row.button.center(), true));
        run(click(row.button.center(), false));
        run(vec![]);
        let option = run(vec![]).0.expect("option explanation");
        assert!(!run(click(option, true)).1);
        assert!(run(click(option, false)).0.is_some());
        let area = egui::Id::new("settings-help-pinned-card");
        assert!(ctx.read_response(area.with(("opt", 0usize))).is_none());
        let above = row.button.center() + vec2(120.0, 0.0);
        assert!(row.rect.contains(above) && !row.button.contains(above));
        assert_eq!(run(click(above, true)), (None, true, false));
        assert!(run(click(above, false)).0.is_none());

        run(click(row.button.center(), true));
        run(click(row.button.center(), false));
        run(vec![]);
        assert!(run(vec![]).0.is_some());
        let switch = row.control.unwrap().center();
        assert_eq!(run(click(switch, true)), (None, true, false));
        assert!(!run(click(switch, false)).2, "dismissing help toggled a switch");
        run(click(switch, true));
        assert!(run(click(switch, false)).2, "the next click should work");
    }

    /// The new knobs of the track screen know their stage part, and the
    /// scenes acted out come from the rows that need them.
    #[test]
    fn rows_say_what_the_stage_shows() {
        use SettingId as S;
        let p = Prefs::default();
        for id in [S::CoverSpinSpeed, S::CoverPulseStrength] {
            assert_eq!((id.scene(), id.part()), (Some(Scene::Track), Some(Part::Cover)), "{id:?}");
        }
        assert_eq!((S::RingStyle.scene(), S::RingStyle.part()), (Some(Scene::Track), Some(Part::Ring)));
        assert_eq!((S::Ring.level(), S::RingStyle.level()), (Level::Deep, Level::Deep));
        assert_eq!(S::HomeSections.scene(), Some(Scene::Home));
        assert_eq!(S::MixesProfiles.part(), Some(Part::Home(Section::Mixes)));
        assert_eq!(S::AlbumDate.scene(), Some(Scene::Album));
        assert_eq!(S::Theme.scene(), None, "the theme shows on any screen");
        assert_eq!(S::RailCompact.part(), None);
        let random = Prefs { cover_shape: v::CoverShape::Random, ..p.clone() };
        assert_eq!(S::CoverShape.script(&random), Script::RandomShape);
        assert_eq!(S::ShapeRange.script(&random), Script::RandomShape);
        let one = Prefs { cover_shape: v::CoverShape::shapes()[3], ..random.clone() };
        assert_eq!(S::ShapeRange.script(&one), Script::None, "a shape of the pool under the pointer stands still");
        assert_eq!(S::LyricsCascade.script(&p), Script::LyricsStep);
        assert_eq!(S::LyricsSoftDepth.script(&p), Script::EdgesScroll);
        assert_eq!(S::LyricsCountdown.script(&p), Script::Countdown);
        assert_eq!(S::LyricsGapSize.script(&p), Script::Interlude);
        assert_eq!(S::NpMotion.script(&p), Script::Open);
        // The stage shows a knob in the look that has it.
        let karaoke = Prefs { lyrics_style: 0, lyrics_gap_style: 0, ..p.clone() };
        assert_eq!(S::JumpSpeed.staged(&karaoke).lyrics_style, 2);
        assert_eq!(S::LyricsGapHeight.staged(&karaoke).lyrics_gap_style, 1);
        assert_eq!(S::LyricsGapWavesAuto.staged(&karaoke).lyrics_gap_style, 1);
        let staged_waves = S::LyricsGapWaves.staged(&karaoke);
        assert_eq!(staged_waves.lyrics_gap_style, 1);
        assert!(!staged_waves.lyrics_gap_waves_auto);
        assert_eq!(S::LyricsDim.staged(&karaoke), karaoke, "a row the look has is shown as it is");
        assert_eq!(S::Preset(v::presets::Area::Track).parts().len(), 4);
        assert!(S::Theme.parts().is_empty(), "the whole screen: nothing outlined");
        // Pulse and the ring default on. Those rows pulse only while the
        // switch is on; off, the stage stays calm. A shape row never pulses.
        let calm = Prefs { cover_pulse: false, ring: false, ..Prefs::default() };
        assert!(!S::CoverShape.needs_beat(&calm) && !S::RingStyle.needs_beat(&calm), "a shape stays calm");
        assert!(!S::CoverShape.needs_beat(&Prefs::default()), "a shape stays calm even when pulse is on");
        assert!(!S::CoverPulse.needs_beat(&calm), "pulse off: calm");
        assert!(S::CoverPulse.needs_beat(&Prefs { cover_pulse: true, ..calm.clone() }));
        assert!(!S::CoverPulseStrength.needs_beat(&calm));
        assert!(S::CoverPulseStrength.needs_beat(&Prefs { cover_pulse: true, ..calm.clone() }));
        assert!(S::Ring.needs_beat(&Prefs { ring: true, ..calm.clone() }));
        assert!(!S::Ring.needs_beat(&calm));
        assert!(!S::RingStyle.needs_beat(&Prefs { ring: true, ..calm.clone() }), "a look stays calm");
        assert!(S::Ambient.needs_beat(&Prefs { ambient: v::Ambient::Reactive, ..calm.clone() }));
        assert!(!S::Ambient.needs_beat(&Prefs { ambient: v::Ambient::Glow, ..calm }));
    }

    /// The card opens next to its own ⓘ, not under the row. A group title's
    /// row is the whole list; anchoring there used to drop the card at the
    /// window's corner.
    #[test]
    fn cards_open_next_to_their_button() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 800.0));
        let size = vec2(300.0, 200.0);
        let button = Rect::from_min_size(pos2(120.0, 140.0), Vec2::splat(22.0));
        assert_eq!(place(button, size, screen), pos2(button.left(), button.bottom() + GAP), "just under the ⓘ");
        // Near the bottom: above the button, still on its left edge.
        let low = Rect::from_min_size(pos2(120.0, 700.0), Vec2::splat(22.0));
        let p = place(low, size, screen);
        assert!(p.y + size.y <= low.top() + 0.01, "flips above, {p:?}");
        assert!((p.x - low.left()).abs() < 0.01, "stays on the ⓘ, {p:?}");
        // No room to the right: the card grows left, still touching the ⓘ.
        let edge = Rect::from_min_size(pos2(1100.0, 140.0), Vec2::splat(22.0));
        let p = place(edge, size, screen);
        assert!(p.x + size.x <= screen.right() - 8.0 + 0.01, "on screen, {p:?}");
        assert!((p.x + size.x - edge.right()).abs() < 0.01, "flips left onto the ⓘ, {p:?}");
        assert!((p.y - (edge.bottom() + GAP)).abs() < 0.01, "still just under it, {p:?}");
        // A ⓘ in the bottom-right corner flips above and left, next to itself.
        let corner = Rect::from_min_size(pos2(1160.0, 760.0), Vec2::splat(22.0));
        let p = place(corner, size, screen);
        assert!(p.y + size.y <= corner.top() + 0.01, "above the corner ⓘ, {p:?}");
        assert!((p.x + size.x - corner.right()).abs() < 0.01, "left onto the corner ⓘ, {p:?}");
        assert!(p.x >= screen.left() && p.y >= screen.top());
    }

    #[test]
    fn settings_catalog_uses_karaoke_terminology_without_legacy_word() {
        let forbidden = "минусов";
        for &id in ALL {
            let label_ru = id.label_in(Locale::Ru).to_lowercase();
            let help_ru = id.help_in(Locale::Ru).to_lowercase();
            assert!(!label_ru.contains(forbidden), "{id:?} label: {label_ru}");
            assert!(!help_ru.contains(forbidden), "{id:?} help: {help_ru}");
            for c in id.choices_in(Locale::Ru) {
                assert!(!c.label.to_lowercase().contains(forbidden), "{id:?} choice: {}", c.label);
                assert!(!c.help.to_lowercase().contains(forbidden), "{id:?} choice help: {}", c.help);
            }
        }
        assert!(SettingId::KaraokeModel.label_in(Locale::Ru).to_lowercase().contains("караоке"));
        assert!(SettingId::KaraokeModel.help_in(Locale::Ru).to_lowercase().contains("караоке"));
    }
