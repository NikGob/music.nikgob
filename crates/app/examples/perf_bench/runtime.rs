//! Suite 3: `RwLock<ViewState>` write-lock hold duration and concurrent 120 Hz
//! UI-thread read-lock wait under realistic library sizes and headless `Runtime`.

use std::hint::black_box;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use nikgob_core::model::{
    Artist, ArtistCredit, ArtistId, Codec, LikeTarget, PlaylistId, Release, ReleaseId, ReleaseType, Source,
    SourceKind, Track, TrackId, Uuid,
};
use nikgob_library::{Library, Sort, TrackFilter, TrackSortKey};
use nikgob_runtime::{NullPlayback, Runtime, RuntimeConfig, RuntimeOptions, StreamSchedule, bench_hooks};
use nikgob_view as v;
use parking_lot::RwLock;

use crate::alloc::Snapshot;
use crate::stats::{Config, DistStats, MicroBenchResult, Unit, from_samples, micro};

const SUITE: &str = "runtime";

/// Tiny deterministic PRNG (SplitMix64) so fixtures are repeatable without extra deps.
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

    fn uuid(&mut self) -> Uuid {
        let hi = self.next_u64() as u128;
        let lo = self.next_u64() as u128;
        Uuid::from_u128((hi << 64) | lo)
    }
}

const ARTISTS_RU_EN: [&str; 12] = [
    "Кино",
    "Мумий Тролль",
    "Земфира",
    "Сплин",
    "Молчат Дома",
    "Серега Пират",
    "Radiohead",
    "Daft Punk",
    "Kevin Penkin",
    "ZUTOMAYO",
    "Massive Attack",
    "Boards of Canada",
];

const TITLES_RU_EN: [&str; 12] = [
    "Группа крови",
    "Владивосток 2000",
    "Искала",
    "Выхода нет",
    "Судно",
    "Ночной город",
    "Paranoid Android",
    "Digital Love",
    "Underground River",
    "Byoushin wo Kamu",
    "Teardrop",
    "Roygbiv",
];

const LYRIC_LINES_SAMPLE: [&str; 8] = [
    "Теплое место, но улицы ждут отпечатков наших ног",
    "Звездная пыль на сапогах мягкое кресло клетчатый плед",
    "No alarms and no surprises please silent night",
    "Сквозь ночной эфир плывут огни далеких станций",
    "Underneath the silver static we keep moving slow",
    "Холодный ветер шепчет имена забытых песен",
    "Echoes fold across the glass before the morning breaks",
    "Свет фонарей рисует путь домой через кварталы",
];

pub fn run(cfg: &Config) -> Vec<MicroBenchResult> {
    let mut out = Vec::new();

    if cfg.wants("rt_publish_transport_clock") {
        out.push(bench_transport_clock());
    }

    let swap_10k_in = cfg.wants("rt_publish_library_swap_10k_drop_in_lock");
    let swap_10k_out = cfg.wants("rt_publish_library_swap_10k_replace_outside");
    if swap_10k_in {
        out.push(bench_library_swap(cfg.seed, 10_000, 2_000, 1_000, 30, 3, 25, false));
    }
    if swap_10k_out {
        out.push(bench_library_swap(cfg.seed ^ 0x10_0001, 10_000, 2_000, 1_000, 30, 3, 25, true));
    }

    let swap_50k_in = cfg.wants("rt_publish_library_swap_50k_drop_in_lock");
    let swap_50k_out = cfg.wants("rt_publish_library_swap_50k_replace_outside");
    if swap_50k_in {
        out.push(bench_library_swap(cfg.seed ^ 0x50_0000, 50_000, 2_000, 1_000, 30, 2, 12, false));
    }
    if swap_50k_out {
        out.push(bench_library_swap(cfg.seed ^ 0x50_0001, 50_000, 2_000, 1_000, 30, 2, 12, true));
    }

    if cfg.wants("rt_publish_home_view") {
        out.push(bench_home_view(cfg.seed, false));
    }
    if cfg.wants("rt_publish_home_view_replace_outside") {
        out.push(bench_home_view(cfg.seed ^ 0x40_0001, true));
    }

    if cfg.wants("rt_publish_lyrics_view") {
        out.push(bench_lyrics_view(cfg.seed));
    }

    if cfg.wants("rt_publish_queue_5k") {
        out.push(bench_queue_5k(cfg.seed));
    }

    let want_reader = cfg.wants("rt_concurrent_ui_read_wait_120hz");
    let want_worker = cfg.wants("rt_concurrent_worker_publish_hold_120hz");
    if want_reader || want_worker {
        let (reader, worker) = bench_concurrent_120hz(cfg);
        if want_reader {
            out.push(reader);
        }
        if want_worker {
            out.push(worker);
        }
    }

    out
}

// ---------------------------------------------------------------------------
// Synthetic view-model builders
// ---------------------------------------------------------------------------

fn make_cover(seed: u32, idx: usize) -> v::Cover {
    v::Cover {
        path: PathBuf::from(format!("covers/rel_{idx:05}.jpg")),
        seed: Some(0xFF00_0000 | (seed & 0x00FF_FFFF)),
        ambient: Some(PathBuf::from(format!("covers/amb_{idx:05}.jpg"))),
    }
}

fn make_track_row(rng: &mut Rng, idx: usize, release_id: ReleaseId, artist_id: ArtistId) -> v::TrackRow {
    let artist = format!("{} #{}", ARTISTS_RU_EN[idx % ARTISTS_RU_EN.len()], idx % 500);
    let title = format!("{} ({idx})", TITLES_RU_EN[(idx * 7) % TITLES_RU_EN.len()]);
    let album = format!("Альбом / Album {}", idx / 10);
    v::TrackRow {
        id: TrackId::from_uuid(rng.uuid()),
        title,
        artists: v::ArtistLinks::single(artist.as_str(), Some(artist_id)),
        artist,
        album: Some(album),
        release_id: Some(release_id),
        disc_no: 1,
        track_no: (idx % 12 + 1) as u32,
        duration: Some(Duration::from_secs(180 + (idx % 140) as u64)),
        quality: Some("FLAC → Opus 160".to_owned()),
        source: Some(SourceKind::LocalFile),
        has_local: true,
        liked: idx.is_multiple_of(5),
        cover: Some(make_cover(rng.next_u64() as u32, idx / 10)),
        clip: false,
        in_library: true,
        temporary: false,
        recording_local: false,
    }
}

fn make_release_card(rng: &mut Rng, idx: usize, artist_id: ArtistId) -> v::ReleaseCard {
    let artist = format!("{} #{}", ARTISTS_RU_EN[idx % ARTISTS_RU_EN.len()], idx % 500);
    v::ReleaseCard {
        id: ReleaseId::from_uuid(rng.uuid()),
        title: format!("Альбом / Album {idx}"),
        artists: v::ArtistLinks::single(artist.as_str(), Some(artist_id)),
        artist,
        year: Some(1985 + (idx % 41) as i32),
        release_type: if idx.is_multiple_of(5) { ReleaseType::Ep } else { ReleaseType::Album },
        cover: Some(make_cover(rng.next_u64() as u32, idx)),
        local_tracks: 10,
        total_tracks: Some(10),
        liked: idx.is_multiple_of(4),
        added_at: 1_700_000_000_000 + (idx as i64) * 60_000,
        better: false,
        mine: None,
        mine_local: 10,
        whole: true,
    }
}

fn make_artist_card(rng: &mut Rng, idx: usize) -> v::ArtistCard {
    let name = format!("{} #{}", ARTISTS_RU_EN[idx % ARTISTS_RU_EN.len()], idx);
    v::ArtistCard {
        id: ArtistId::from_uuid(rng.uuid()),
        name,
        image: Some(make_cover(rng.next_u64() as u32, idx)),
        liked: idx.is_multiple_of(6),
        track_count: (10 + idx % 40) as u32,
        latin: if idx.is_multiple_of(3) { Some(format!("Artist Latin {idx}")) } else { None },
        character: false,
    }
}

fn make_playlist_card(rng: &mut Rng, idx: usize) -> v::PlaylistCard {
    let covers = (0..4).map(|c| make_cover(rng.next_u64() as u32, idx * 4 + c)).collect();
    v::PlaylistCard {
        id: PlaylistId::from_uuid(rng.uuid()),
        name: format!("Плейлист #{idx}"),
        cover: Some(make_cover(rng.next_u64() as u32, idx)),
        covers,
        track_count: (20 + idx * 7) as u32,
        pinned: idx == 0,
        cover_mode: v::PlaylistCoverMode::Smart,
        service: None,
    }
}

struct LibraryPayload {
    tracks: Vec<v::TrackRow>,
    releases: Vec<v::ReleaseCard>,
    artists: Vec<v::ArtistCard>,
    playlists: Vec<v::PlaylistCard>,
    recent: Vec<v::ReleaseCard>,
    often: Vec<v::ReleaseCard>,
}

fn make_library_payload(
    rng: &mut Rng,
    n_tracks: usize,
    n_releases: usize,
    n_artists: usize,
    n_playlists: usize,
) -> LibraryPayload {
    let artists: Vec<v::ArtistCard> = (0..n_artists).map(|i| make_artist_card(rng, i)).collect();
    let releases: Vec<v::ReleaseCard> = (0..n_releases)
        .map(|i| make_release_card(rng, i, artists[i % n_artists].id))
        .collect();
    let tracks: Vec<v::TrackRow> = (0..n_tracks)
        .map(|i| {
            let rel = &releases[i % n_releases];
            let art = artists[i % n_artists].id;
            make_track_row(rng, i, rel.id, art)
        })
        .collect();
    let playlists: Vec<v::PlaylistCard> = (0..n_playlists).map(|i| make_playlist_card(rng, i)).collect();
    let recent = releases.iter().take(12).cloned().collect();
    let often = releases.iter().skip(12).take(12).cloned().collect();
    LibraryPayload { tracks, releases, artists, playlists, recent, often }
}

fn make_mix_card(rng: &mut Rng, id: v::MixId, kicker: &str, title: &str, subtitle: &str, idx: usize) -> v::MixCard {
    v::MixCard {
        id,
        title: title.to_owned(),
        mix_title: None,
        kicker: kicker.to_owned(),
        subtitle: subtitle.to_owned(),
        covers: (0..4).map(|c| make_cover(rng.next_u64() as u32, idx * 4 + c)).collect(),
    }
}

fn make_home_view(rng: &mut Rng) -> v::HomeView {
    let artists: Vec<v::ArtistCard> = (0..24).map(|i| make_artist_card(rng, i)).collect();
    let releases: Vec<v::ReleaseCard> = (0..24)
        .map(|i| make_release_card(rng, i, artists[i % artists.len()].id))
        .collect();
    let playlists: Vec<v::PlaylistCard> = (0..8).map(|i| make_playlist_card(rng, i)).collect();

    let shortcuts: Vec<v::Shortcut> = (0..8)
        .map(|i| match i % 3 {
            0 => v::Shortcut::Release(releases[i].clone()),
            1 => v::Shortcut::Playlist(playlists[i % playlists.len()].clone(), playlists[i % playlists.len()].covers.clone()),
            _ => v::Shortcut::Artist(artists[i].clone()),
        })
        .collect();

    let lanes: Vec<v::LaneCard> = (0..10)
        .map(|i| {
            let tracks = (0..24)
                .map(|t| make_track_row(rng, i * 24 + t, releases[t % releases.len()].id, artists[t % artists.len()].id))
                .collect();
            v::LaneCard {
                key: if i < 4 { v::MixKey::Daily(i as u8) } else { v::MixKey::Profile(i as u32) },
                title: format!("Микс #{i} · Вечерний эфир"),
                mix_title: None,
                short_titles: vec![format!("Микс #{i}")],
                artists: (0..4).map(|a| ARTISTS_RU_EN[(i + a) % ARTISTS_RU_EN.len()].to_owned()).collect(),
                new_artists: vec!["Radiohead".to_owned()],
                covers: (0..4).map(|c| make_cover(rng.next_u64() as u32, i * 4 + c)).collect(),
                new_cover: Some(make_cover(rng.next_u64() as u32, i + 100)),
                tracks,
                new_tracks: Vec::new(),
                blend_base: Some(i as u32),
                queue: Some(format!("Микс #{i}")),
                why: Some("Из того, что ты часто дослушиваешь".to_owned()),
            }
        })
        .collect();

    let listen_again: Vec<v::TrackRow> = (0..20)
        .map(|i| make_track_row(rng, i, releases[i % releases.len()].id, artists[i % artists.len()].id))
        .collect();
    let from_library: Vec<v::ShelfAlbum> = releases
        .iter()
        .take(12)
        .map(|r| v::ShelfAlbum { card: r.clone(), heard: 3, total: 10 })
        .collect();
    let mix: Vec<v::TrackRow> = (0..30)
        .map(|i| make_track_row(rng, 1000 + i, releases[i % releases.len()].id, artists[i % artists.len()].id))
        .collect();
    let hero = Some(make_mix_card(rng, v::MixId::Daily, "МИКС ДНЯ", "Твой микс", "30 треков · обновлён сегодня", 1));
    let daylist = Some(make_mix_card(rng, v::MixId::Daylist, "ДЕЙЛИСТ", "Тягучий вечер", "25 треков", 2));
    let tile_kinds = [
        v::TileKind::OnRepeat,
        v::TileKind::YearAgo,
        v::TileKind::Season,
        v::TileKind::Rediscover,
        v::TileKind::FirstLikes,
        v::TileKind::FreshLikes,
    ];
    let tiles: Vec<v::MixCard> = tile_kinds
        .iter()
        .enumerate()
        .map(|(i, &k)| make_mix_card(rng, v::MixId::Tile(k), "ПОДБОРКА", &format!("Плитка {i}"), "24 трека", 10 + i))
        .collect();
    let moods: Vec<v::MixCard> = v::Mood::ALL
        .iter()
        .enumerate()
        .map(|(i, &m)| make_mix_card(rng, v::MixId::Mood(m), "", m.title_in(v::Locale::Ru), "Настроение", 20 + i))
        .collect();
    let style_mixes: Vec<v::MixCard> = (0..6)
        .map(|i| make_mix_card(rng, v::MixId::Style(i as u8), "", &format!("Стиль #{i}"), "Кино, Сплин и другие", 30 + i))
        .collect();
    let continue_listening: Vec<v::ContinueCard> =
        releases.iter().take(12).cloned().map(v::ContinueCard::Release).collect();
    let feed: Vec<v::HomeShelf> = (0..12)
        .map(|i| {
            let kind = match i % 3 {
                0 => v::HomeShelfKind::Tracks(
                    (0..12)
                        .map(|t| make_track_row(rng, 2000 + i * 12 + t, releases[t % releases.len()].id, artists[t % artists.len()].id))
                        .collect(),
                ),
                1 => v::HomeShelfKind::Albums(releases.iter().take(12).cloned().collect()),
                _ => v::HomeShelfKind::Artists(artists.iter().take(12).cloned().collect()),
            };
            v::HomeShelf {
                id: format!("shelf-{i}"),
                title: format!("Полка #{i}"),
                subtitle: Some("Собрано по твоим прослушиваниям".to_owned()),
                kind,
            }
        })
        .collect();

    v::HomeView {
        loading: false,
        greeting_hour: 19,
        history: true,
        library_empty: false,
        shortcuts,
        top_playlists: playlists.into_iter().take(6).collect(),
        lanes,
        listen_again,
        from_library,
        mix,
        hero,
        daylist,
        tiles,
        moods,
        style_mixes,
        continue_listening,
        artist_mixes: artists.iter().take(12).cloned().collect(),
        long_unplayed: releases.iter().skip(6).take(12).cloned().collect(),
        recently_added: releases.iter().take(12).cloned().collect(),
        feed,
        feed_has_more: true,
        feed_loading: false,
        ..v::HomeView::default()
    }
}

fn make_lyrics_view(rng: &mut Rng) -> v::LyricsView {
    let mut lines = Vec::with_capacity(80);
    let mut plain = String::with_capacity(4096);
    for i in 0..80 {
        let text = LYRIC_LINES_SAMPLE[i % LYRIC_LINES_SAMPLE.len()];
        let line_start = Duration::from_millis((i as u64) * 3_100 + 2_000);
        let parts: Vec<&str> = text.split_inclusive(' ').collect();
        let step_ms = 2_800 / parts.len().max(1) as u64;
        let words: Vec<v::LyricWord> = parts
            .iter()
            .enumerate()
            .map(|(w, &tok)| {
                let s = line_start + Duration::from_millis((w as u64) * step_ms);
                v::LyricWord { start: s, end: s + Duration::from_millis(step_ms.saturating_sub(30)), text: tok.to_owned() }
            })
            .collect();
        plain.push_str(text);
        plain.push('\n');
        lines.push(v::LyricLine {
            start: line_start,
            end: Some(line_start + Duration::from_millis(2_900)),
            text: text.to_owned(),
            words,
            background: i.is_multiple_of(11),
            duet: i.is_multiple_of(13),
            translation: if i.is_multiple_of(2) { Some("Translated lyric line".to_owned()) } else { None },
            romanization: None,
        });
    }
    let sources = vec![
        v::LyricsOption {
            source: v::LyricsSource::LyricsPlus,
            state: v::LyricsAvail::Ready(v::LyricsSync::Word),
            fits: Some(true),
            made: false,
        },
        v::LyricsOption {
            source: v::LyricsSource::Lrclib,
            state: v::LyricsAvail::Ready(v::LyricsSync::Line),
            fits: Some(true),
            made: false,
        },
    ];
    let texts = vec![
        v::LyricsText {
            source: Some(v::LyricsSource::LyricsPlus),
            lines: lines.clone(),
            plain: Some(plain.clone()),
            sync: Some(v::LyricsSync::Word),
            fits: Some(true),
            made: None,
            saved: false,
        },
    ];
    v::LyricsView {
        track: Some(TrackId::from_uuid(rng.uuid())),
        lines,
        plain: Some(plain),
        loading: false,
        source: Some(v::LyricsSource::LyricsPlus),
        picked: false,
        sources,
        made: false,
        checking: false,
        texts,
        home: v::LyricsHome::Library,
        craft: v::LyricsCraft::Ready,
        savable: true,
        shows: vec![v::LyricsSync::Word, v::LyricsSync::Line, v::LyricsSync::Plain],
        stream: false,
        ..v::LyricsView::default()
    }
}

fn make_queue_view(rng: &mut Rng, total_entries: usize) -> v::QueueView {
    let rel_id = ReleaseId::from_uuid(rng.uuid());
    let art_id = ArtistId::from_uuid(rng.uuid());
    let prev_n = 50.min(total_entries / 10);
    let next_n = total_entries.saturating_sub(prev_n + 1);
    let prev: Vec<v::QueueEntry> = (0..prev_n)
        .map(|i| v::QueueEntry {
            entry: i as u64 + 1,
            track: make_track_row(rng, i, rel_id, art_id),
            why: None,
            guest: false,
        })
        .collect();
    let current = Some(make_track_row(rng, prev_n, rel_id, art_id));
    let next: Vec<v::QueueEntry> = (0..next_n)
        .map(|i| v::QueueEntry {
            entry: (prev_n + 2 + i) as u64,
            track: make_track_row(rng, prev_n + 1 + i, rel_id, art_id),
            why: if i.is_multiple_of(8) { Some("Похоже по звучанию".to_owned()) } else { None },
            guest: i.is_multiple_of(16),
        })
        .collect();
    v::QueueView {
        prev,
        current,
        current_entry: Some((prev_n + 1) as u64),
        current_why: None,
        current_guest: false,
        next,
        radio: None,
    }
}

// ---------------------------------------------------------------------------
// Micro-benchmarks (write-lock hold duration)
// ---------------------------------------------------------------------------

fn bench_transport_clock() -> MicroBenchResult {
    let lock = RwLock::new(v::ViewState::default());
    {
        let mut s = lock.write();
        s.player.status = v::Status::Playing;
        s.player.duration = Some(Duration::from_secs(240));
    }
    let mut rev: u64 = 0;
    let mut pos_ms: u64 = 0;
    micro(SUITE, "rt_publish_transport_clock", Unit::Us, 10, 100, 100, || {
        let now = Instant::now();
        pos_ms = (pos_ms + 16) % 240_000;
        rev += 1;
        let mut st = lock.write();
        st.player.position = Duration::from_millis(pos_ms);
        st.player.at = now;
        st.player.rate = 1.0;
        st.revision = rev;
        black_box(st.revision);
    })
    .with_notes("position/at/rate/revision under RwLock::write (10k ops)")
}

#[allow(clippy::too_many_arguments)]
fn bench_library_swap(
    seed: u64,
    n_tracks: usize,
    n_releases: usize,
    n_artists: usize,
    n_playlists: usize,
    warmup: usize,
    iters: usize,
    replace_outside: bool,
) -> MicroBenchResult {
    let mut rng = Rng::new(seed);
    let lock = RwLock::new(v::ViewState::default());
    // Seed initial state so every swap (including warmup) replaces a populated library.
    {
        let init = make_library_payload(&mut rng, n_tracks, n_releases, n_artists, n_playlists);
        let mut st = lock.write();
        st.library.tracks = init.tracks;
        st.library.releases = init.releases;
        st.library.artists = init.artists;
        st.library.playlists = init.playlists;
        st.library.recently_added = init.recent;
        st.library.often_played = init.often;
        st.library.track_count = n_tracks;
        st.library.loaded = true;
    }

    let mut rev: u64 = 1;
    let mut samples = Vec::with_capacity(iters);
    let mut total_allocs = 0u64;
    let mut total_bytes = 0u64;

    for i in 0..(warmup + iters) {
        let payload = make_library_payload(&mut rng, n_tracks, n_releases, n_artists, n_playlists);
        rev += 1;
        let snap0 = Snapshot::now();
        let t0 = Instant::now();
        let dropped_outside = if replace_outside {
            let mut st = lock.write();
            let old = (
                std::mem::replace(&mut st.library.tracks, payload.tracks),
                std::mem::replace(&mut st.library.releases, payload.releases),
                std::mem::replace(&mut st.library.artists, payload.artists),
                std::mem::replace(&mut st.library.playlists, payload.playlists),
                std::mem::replace(&mut st.library.recently_added, payload.recent),
                std::mem::replace(&mut st.library.often_played, payload.often),
            );
            st.library.track_count = n_tracks;
            st.revision = rev;
            black_box(st.revision);
            drop(st);
            Some(old)
        } else {
            let mut st = lock.write();
            st.library.tracks = payload.tracks;
            st.library.releases = payload.releases;
            st.library.artists = payload.artists;
            st.library.playlists = payload.playlists;
            st.library.recently_added = payload.recent;
            st.library.often_played = payload.often;
            st.library.track_count = n_tracks;
            st.revision = rev;
            black_box(st.revision);
            drop(st);
            None
        };
        let hold_us = t0.elapsed().as_secs_f64() * 1e6;
        let used = snap0.until(Snapshot::now());
        drop(dropped_outside);

        if i >= warmup {
            samples.push(hold_us);
            total_allocs += used.allocs;
            total_bytes += used.bytes;
        }
    }

    let k = n_tracks / 1000;
    let name = if replace_outside {
        format!("rt_publish_library_swap_{k}k_replace_outside")
    } else {
        format!("rt_publish_library_swap_{k}k_drop_in_lock")
    };
    let notes = if replace_outside {
        format!("{k}k tracks + {n_releases} albums + {n_artists} artists; mem::replace + drop outside write lock")
    } else {
        format!("{k}k tracks + {n_releases} albums + {n_artists} artists; old Vecs dropped inside write lock")
    };
    from_samples(SUITE, &name, "us/op", &samples, Snapshot { allocs: total_allocs, bytes: total_bytes })
        .with_notes(notes)
}

fn bench_home_view(seed: u64, replace_outside: bool) -> MicroBenchResult {
    let mut rng = Rng::new(seed);
    let lock = RwLock::new(v::ViewState::default());
    lock.write().home = make_home_view(&mut rng);

    let (warmup, iters) = (5usize, 30usize);
    let mut samples = Vec::with_capacity(iters);
    let mut total_allocs = 0u64;
    let mut total_bytes = 0u64;
    let mut rev = 1u64;

    for i in 0..(warmup + iters) {
        let next = make_home_view(&mut rng);
        rev += 1;
        let snap0 = Snapshot::now();
        let t0 = Instant::now();
        let old = if replace_outside {
            let mut st = lock.write();
            let old = std::mem::replace(&mut st.home, next);
            st.revision = rev;
            black_box(st.revision);
            drop(st);
            Some(old)
        } else {
            let mut st = lock.write();
            st.home = next;
            st.revision = rev;
            black_box(st.revision);
            drop(st);
            None
        };
        let hold_us = t0.elapsed().as_secs_f64() * 1e6;
        let used = snap0.until(Snapshot::now());
        drop(old);

        if i >= warmup {
            samples.push(hold_us);
            total_allocs += used.allocs;
            total_bytes += used.bytes;
        }
    }

    let (name, notes) = if replace_outside {
        ("rt_publish_home_view_replace_outside", "12 shelves + 10 lanes + mixes/tiles; mem::replace outside write lock")
    } else {
        ("rt_publish_home_view", "12 shelves + 10 lanes + mixes/tiles; old HomeView dropped inside write lock")
    };
    from_samples(SUITE, name, "us/op", &samples, Snapshot { allocs: total_allocs, bytes: total_bytes })
        .with_notes(notes)
}

fn bench_lyrics_view(seed: u64) -> MicroBenchResult {
    let mut rng = Rng::new(seed);
    let lock = RwLock::new(v::ViewState::default());
    lock.write().lyrics = make_lyrics_view(&mut rng);

    let (warmup, iters) = (5usize, 80usize);
    let mut samples = Vec::with_capacity(iters);
    let mut total_allocs = 0u64;
    let mut total_bytes = 0u64;
    let mut rev = 1u64;

    for i in 0..(warmup + iters) {
        let next = make_lyrics_view(&mut rng);
        rev += 1;
        let snap0 = Snapshot::now();
        let t0 = Instant::now();
        {
            let mut st = lock.write();
            st.lyrics = next;
            st.revision = rev;
            black_box(st.revision);
        }
        let hold_us = t0.elapsed().as_secs_f64() * 1e6;
        let used = snap0.until(Snapshot::now());

        if i >= warmup {
            samples.push(hold_us);
            total_allocs += used.allocs;
            total_bytes += used.bytes;
        }
    }

    from_samples(SUITE, "rt_publish_lyrics_view", "us/op", &samples, Snapshot { allocs: total_allocs, bytes: total_bytes })
        .with_notes("80 word-timed lines + texts; direct replace inside write lock (lyrics.rs pattern)")
}

fn bench_queue_5k(seed: u64) -> MicroBenchResult {
    let mut rng = Rng::new(seed);
    let lock = RwLock::new(v::ViewState::default());
    lock.write().queue = make_queue_view(&mut rng, 5_000);

    let (warmup, iters) = (3usize, 30usize);
    let mut samples = Vec::with_capacity(iters);
    let mut total_allocs = 0u64;
    let mut total_bytes = 0u64;
    let mut rev = 1u64;

    for i in 0..(warmup + iters) {
        let next = make_queue_view(&mut rng, 5_000);
        rev += 1;
        let snap0 = Snapshot::now();
        let t0 = Instant::now();
        {
            let mut st = lock.write();
            st.queue.next = next.next;
            st.queue.prev = next.prev;
            st.queue.current = next.current;
            st.queue.current_entry = next.current_entry;
            st.queue.current_why = next.current_why;
            st.queue.current_guest = next.current_guest;
            st.queue.radio = next.radio;
            st.revision = rev;
            black_box(st.revision);
        }
        let hold_us = t0.elapsed().as_secs_f64() * 1e6;
        let used = snap0.until(Snapshot::now());

        if i >= warmup {
            samples.push(hold_us);
            total_allocs += used.allocs;
            total_bytes += used.bytes;
        }
    }

    from_samples(SUITE, "rt_publish_queue_5k", "us/op", &samples, Snapshot { allocs: total_allocs, bytes: total_bytes })
        .with_notes("5k queue entries; direct assign inside write lock (playback_publish.rs pattern)")
}

// ---------------------------------------------------------------------------
// Headless Runtime + simulated 120 Hz UI thread (concurrent lock contention)
// ---------------------------------------------------------------------------

fn refuse_live_appdata_db(path: &Path) {
    let canon = path.canonicalize().unwrap_or_else(|e| {
        panic!("perf_bench: cannot access --db {}: {e}", path.display());
    });
    let mut live_dirs = Vec::new();
    if let Some(d) = std::env::var_os("APPDATA") {
        live_dirs.push(PathBuf::from(d).join("nikgob"));
    }
    if let Some(d) = std::env::var_os("XDG_DATA_HOME") {
        live_dirs.push(PathBuf::from(d).join("nikgob"));
    }
    if let Some(d) = std::env::var_os("HOME") {
        live_dirs.push(PathBuf::from(d).join(".local").join("share").join("nikgob"));
    }
    for dir in live_dirs {
        if let Ok(live) = dir.canonicalize() {
            assert!(
                !canon.starts_with(&live),
                "perf_bench: {} is inside the live app data dir ({}) — pass a separate copy",
                canon.display(),
                live.display()
            );
        }
    }
}

#[allow(clippy::permissions_set_readonly_false)]
fn make_writable(path: &Path) {
    if let Ok(meta) = std::fs::metadata(path) {
        let mut perms = meta.permissions();
        if perms.readonly() {
            perms.set_readonly(false);
            let _ = std::fs::set_permissions(path, perms);
        }
    }
}

fn copy_db_to_temp(src: &Path, dir: &Path) -> PathBuf {
    refuse_live_appdata_db(src);
    let dst = dir.join("library.sqlite");
    std::fs::copy(src, &dst).unwrap_or_else(|e| {
        panic!("perf_bench: failed to copy --db {} -> {}: {e}", src.display(), dst.display());
    });
    make_writable(&dst);
    // Also copy WAL/SHM sidecars if present so the temp copy sees uncommitted WAL pages.
    for suffix in ["-wal", "-shm"] {
        let mut s = src.as_os_str().to_os_string();
        s.push(suffix);
        let sidecar = PathBuf::from(s);
        if sidecar.is_file() {
            let mut d = dst.as_os_str().to_os_string();
            d.push(suffix);
            let dst_side = PathBuf::from(d);
            let _ = std::fs::copy(&sidecar, &dst_side);
            make_writable(&dst_side);
        }
    }
    dst
}

fn seed_runtime_db(lib: &Library, seed: u64, n_tracks: usize) {
    let mut rng = Rng::new(seed);
    let n_artists = 200usize;
    let n_releases = 1_000usize;
    let base_ts = 1_700_000_000_000i64;

    let mut artists = Vec::with_capacity(n_artists);
    for a in 0..n_artists {
        let name = format!("{} #{a}", ARTISTS_RU_EN[a % ARTISTS_RU_EN.len()]);
        let mut artist = Artist::new(name);
        artist.id = ArtistId::from_uuid(rng.uuid());
        artist.added_at = base_ts + (a as i64) * 1_000;
        artists.push(artist);
    }

    let mut releases = Vec::with_capacity(n_releases);
    for r in 0..n_releases {
        let artist = &artists[r % n_artists];
        let credit = ArtistCredit::single(artist.name.as_str(), Some(artist.id));
        let mut rel = Release::new(format!("Альбом / Album {r}"), credit);
        rel.id = ReleaseId::from_uuid(rng.uuid());
        rel.year = Some(1990 + (r % 36) as i32);
        rel.release_type = if r.is_multiple_of(5) { ReleaseType::Ep } else { ReleaseType::Album };
        rel.total_tracks = Some((n_tracks / n_releases).max(1) as u32);
        rel.added_at = base_ts + (r as i64) * 10_000;
        releases.push(rel);
    }

    let mut tracks = Vec::with_capacity(n_tracks);
    let mut sources = Vec::with_capacity(n_tracks);
    let mut likes = Vec::with_capacity(64);
    for t in 0..n_tracks {
        let rel = &releases[t % n_releases];
        let artist = &artists[t % n_artists];
        let credit = ArtistCredit::single(artist.name.as_str(), Some(artist.id));
        let title = format!("{} ({t})", TITLES_RU_EN[(t * 5) % TITLES_RU_EN.len()]);
        let mut track = Track::new(title, credit);
        track.id = TrackId::from_uuid(rng.uuid());
        track.release_id = Some(rel.id);
        track.disc_no = 1;
        track.track_no = (t / n_releases + 1) as u32;
        track.duration_ms = Some(195_000 + ((t % 120) as u32) * 1_000);
        track.added_at = base_ts + (t as i64) * 100;

        let mut src = Source::new(
            track.id,
            SourceKind::LocalFile,
            format!("music/artist_{:03}/album_{:04}/track_{:05}.flac", t % n_artists, t % n_releases, t),
            Codec::Flac,
        );
        src.id = nikgob_core::model::SourceId::from_uuid(rng.uuid());
        src.sample_rate = Some(44_100);
        src.bit_depth = Some(16);
        src.size_bytes = Some(28_000_000);
        src.added_at = track.added_at;

        if likes.len() < 64 {
            likes.push((LikeTarget::Track(track.id), base_ts + 1_000_000 + (t as i64) * 100));
        }
        tracks.push(track);
        sources.push(src);
    }

    lib.bench_seed_catalog(&artists, &releases, &tracks, &sources, &[], &[], &likes, &[])
        .expect("bench_seed_catalog for runtime bench");
}

fn bench_concurrent_120hz(cfg: &Config) -> (MicroBenchResult, MicroBenchResult) {
    let dir = tempfile::tempdir().expect("tempdir for runtime bench");
    let music_dir = dir.path().join("music");
    let _ = std::fs::create_dir_all(&music_dir);

    let (lib, db_label) = match &cfg.db {
        Some(src) => {
            let dst = copy_db_to_temp(src, dir.path());
            let lib = Library::open(&dst).expect("open copied --db");
            (lib, "copied --db".to_owned())
        }
        None => {
            let db_path = dir.path().join("library.sqlite");
            let lib = Library::open(&db_path).expect("open temp library.sqlite");
            let n_tracks = 10_000usize;
            seed_runtime_db(&lib, cfg.seed ^ 0xC0DE_1200, n_tracks);
            (lib, format!("{n_tracks}-track synthetic WAL DB"))
        }
    };

    let sample_tracks: Vec<TrackId> = lib
        .tracks_filtered(0, 32, Sort::asc(TrackSortKey::Artist), TrackFilter::All)
        .unwrap_or_default()
        .into_iter()
        .map(|r| r.id)
        .collect();

    let prefs = v::Prefs {
        offline_mode: true,
        library_dir: music_dir.clone(),
        ..v::Prefs::default()
    };

    let wakes = Arc::new(AtomicU64::new(0));
    let wakes_cb = Arc::clone(&wakes);

    let rt = Runtime::start_with(
        RuntimeConfig {
            library: lib,
            library_dir: music_dir,
            prefs,
            prefs_path: None,
            settings_path: None,
            import: None,
            streams: Vec::new(),
        },
        Box::new(NullPlayback),
        Arc::new(move || {
            wakes_cb.fetch_add(1, Ordering::Relaxed);
        }),
        StreamSchedule::default(),
        RuntimeOptions {
            background_compute: false,
            userdata_export: false,
            initial_network_offline: true,
            initial_network_metered: false,
            autostart: false,
            stream_only_downloads: false,
            log_dir: None,
            data_dir: Some(dir.path().join("data")),
            cache_dir: Some(dir.path().join("cache")),
            ..RuntimeOptions::default()
        },
    );

    // Wait for initial LoadLibrary with a bounded deadline (never holding rt.state() across sleep).
    let init_deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < init_deadline {
        let loaded = { rt.state().library.loaded };
        if loaded {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }

    const FRAMES: usize = 240; // ~2.0 s at 120 Hz
    const READS_PER_FRAME: usize = 6;
    const FRAME_NS: u64 = 8_333_333; // 1 / 120 s
    let queries = ["группа", "radio", "album", "ночной", ""];
    let sorts = [v::ReleaseSort::Artist, v::ReleaseSort::Title, v::ReleaseSort::Year, v::ReleaseSort::Added];

    let mut read_waits_us = Vec::with_capacity(FRAMES * READS_PER_FRAME);
    let mut cmds_sent = 0usize;
    let mut like_on = true;

    bench_hooks::start_publish_recording();
    let run_start = Instant::now();
    let hard_deadline = run_start + Duration::from_secs(10);
    let alloc_before = Snapshot::now();

    for frame in 0..FRAMES {
        if Instant::now() >= hard_deadline {
            break;
        }

        // Fire realistic runtime commands (strictly with no rt.state() read guard held).
        if frame.is_multiple_of(24) {
            rt.send(v::Command::LoadLibrary);
            cmds_sent += 1;
        }
        if frame % 12 == 3 {
            let q = queries[(frame / 12) % queries.len()].to_owned();
            rt.send(v::Command::FilterTracks(q));
            cmds_sent += 1;
        }
        if frame % 16 == 6 {
            let sort = sorts[(frame / 16) % sorts.len()];
            rt.send(v::Command::SortReleases(sort));
            cmds_sent += 1;
        }
        if frame % 8 == 2 && !sample_tracks.is_empty() {
            let tid = sample_tracks[(frame / 8) % sample_tracks.len()];
            rt.send(v::Command::Like(LikeTarget::Track(tid), like_on));
            like_on = !like_on;
            cmds_sent += 1;
        }
        if frame % 4 == 1 {
            rt.send(v::Command::Seek(Duration::from_secs(((frame * 3) % 180) as u64)));
            cmds_sent += 1;
        }

        // Simulate 6 rt.state() read acquisitions per frame (matching crates/app/src/main.rs).
        for tap in 0..READS_PER_FRAME {
            let t0 = Instant::now();
            let st = rt.state();
            let wait_us = t0.elapsed().as_secs_f64() * 1e6;
            read_waits_us.push(wait_us);

            let mut acc = st
                .revision
                .wrapping_add(st.library.tracks.len() as u64)
                .wrapping_add(st.library.releases.len() as u64)
                .wrapping_add(st.library.artists.len() as u64)
                .wrapping_add(st.player.position.as_millis() as u64);
            if tap == READS_PER_FRAME - 1 {
                for row in st.library.tracks.iter().take(64) {
                    acc = acc.wrapping_add(row.title.len() as u64);
                }
            }
            black_box(acc);
            drop(st);
        }

        // Pace to 120 Hz without ever sleeping past the hard deadline.
        let next_frame_at = run_start + Duration::from_nanos((frame as u64 + 1) * FRAME_NS);
        let now = Instant::now();
        if next_frame_at > now {
            let wait = next_frame_at.min(hard_deadline).saturating_duration_since(now);
            if !wait.is_zero() {
                std::thread::sleep(wait);
            }
        }
    }

    let alloc_used = alloc_before.until(Snapshot::now());
    let publishes = bench_hooks::stop_publish_recording();
    rt.shutdown();
    drop(rt);
    drop(dir);

    let publish_holds_us: Vec<f64> = publishes.iter().map(|p| p.hold_us).collect();
    let publish_acquires_us: Vec<f64> = publishes.iter().map(|p| p.acquire_us).collect();
    let acq_stats = DistStats::of(&publish_acquires_us);
    let total_wakes = wakes.load(Ordering::Relaxed);

    let reader = from_samples(SUITE, "rt_concurrent_ui_read_wait_120hz", "us/op", &read_waits_us, Snapshot::default())
        .with_budget(8_333.33)
        .with_notes(format!(
            "{db_label}; {} reads (6x/f @120Hz), {cmds_sent} cmds, {} publishes, {total_wakes} wakes",
            read_waits_us.len(),
            publishes.len()
        ));

    let worker = from_samples(SUITE, "rt_concurrent_worker_publish_hold_120hz", "us/op", &publish_holds_us, alloc_used)
        .with_budget(8_333.33)
        .with_notes(format!(
            "Worker::publish write-lock hold ({} samples); write-acquire p95 {:.1} us / max {:.1} us",
            publish_holds_us.len(),
            acq_stats.p95,
            acq_stats.max
        ));

    (reader, worker)
}
