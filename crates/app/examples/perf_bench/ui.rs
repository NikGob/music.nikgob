//! Suite 1: Headless egui + `Md3eUi` UI frame-time, hitch, tessellation and
//! allocation benchmarks.
//!
//! Runs the real desktop MD3E interface headless against deterministic
//! synthetic `ViewState` fixtures (zero network or disk I/O), measuring
//! `Context::run_ui` (`Md3eUi::frame` + layout) and `Context::tessellate`
//! separately per frame along with mesh geometry, allocation counts, and
//! texture delta uploads.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use egui::{
    Context, Event, FontDefinitions, Modifiers, MouseWheelUnit, PointerButton, Pos2, RawInput, Rect,
    TouchPhase, ViewportId, pos2, vec2,
};
use nikgob_core::model::Uuid;
use nikgob_md3e::{ColorScheme, Theme, screens::Md3eUi};
use nikgob_view::{
    Ambient, ArtistCard, ArtistId, ArtistLinks, BgShapes, Command, Cover, CoverShape, HomeShelf,
    HomeShelfKind, HomeView, KaraokeNext, KaraokePhase, KaraokeScope, KaraokeView, LIKED_PLAYLIST,
    LaneCard, LibraryTab, LoadedStemModel, LyricLine, LyricWord, LyricsSource, LyricsSync,
    LyricsView, MixCard, MixId, MixKey, NpSlot, PlaylistCard, PlaylistCoverMode, PlaylistId,
    Prefs, QueueEntry, ReleaseCard, ReleaseId, ReleaseType, Route, ShelfAlbum, Shortcut,
    SourceKind, Status, StemModelUsed, TileKind, TrackId, TrackRow, ViewState,
};

use crate::alloc::Snapshot;
use crate::stats::{Config, UiFrame, UiScenarioResult};

/// Fixed 120 Hz virtual frame step for deterministic animation & scrolling.
const DT: f64 = 1.0 / 120.0;
const MAX_TEXTURE_SIDE: usize = 8192;
const TOP_PROF_SCOPES: usize = 8;

/// Deterministic SplitMix64 PRNG so every fixture is identical across runs.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed ^ 0x9E37_79B9_7F4A_7C15)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn next_u128(&mut self) -> u128 {
        (u128::from(self.next_u64()) << 64) | u128::from(self.next_u64())
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[(self.next_u64() as usize) % items.len()]
    }

    fn track_id(&mut self) -> TrackId {
        TrackId::from_uuid(Uuid::from_u128(self.next_u128()))
    }

    fn release_id(&mut self) -> ReleaseId {
        ReleaseId::from_uuid(Uuid::from_u128(self.next_u128()))
    }

    fn artist_id(&mut self) -> ArtistId {
        ArtistId::from_uuid(Uuid::from_u128(self.next_u128()))
    }

    fn playlist_id(&mut self) -> PlaylistId {
        PlaylistId::from_uuid(Uuid::from_u128(self.next_u128()))
    }
}

const ARTISTS: &[&str] = &[
    "Кино",
    "Земфира",
    "Скриптонит",
    "Монеточка",
    "ZUTOMAYO",
    "YOASOBI",
    "Kenshi Yonezu",
    "Kevin Penkin",
    "Daft Punk",
    "Radiohead",
    "Massive Attack",
    "Björk",
    "米津玄師",
    "宇多田ヒカル",
    "ずっと真夜中でいいのに。",
    "Aimer",
    "Оксимирон",
    "Би-2",
    "Мумий Тролль",
    "Boards of Canada",
];

const TITLES: &[&str] = &[
    "Группа крови",
    "Звезда по имени Солнце",
    "Ночной свет",
    "Северное сияние",
    "Midnight Resonance",
    "Velvet Horizon",
    "Neon Raindrop",
    "Glass Cathedral",
    "秒針を噛む",
    "夜に駆ける",
    "残響散歌",
    "静かな海へ",
    "Электрический закат",
    "Тишина на рассвете",
    "Solstice Drift",
    "Echoes in Amber",
];

const ALBUMS: &[&str] = &[
    "Чёрный альбом",
    "Последний герой",
    "Северный ветер",
    "Random Access Echoes",
    "In Rainbows Live",
    "潜潜話",
    "THE BOOK",
    "深海のアリア",
    "Ночные огни",
    "Aether & Dust",
    "Горизонт событий",
    "Stillwater Sessions",
];

const QUALITIES: &[&str] = &["FLAC", "FLAC → Opus 160", "MP3 320", "Opus ~160 кбит/с"];

const SEEDS: &[u32] = &[
    0xFF_6750A4,
    0xFF_B3261E,
    0xFF_006A6A,
    0xFF_8B5000,
    0xFF_386A20,
    0xFF_0061A4,
    0xFF_984061,
    0xFF_5B52A8,
];

fn synth_cover(rng: &mut Rng, idx: usize) -> Cover {
    Cover {
        path: PathBuf::from(format!("bench_cover_{idx:05}.jpg")),
        seed: Some(*rng.pick(SEEDS)),
        ambient: None,
    }
}

fn synth_artist(rng: &mut Rng, idx: usize) -> ArtistCard {
    let base = *rng.pick(ARTISTS);
    let name = if idx < ARTISTS.len() {
        base.to_owned()
    } else {
        format!("{base} #{idx}")
    };
    ArtistCard {
        id: rng.artist_id(),
        name,
        image: Some(synth_cover(rng, idx)),
        liked: idx.is_multiple_of(3),
        track_count: 8 + (rng.next_u64() as u32 % 48),
        latin: None,
        character: false,
    }
}

fn synth_release(rng: &mut Rng, idx: usize, artist: &ArtistCard) -> ReleaseCard {
    let base = *rng.pick(ALBUMS);
    let title = if idx < ALBUMS.len() {
        base.to_owned()
    } else {
        format!("{base} · Vol. {}", idx + 1)
    };
    let tracks = 8 + (rng.next_u64() as u32 % 10);
    ReleaseCard {
        id: rng.release_id(),
        title,
        artist: artist.name.clone(),
        artists: ArtistLinks::single(artist.name.clone(), Some(artist.id)),
        year: Some(1988 + (idx as i32 % 38)),
        release_type: match idx % 7 {
            5 => ReleaseType::Ep,
            6 => ReleaseType::Single,
            _ => ReleaseType::Album,
        },
        cover: Some(synth_cover(rng, idx)),
        local_tracks: tracks,
        total_tracks: Some(tracks),
        liked: idx.is_multiple_of(4),
        added_at: 1_730_000_000_000_i64 - (idx as i64 * 86_400_000),
        better: false,
        mine: None,
        mine_local: tracks,
        whole: true,
    }
}

fn synth_track(rng: &mut Rng, idx: usize, artist: &ArtistCard, release: &ReleaseCard) -> TrackRow {
    let base = *rng.pick(TITLES);
    let title = format!("{base} {}", idx + 1);
    let secs = 145 + (rng.next_u64() % 180);
    TrackRow {
        id: rng.track_id(),
        title,
        artist: artist.name.clone(),
        album: Some(release.title.clone()),
        release_id: Some(release.id),
        artists: ArtistLinks::single(artist.name.clone(), Some(artist.id)),
        disc_no: 1,
        track_no: (idx as u32 % 14) + 1,
        duration: Some(Duration::from_secs(secs)),
        quality: Some((*rng.pick(QUALITIES)).to_owned()),
        source: Some(SourceKind::LocalFile),
        has_local: true,
        liked: idx.is_multiple_of(5),
        cover: release.cover.clone(),
        clip: false,
        in_library: true,
        temporary: false,
        recording_local: false,
    }
}

fn base_prefs() -> Prefs {
    Prefs {
        first_run: false,
        name_prompt: false,
        user_name: "Ник".into(),
        reduced_motion: false,
        smooth_scroll: true,
        progress_wave: true,
        ui_scale: 1.0,
        ..Prefs::default()
    }
}

fn make_playing_state(rng: &mut Rng) -> (ViewState, TrackRow) {
    let mut state = ViewState {
        prefs: base_prefs(),
        revision: 1,
        ..ViewState::default()
    };
    let artist = synth_artist(rng, 0);
    let release = synth_release(rng, 0, &artist);
    let current = synth_track(rng, 0, &artist, &release);
    let next_entries: Vec<QueueEntry> = (1..=4)
        .map(|k| {
            let a = synth_artist(rng, k);
            let r = synth_release(rng, k, &a);
            QueueEntry {
                entry: k as u64,
                track: synth_track(rng, k, &a, &r),
                why: None,
                guest: false,
            }
        })
        .collect();

    state.player.status = Status::Playing;
    state.player.current = Some(current.clone());
    state.player.duration = Some(Duration::from_secs(240));
    state.player.position = Duration::from_secs(42);
    state.player.at = Instant::now();
    state.player.rate = 1.0;
    state.player.speed = 1.0;
    state.player.volume = 0.78;

    state.queue.current = Some(current.clone());
    state.queue.current_entry = Some(0);
    state.queue.next = next_entries;
    state.library.loaded = true;
    (state, current)
}

fn build_home_state(seed: u64) -> ViewState {
    let mut rng = Rng::new(seed ^ 0x101);
    let (mut state, _) = make_playing_state(&mut rng);

    let artists: Vec<ArtistCard> = (0..24).map(|i| synth_artist(&mut rng, i)).collect();
    let releases: Vec<ReleaseCard> = (0..48)
        .map(|i| synth_release(&mut rng, i, &artists[i % artists.len()]))
        .collect();
    let tracks: Vec<TrackRow> = (0..72)
        .map(|i| synth_track(&mut rng, i, &artists[i % artists.len()], &releases[i % releases.len()]))
        .collect();

    let playlists: Vec<PlaylistCard> = (0..4)
        .map(|i| PlaylistCard {
            id: if i == 0 { LIKED_PLAYLIST } else { rng.playlist_id() },
            name: if i == 0 { "Любимые".into() } else { format!("Плейлист дня {i}") },
            cover: Some(synth_cover(&mut rng, i)),
            covers: (0..4).map(|c| synth_cover(&mut rng, i * 4 + c)).collect(),
            track_count: 32 + i as u32 * 14,
            pinned: i == 0,
            cover_mode: PlaylistCoverMode::Smart,
            service: None,
        })
        .collect();

    let shortcuts: Vec<Shortcut> = (0..8)
        .map(|i| match i % 3 {
            0 => Shortcut::Release(releases[i].clone()),
            1 => Shortcut::Playlist(
                playlists[i % playlists.len()].clone(),
                playlists[i % playlists.len()].covers.clone(),
            ),
            _ => Shortcut::Artist(artists[i % artists.len()].clone()),
        })
        .collect();

    let lane_specs = [
        (MixKey::Daily(0), "Микс дня"),
        (MixKey::Part(2), "На вечер"),
        (MixKey::Profile(1), "Русский рок и инди"),
        (MixKey::Calm, "Спокойное"),
        (MixKey::Lively, "Энергичное"),
        (MixKey::OnRepeat, "На повторе"),
    ];
    let lanes: Vec<LaneCard> = lane_specs
        .iter()
        .enumerate()
        .map(|(i, &(key, title))| LaneCard {
            key,
            title: title.into(),
            mix_title: None,
            short_titles: Vec::new(),
            artists: (0..3).map(|k| artists[(i * 3 + k) % artists.len()].name.clone()).collect(),
            new_artists: Vec::new(),
            covers: (0..4).map(|k| synth_cover(&mut rng, i * 4 + k)).collect(),
            new_cover: None,
            tracks: tracks[i * 10..(i * 10 + 12).min(tracks.len())].to_vec(),
            new_tracks: Vec::new(),
            blend_base: Some(i as u32 + 1),
            queue: None,
            why: Some("По твоим недавним прослушиваниям".into()),
        })
        .collect();

    let tile_kinds = [
        (TileKind::OnRepeat, "НА ПОВТОРЕ", "На повторе"),
        (TileKind::YearAgo, "ГОД НАЗАД", "В этот день год назад"),
        (TileKind::Season, "СЕЗОН", "Зимняя коллекция"),
        (TileKind::Rediscover, "ДАВНО НЕ СЛУШАЛ", "Забытое любимое"),
        (TileKind::ArtistOfDay, "ИСПОЛНИТЕЛЬ ДНЯ", "ZUTOMAYO"),
        (TileKind::FirstLikes, "С САМОГО НАЧАЛА", "Первые лайки"),
    ];
    let tiles: Vec<MixCard> = tile_kinds
        .iter()
        .enumerate()
        .map(|(i, &(kind, kicker, title))| MixCard {
            id: MixId::Tile(kind),
            title: title.into(),
            mix_title: None,
            kicker: kicker.into(),
            subtitle: format!("{} треков · лучшее", 20 + i * 4),
            covers: (0..4).map(|k| synth_cover(&mut rng, 100 + i * 4 + k)).collect(),
        })
        .collect();

    let hero = Some(MixCard {
        id: MixId::Daily,
        title: "Твой микс".into(),
        mix_title: None,
        kicker: "ДЛЯ ТЕБЯ".into(),
        subtitle: "30 треков · обновлён сегодня".into(),
        covers: (0..4).map(|k| synth_cover(&mut rng, 200 + k)).collect(),
    });
    let daylist = Some(MixCard {
        id: MixId::Daylist,
        title: "Тягучий вечер субботы".into(),
        mix_title: None,
        kicker: "ДЕЙЛИСТ".into(),
        subtitle: "25 треков".into(),
        covers: (0..4).map(|k| synth_cover(&mut rng, 210 + k)).collect(),
    });

    let from_library: Vec<ShelfAlbum> = releases
        .iter()
        .take(12)
        .enumerate()
        .map(|(i, card)| ShelfAlbum {
            card: card.clone(),
            heard: (i as u32 % 6) + 1,
            total: card.total_tracks.unwrap_or(10),
        })
        .collect();

    // Six populated shelves (12 items each) in the scrollable feed.
    let feed: Vec<HomeShelf> = (0..6)
        .map(|s| {
            let kind = match s % 3 {
                0 => HomeShelfKind::Albums(
                    (0..12).map(|k| releases[(s * 5 + k) % releases.len()].clone()).collect(),
                ),
                1 => HomeShelfKind::Tracks(
                    (0..12).map(|k| tracks[(s * 7 + k) % tracks.len()].clone()).collect(),
                ),
                _ => HomeShelfKind::Artists(
                    (0..12).map(|k| artists[(s * 3 + k) % artists.len()].clone()).collect(),
                ),
            };
            HomeShelf {
                id: format!("bench-shelf-{s}"),
                title: format!("Подборка #{}: Ночные и любимые", s + 1),
                subtitle: Some("12 карточек".into()),
                kind,
            }
        })
        .collect();

    state.library.playlists = playlists;
    state.library.releases = releases.clone();
    state.library.artists = artists;
    state.library.track_count = tracks.len();
    state.library.tracks = tracks.clone();

    state.home = HomeView {
        loading: false,
        greeting_hour: 20,
        history: true,
        library_empty: false,
        shortcuts,
        top_playlists: state.library.playlists.iter().skip(1).cloned().collect(),
        lanes,
        blend_profiles: Vec::new(),
        listen_again: tracks.iter().take(12).cloned().collect(),
        listen_again_playlists: Vec::new(),
        from_library,
        worlds: Vec::new(),
        mix: tracks.iter().take(24).cloned().collect(),
        hero,
        daylist,
        tiles,
        moods: Vec::new(),
        style_mixes: Vec::new(),
        discover: Vec::new(),
        new_releases: Vec::new(),
        continue_listening: Vec::new(),
        artist_mixes: Vec::new(),
        long_unplayed: releases.iter().take(12).cloned().collect(),
        recently_added: releases.iter().take(12).cloned().collect(),
        feed,
        feed_has_more: false,
        feed_loading: false,
    };

    state
}

fn build_library_tracks_state(seed: u64, count: usize) -> ViewState {
    let mut rng = Rng::new(seed ^ (count as u64).wrapping_mul(0x517C_C1B7));
    let (mut state, _) = make_playing_state(&mut rng);

    let artists: Vec<ArtistCard> = (0..256).map(|i| synth_artist(&mut rng, i)).collect();
    let releases: Vec<ReleaseCard> = (0..512)
        .map(|i| synth_release(&mut rng, i, &artists[i % artists.len()]))
        .collect();
    let mut tracks = Vec::with_capacity(count);
    for i in 0..count {
        let a = &artists[i % artists.len()];
        let r = &releases[i % releases.len()];
        tracks.push(synth_track(&mut rng, i, a, r));
    }

    state.library.loaded = true;
    state.library.artists = artists;
    state.library.releases = releases;
    state.library.track_count = count;
    state.library.tracks_offset = 0;
    state.library.tracks = tracks;
    state
}

fn build_library_albums_state(seed: u64, count: usize) -> ViewState {
    let mut rng = Rng::new(seed ^ 0xA1B0_0000);
    let (mut state, _) = make_playing_state(&mut rng);

    let artists: Vec<ArtistCard> = (0..256).map(|i| synth_artist(&mut rng, i)).collect();
    let mut releases = Vec::with_capacity(count);
    for i in 0..count {
        let a = &artists[i % artists.len()];
        releases.push(synth_release(&mut rng, i, a));
    }

    state.library.loaded = true;
    state.library.artists = artists;
    state.library.releases = releases;
    state.library.track_count = count * 10;
    state
}

fn build_syllable_lyrics(track_id: TrackId) -> LyricsView {
    const TEMPLATES: &[&[&str]] = &[
        &["Ноч", "ной ", "го", "род ", "све", "тит ", "сквозь ", "ту", "ман"],
        &["Mid", "night ", "ech", "oes ", "drif", "ting ", "in ", "the ", "rain"],
        &["静", "か", "な ", "夜", "に ", "響", "く ", "メ", "ロ", "ディ"],
        &["И ", "звёз", "ды ", "та", "ют ", "над ", "хо", "лод", "ной ", "ре", "кой"],
        &["Turn ", "up ", "the ", "sig", "nal ", "till ", "the ", "morn", "ing ", "comes"],
        &["(О", "ста", "нем", "ся ", "здесь ", "до ", "рас", "све", "та)"],
    ];

    let mut lines = Vec::with_capacity(60);
    for idx in 0..60usize {
        let start_s = idx as f64 * 3.5;
        let line_dur_s = 3.1;
        let parts = TEMPLATES[idx % TEMPLATES.len()];
        let step = line_dur_s / parts.len() as f64;
        let mut words = Vec::with_capacity(parts.len());
        let mut full = String::new();
        for (w_i, &syll) in parts.iter().enumerate() {
            let ws = start_s + w_i as f64 * step;
            let we = ws + step * 0.92;
            words.push(LyricWord {
                start: Duration::from_secs_f64(ws),
                end: Duration::from_secs_f64(we),
                text: syll.to_owned(),
            });
            full.push_str(syll);
        }
        lines.push(LyricLine {
            start: Duration::from_secs_f64(start_s),
            end: Some(Duration::from_secs_f64(start_s + line_dur_s)),
            text: full,
            words,
            background: idx % 6 == 5,
            duet: idx % 12 == 8,
            translation: None,
            romanization: None,
        });
    }

    LyricsView {
        track: Some(track_id),
        lines,
        plain: None,
        loading: false,
        source: Some(LyricsSource::LyricsPlus),
        picked: false,
        sources: Vec::new(),
        made: false,
        checking: false,
        texts: Vec::new(),
        home: nikgob_view::LyricsHome::Library,
        craft: nikgob_view::LyricsCraft::Off,
        savable: false,
        shows: vec![LyricsSync::Syllable, LyricsSync::Line, LyricsSync::Plain],
        stream: false,
        caption_langs: Vec::new(),
        caption_lang: None,
    }
}

fn build_lyrics_state(seed: u64, lyrics_style: u8) -> ViewState {
    let mut rng = Rng::new(seed ^ (u64::from(lyrics_style) << 24) ^ 0x1A2B);
    let (mut state, current) = make_playing_state(&mut rng);
    state.prefs.np_slot = NpSlot::Lyrics;
    state.prefs.lyrics_style = lyrics_style;
    state.prefs.lyrics_unit = nikgob_view::LYRICS_BY_SYLLABLES;
    state.prefs.lyrics_soft_edges = true;
    state.prefs.lyrics_glow = true;
    state.prefs.lyrics_cascade = true;
    state.prefs.lyrics_wave_jump = 1.0;
    state.prefs.ring = true;
    state.prefs.ambient = Ambient::Glow;
    state.prefs.bg_shapes = BgShapes::Float;
    state.prefs.cover_shape = CoverShape::Cookie9;
    state.prefs.cover_spin = true;
    state.prefs.cover_pulse = true;
    state.lyrics = build_syllable_lyrics(current.id);
    state
}

fn build_karaoke_state(seed: u64) -> ViewState {
    let mut state = build_lyrics_state(seed ^ 0xCAFE, 0);
    state.karaoke = KaraokeView {
        active: true,
        vocal_level: 0.25,
        solo_vocal: false,
        scope: KaraokeScope::Session,
        phase: KaraokePhase::Ready {
            model: StemModelUsed::RoFormer,
            fallback: None,
        },
        next: KaraokeNext::Ready,
        streaming_progress: None,
        saved: false,
        loaded_model: Some(LoadedStemModel {
            model: StemModelUsed::RoFormer,
            on_gpu: true,
        }),
        cache_entries: 4,
        cache_bytes: 128 * 1024 * 1024,
        saved_entries: 1,
        saved_bytes: 32 * 1024 * 1024,
        available: true,
    };
    state
}

fn build_shape_morphing_state(seed: u64) -> ViewState {
    let mut rng = Rng::new(seed ^ 0x5A9E);
    let (mut state, _) = make_playing_state(&mut rng);
    state.prefs.np_slot = NpSlot::None;
    state.prefs.cover_shape = CoverShape::Cookie9;
    state.prefs.cover_pause_morph = true;
    state.prefs.cover_spin = true;
    state.prefs.cover_pulse = true;
    state.prefs.ring = true;
    state.prefs.ambient = Ambient::Glow;
    state.prefs.bg_shapes = BgShapes::Float;
    state
}

/// Shared base font setup built once and cloned into each scenario context.
fn base_fonts() -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    nikgob_md3e::typography::install_fonts(&mut fonts);
    fastframe_text::detect().apply_to(&mut fonts);
    fonts
}

fn new_context(fonts: &FontDefinitions) -> Context {
    let ctx = Context::default();
    ctx.set_fonts(fonts.clone());
    nikgob_md3e::icons::install(&ctx);
    Theme::new(ColorScheme::baseline(true), true).install(&ctx);
    ctx
}

fn make_raw_input(cfg: &Config, time: f64, events: Vec<Event>) -> RawInput {
    let mut raw = RawInput {
        screen_rect: Some(Rect::from_min_size(
            Pos2::ZERO,
            vec2(cfg.viewport[0], cfg.viewport[1]),
        )),
        max_texture_side: Some(MAX_TEXTURE_SIDE),
        time: Some(time),
        predicted_dt: DT as f32,
        events,
        focused: true,
        ..Default::default()
    };
    if let Some(vp) = raw.viewports.get_mut(&ViewportId::ROOT) {
        vp.native_pixels_per_point = Some(cfg.pixels_per_point);
    }
    raw
}

fn step_frame(
    ctx: &Context,
    ui_state: &mut Md3eUi,
    view_state: &ViewState,
    cmds: &mut Vec<Command>,
    raw: RawInput,
) -> UiFrame {
    cmds.clear();
    let alloc_before = Snapshot::now();
    let t0 = Instant::now();
    let mut full_output = ctx.run_ui(raw, |ui| {
        ui_state.frame(ui, view_state, cmds);
    });
    let t1 = Instant::now();
    let shapes = full_output.shapes.len();
    let texture_uploads = full_output.textures_delta.set.len();
    let primitives = ctx.tessellate(full_output.shapes, full_output.pixels_per_point);
    let t2 = Instant::now();
    let alloc_after = Snapshot::now();
    full_output.textures_delta.clear();

    let mut vertices = 0usize;
    let mut triangles = 0usize;
    for cp in &primitives {
        if let egui::epaint::Primitive::Mesh(mesh) = &cp.primitive {
            vertices += mesh.vertices.len();
            triangles += mesh.indices.len() / 3;
        }
    }
    let used = alloc_before.until(alloc_after);
    UiFrame {
        ui_ms: t1.duration_since(t0).as_secs_f64() * 1e3,
        tessellate_ms: t2.duration_since(t1).as_secs_f64() * 1e3,
        shapes,
        primitives: primitives.len(),
        vertices,
        triangles,
        allocs: used.allocs,
        alloc_bytes: used.bytes,
        texture_uploads,
    }
}

struct ScenarioEnv {
    ctx: Context,
    ui: Md3eUi,
    state: ViewState,
    cmds: Vec<Command>,
}

/// Runs a UI scenario once cleanly (zero prof overhead) and optionally runs a
/// second attribution pass when `cfg.prof_scopes` is enabled.
fn run_scenario<S>(
    name: &str,
    cfg: &Config,
    fonts: &FontDefinitions,
    mut build: impl FnMut(&Context, &mut Md3eUi, &mut Vec<Command>) -> (ViewState, S),
    mut on_frame: impl FnMut(&mut ScenarioEnv, &mut S, usize, bool) -> Vec<Event>,
) -> UiScenarioResult {
    let total_frames = cfg.warmup + cfg.frames;

    // Measured pass (no prof scope overhead).
    let (frames, font_atlas_px) = {
        let ctx = new_context(fonts);
        let mut ui = Md3eUi::new();
        let mut cmds = Vec::new();
        let (state, mut extra) = build(&ctx, &mut ui, &mut cmds);
        let mut env = ScenarioEnv { ctx, ui, state, cmds };
        let mut measured = Vec::with_capacity(cfg.frames);

        for i in 0..total_frames {
            let is_measured = i >= cfg.warmup;
            let events = on_frame(&mut env, &mut extra, i, is_measured);
            let time = (i + 1) as f64 * DT;
            let raw = make_raw_input(cfg, time, events);
            let frame = step_frame(&env.ctx, &mut env.ui, &env.state, &mut env.cmds, raw);
            if is_measured {
                measured.push(frame);
            }
        }
        let atlas = env.ctx.fonts(|f| f.font_image_size());
        (measured, atlas)
    };

    let mut result = UiScenarioResult::from_frames(name, cfg.warmup, &frames, font_atlas_px);

    // Optional attribution pass with `nikgob_md3e::prof::guard()`.
    if cfg.prof_scopes && cfg.frames > 0 {
        let _prof = nikgob_md3e::prof::guard();
        let ctx = new_context(fonts);
        let mut ui = Md3eUi::new();
        let mut cmds = Vec::new();
        let (state, mut extra) = build(&ctx, &mut ui, &mut cmds);
        let mut env = ScenarioEnv { ctx, ui, state, cmds };
        let mut totals: HashMap<&'static str, f64> = HashMap::new();

        for i in 0..total_frames {
            let is_measured = i >= cfg.warmup;
            let events = on_frame(&mut env, &mut extra, i, is_measured);
            let time = (i + 1) as f64 * DT;
            let raw = make_raw_input(cfg, time, events);
            let _ = step_frame(&env.ctx, &mut env.ui, &env.state, &mut env.cmds, raw);
            let spent = nikgob_md3e::prof::take();
            if is_measured {
                for (scope, ms) in spent {
                    *totals.entry(scope).or_insert(0.0) += f64::from(ms);
                }
            }
        }
        let denom = cfg.frames as f64;
        let mut ranked: Vec<(String, f64)> = totals
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v / denom))
            .collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
        ranked.truncate(TOP_PROF_SCOPES);
        result.top_prof_scopes_ms = ranked;
    }

    result
}

fn wheel_event(delta_y: f32) -> Event {
    Event::MouseWheel {
        unit: MouseWheelUnit::Point,
        delta: vec2(0.0, delta_y),
        phase: TouchPhase::Move,
        modifiers: Modifiers::NONE,
    }
}

pub fn run(cfg: &Config) -> Vec<UiScenarioResult> {
    let mut results = Vec::new();
    let fonts = base_fonts();
    let [vp_w, vp_h] = cfg.viewport;

    // 1. ui_home_scroll_hover
    let name = "ui_home_scroll_hover";
    if cfg.wants(name) {
        let template = build_home_state(cfg.seed);
        results.push(run_scenario(
            name,
            cfg,
            &fonts,
            |_ctx, ui, _cmds| {
                ui.bench_configure(true);
                (template.clone(), 42.0_f64)
            },
            |env, pos_s, i, _measured| {
                *pos_s += DT;
                env.state.player.position = Duration::from_secs_f64(*pos_s);
                env.state.player.at = Instant::now();
                let phase = i as f32 * 0.08;
                let x = (vp_w * 0.22) + (vp_w * 0.65) * (0.5 + 0.5 * phase.sin());
                let y = (vp_h * 0.22) + (vp_h * 0.56) * (0.5 + 0.5 * (phase * 0.7).cos());
                let dy = if (i / 120).is_multiple_of(2) { -24.0 } else { 24.0 };
                vec![Event::PointerMoved(pos2(x, y)), wheel_event(dy)]
            },
        ));
    }

    // 2. ui_library_10k_scroll
    let name = "ui_library_10k_scroll";
    if cfg.wants(name) {
        let template = build_library_tracks_state(cfg.seed, 10_000);
        results.push(run_scenario(
            name,
            cfg,
            &fonts,
            |ctx, ui, cmds| {
                ui.bench_configure(false);
                ui.navigate(ctx, Route::Library(LibraryTab::Tracks), cmds);
                ui.bench_set_library_tab(LibraryTab::Tracks);
                (template.clone(), ())
            },
            |_env, (), i, _measured| {
                let dy = if (i / 60).is_multiple_of(2) { -180.0 } else { 180.0 };
                vec![
                    Event::PointerMoved(pos2(vp_w * 0.5, vp_h * 0.5)),
                    wheel_event(dy),
                ]
            },
        ));
    }

    // 3. ui_library_50k_scroll
    let name = "ui_library_50k_scroll";
    if cfg.wants(name) {
        let template = build_library_tracks_state(cfg.seed, 50_000);
        results.push(run_scenario(
            name,
            cfg,
            &fonts,
            |ctx, ui, cmds| {
                ui.bench_configure(false);
                ui.navigate(ctx, Route::Library(LibraryTab::Tracks), cmds);
                ui.bench_set_library_tab(LibraryTab::Tracks);
                (template.clone(), ())
            },
            |_env, (), i, _measured| {
                let dy = if (i / 60).is_multiple_of(2) { -180.0 } else { 180.0 };
                vec![
                    Event::PointerMoved(pos2(vp_w * 0.5, vp_h * 0.5)),
                    wheel_event(dy),
                ]
            },
        ));
    }

    // 4. ui_library_2k_albums_scroll
    let name = "ui_library_2k_albums_scroll";
    if cfg.wants(name) {
        let template = build_library_albums_state(cfg.seed, 2_000);
        results.push(run_scenario(
            name,
            cfg,
            &fonts,
            |ctx, ui, cmds| {
                ui.bench_configure(false);
                ui.navigate(ctx, Route::Library(LibraryTab::Albums), cmds);
                ui.bench_set_library_tab(LibraryTab::Albums);
                (template.clone(), ())
            },
            |_env, (), i, _measured| {
                let dy = if (i / 60).is_multiple_of(2) { -180.0 } else { 180.0 };
                vec![
                    Event::PointerMoved(pos2(vp_w * 0.5, vp_h * 0.5)),
                    wheel_event(dy),
                ]
            },
        ));
    }

    // 5. ui_lyrics_active_karaoke
    let name = "ui_lyrics_active_karaoke";
    if cfg.wants(name) {
        let template = build_lyrics_state(cfg.seed, 0);
        results.push(run_scenario(
            name,
            cfg,
            &fonts,
            |ctx, ui, _cmds| {
                ui.bench_configure(true);
                ui.bench_set_np_slot(ctx, NpSlot::Lyrics, true);
                (template.clone(), 42.0_f64)
            },
            |env, pos_s, _i, _measured| {
                *pos_s += DT;
                env.state.player.position = Duration::from_secs_f64(*pos_s);
                env.state.player.at = Instant::now();
                Vec::new()
            },
        ));
    }

    // 6. ui_lyrics_active_wave
    let name = "ui_lyrics_active_wave";
    if cfg.wants(name) {
        let template = build_lyrics_state(cfg.seed, 2);
        results.push(run_scenario(
            name,
            cfg,
            &fonts,
            |ctx, ui, _cmds| {
                ui.bench_configure(true);
                ui.bench_set_np_slot(ctx, NpSlot::Lyrics, true);
                (template.clone(), 42.0_f64)
            },
            |env, pos_s, _i, _measured| {
                *pos_s += DT;
                env.state.player.position = Duration::from_secs_f64(*pos_s);
                env.state.player.at = Instant::now();
                Vec::new()
            },
        ));
    }

    // 7. ui_karaoke_popover
    let name = "ui_karaoke_popover";
    if cfg.wants(name) {
        let template = build_karaoke_state(cfg.seed);
        // Compute card geometry matching `karaoke_ui::overlays` so pointer
        // drags hit the vocal slider cleanly across 0% -> 20% -> 50% -> 100%.
        let anchor = Rect::from_min_size(pos2(vp_w * 0.5 - 40.0, vp_h - 60.0), vec2(80.0, 32.0));
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(vp_w, vp_h)).shrink(8.0);
        let card_w = screen.width().clamp(240.0, 348.0);
        let card_h = 268.0_f32.min(screen.height().max(120.0));
        let card_x = (anchor.center().x - card_w * 0.5)
            .clamp(screen.left(), (screen.right() - card_w).max(screen.left()));
        let above = anchor.top() - 8.0 - card_h;
        let card_y = if above >= screen.top() {
            above
        } else {
            anchor.bottom() + 8.0
        }
        .clamp(screen.top(), (screen.bottom() - card_h).max(screen.top()));
        let body_w = card_w - 32.0;
        let gap = if body_w < 248.0 { 4.0 } else { 10.0 };
        let slider_w = (body_w - 60.0 - 38.0 - gap * 3.0).max(64.0);
        let slider_x0 = card_x + 16.0 + 30.0 + gap + 2.0;
        let slider_x1 = slider_x0 + (slider_w - 4.0).max(1.0);
        let slider_y = card_y + 14.0 + 32.0 + 10.0 + 19.0;

        results.push(run_scenario(
            name,
            cfg,
            &fonts,
            |ctx, ui, _cmds| {
                ui.bench_configure(true);
                ui.bench_set_np_slot(ctx, NpSlot::Lyrics, true);
                ui.bench_open_karaoke_popover(ctx, anchor);
                (template.clone(), 42.0_f64)
            },
            |env, pos_s, i, _measured| {
                // Feed back slider changes emitted on the previous frame.
                for cmd in &env.cmds {
                    if let Command::KaraokeSetVocal(v) = *cmd {
                        env.state.karaoke.vocal_level = v;
                    }
                }
                *pos_s += DT;
                env.state.player.position = Duration::from_secs_f64(*pos_s);
                env.state.player.at = Instant::now();
                if i == 0 {
                    // Let the popover lay out on its opening frame.
                    return vec![Event::PointerMoved(pos2(slider_x0, slider_y))];
                }
                // Triangle wave across 0% -> 20% -> 50% -> 100% -> 0%.
                let cycle = (i.saturating_sub(1) % 120) as f32 / 60.0;
                let u = if cycle <= 1.0 { cycle } else { 2.0 - cycle };
                let x = slider_x0 + (slider_x1 - slider_x0) * u;
                let pos = pos2(x, slider_y);
                if i == 1 {
                    vec![
                        Event::PointerMoved(pos),
                        Event::PointerButton {
                            pos,
                            button: PointerButton::Primary,
                            pressed: true,
                            modifiers: Modifiers::NONE,
                        },
                    ]
                } else {
                    vec![Event::PointerMoved(pos)]
                }
            },
        ));
    }

    // 8. ui_np_spring_open_close
    let name = "ui_np_spring_open_close";
    if cfg.wants(name) {
        let template = build_home_state(cfg.seed);
        let warmup = cfg.warmup;
        results.push(run_scenario(
            name,
            cfg,
            &fonts,
            |_ctx, ui, _cmds| {
                ui.bench_configure(true);
                (template.clone(), 42.0_f64)
            },
            |env, pos_s, i, measured| {
                *pos_s += DT;
                env.state.player.position = Duration::from_secs_f64(*pos_s);
                env.state.player.at = Instant::now();
                if measured {
                    let m = i - warmup;
                    if m.is_multiple_of(60) {
                        let open = (m / 60).is_multiple_of(2);
                        env.ui.set_now_playing(&env.ctx, open);
                    }
                }
                Vec::new()
            },
        ));
    }

    // 9. ui_shape_morphing
    let name = "ui_shape_morphing";
    if cfg.wants(name) {
        let template = build_shape_morphing_state(cfg.seed);
        results.push(run_scenario(
            name,
            cfg,
            &fonts,
            |ctx, ui, _cmds| {
                ui.bench_configure(true);
                ui.bench_set_np_slot(ctx, NpSlot::None, true);
                (template.clone(), (42.0_f64, usize::MAX))
            },
            |env, (pos_s, last_stage), i, _measured| {
                *pos_s += DT;
                env.state.player.position = Duration::from_secs_f64(*pos_s);
                env.state.player.at = Instant::now();
                let stage = (i / 45) % 5;
                if stage != *last_stage {
                    *last_stage = stage;
                    match stage {
                        0 => {
                            env.state.player.status = Status::Playing;
                            env.state.prefs.cover_shape = CoverShape::Cookie9;
                        }
                        1 => {
                            env.state.player.status = Status::Playing;
                            env.state.prefs.cover_shape = CoverShape::Sunny;
                        }
                        2 => {
                            env.state.player.status = Status::Playing;
                            env.state.prefs.cover_shape = CoverShape::Clover8;
                        }
                        3 => {
                            env.state.player.status = Status::Playing;
                            env.state.prefs.cover_shape = CoverShape::SoftBurst;
                        }
                        _ => {
                            // Pause with cover_pause_morph=true morphs into CoverSquare.
                            env.state.player.status = Status::Paused;
                            env.state.prefs.cover_shape = CoverShape::SoftBurst;
                        }
                    }
                    env.ui.bench_trigger_shape_morph(&env.ctx);
                }
                Vec::new()
            },
        ));
    }

    results
}
