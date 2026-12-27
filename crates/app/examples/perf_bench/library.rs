//! Suite 5: SQLite / library hot-path benchmarks on a deterministic synthetic
//! WAL database (5,000 tracks by default, 25,000 with `--large`) or on a
//! disposable temp copy of a user-provided library copy (`--db <path>`).

use std::fmt::Write as _;
use std::hint::black_box;
use std::path::{Path, PathBuf};
use std::time::Instant;

use nikgob_core::model::{
    Artist, ArtistCredit, ArtistId, Codec, DeviceId, Event, EventContext, EventId, EventType,
    LikeTarget, PlaylistId, Release, ReleaseId, ReleaseType, Source, SourceId, SourceKind, Track,
    TrackId, UnixMs, Uuid,
};
use nikgob_library::{
    AlignedLyrics, ArtistSortKey, Library, ReleaseSortKey, Sort, TrackFilter, TrackSortKey,
};
use tempfile::TempDir;

use crate::stats::{Config, MicroBenchResult, Unit, micro};

const SUITE: &str = "library";
const DEFAULT_TRACKS: usize = 5_000;
const LARGE_TRACKS: usize = 25_000;
const BASE_TS: UnixMs = 1_700_000_000_000;
/// Matches `FIRST_TRACKS` in `crates/runtime/src/library_load.rs`.
const FIRST_TRACKS: u32 = 200;
/// Matches `SHOWN` in `crates/runtime/src/library_search.rs`.
const SEARCH_LIMIT: u32 = 20;
const ALIGN_JSON_TARGET_BYTES: usize = 12 * 1024;
const ALIGN_SOURCE: &str = "perf_bench";

const BENCH_NAMES: &[&str] = &[
    "db_load_library_full",
    "db_track_facts",
    "db_lyrics_stamp",
    "db_lyrics_samples",
    "db_lyrics_align_zlib_write",
    "db_lyrics_align_zlib_read",
    "db_plan_editions",
    "db_find_release_editions",
    "db_fts_search_cyrillic",
];

const RU_ARTIST_PREFIX: &[&str] = &[
    "Кино",
    "Звёздный",
    "Тёмный",
    "Северный",
    "Ночной",
    "Серебряный",
    "Тихий",
    "Осенний",
    "Вечерний",
    "Летний",
    "Холодный",
    "Далёкий",
];

const RU_ARTIST_NOUN: &[&str] = &[
    "Ветер",
    "Горизонт",
    "Свет",
    "Ритм",
    "Океан",
    "Город",
    "Маяк",
    "Берег",
    "Дождь",
    "Пульс",
    "Сигнал",
    "Мост",
];

const EN_ARTIST_PREFIX: &[&str] = &[
    "Silver",
    "Velvet",
    "Midnight",
    "Static",
    "Glass",
    "Northern",
    "Solar",
    "Analog",
    "Quiet",
    "Electric",
    "Amber",
    "Neon",
];

const EN_ARTIST_NOUN: &[&str] = &[
    "Waves",
    "Echoes",
    "Harbor",
    "Signal",
    "Horizons",
    "Machines",
    "Signals",
    "Drift",
    "Skyline",
    "Choir",
    "Circuit",
    "Pulse",
];

const RU_TRACK_WORDS: &[&str] = &[
    "Тёплый свет",
    "Звёздная пыль",
    "Ещё один шаг",
    "Последний поезд",
    "Ночной проспект",
    "Дождь за окном",
    "Тихая гавань",
    "Холодный рассвет",
    "Огни мегаполиса",
    "Далёкий берег",
    "Серебряный ветер",
    "Сонный квартал",
    "Чистый горизонт",
    "Плёнка памяти",
    "Забытый вокзал",
    "Линия прибоя",
];

const EN_TRACK_WORDS: &[&str] = &[
    "Quiet Static",
    "Golden Hour",
    "Paper Lanterns",
    "Distant Lights",
    "Midnight Drive",
    "Glass Bridges",
    "Electric Bloom",
    "Analog Dreams",
    "Winter Harbor",
    "Velvet Horizon",
    "Northern Drift",
    "Open Highway",
    "Fading Signal",
    "Neon Rain",
    "Solar Flare",
    "Broken Compass",
];

const RU_PLAYLISTS: &[&str] = &[
    "Группа для дороги",
    "Звёздный вечер",
    "Ночной город",
    "Тёплые треки",
    "Русский рок и инди",
    "Тихий фокус",
    "Утренний кофе",
    "Осенняя волна",
];

const EN_PLAYLISTS: &[&str] = &[
    "Late Night Radio",
    "Indie Radio Sessions",
    "Analog Study",
    "Midnight Drive",
    "Northern Ambient",
    "Glass & Static",
    "Weekend Rotation",
    "Deep Focus",
];

/// Deterministic SplitMix64 PRNG so fixtures depend only on `--seed`.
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

    fn next_usize(&mut self, bound: usize) -> usize {
        if bound <= 1 { 0 } else { (self.next_u64() as usize) % bound }
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.next_usize(items.len())]
    }

    fn next_uuid(&mut self) -> Uuid {
        let a = self.next_u64().to_be_bytes();
        let b = self.next_u64().to_be_bytes();
        let mut bytes = [0u8; 16];
        bytes[..8].copy_from_slice(&a);
        bytes[8..].copy_from_slice(&b);
        // RFC 4122 version 4, variant 1.
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        Uuid::from_bytes(bytes)
    }
}

/// Refuses paths inside the live player's data directory (mirrors
/// `crates/runtime/src/perf.rs:33` on Windows plus XDG / `$HOME` on Unix).
fn is_live_library_path(canonical: &Path) -> bool {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(appdata) = std::env::var_os("APPDATA") {
        dirs.push(PathBuf::from(appdata).join("nikgob"));
    }
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME") {
        dirs.push(PathBuf::from(xdg).join("nikgob"));
    }
    if let Some(home) = std::env::var_os("HOME") {
        dirs.push(PathBuf::from(home).join(".local").join("share").join("nikgob"));
    }
    dirs.into_iter()
        .any(|d| d.canonicalize().is_ok_and(|live| canonical.starts_with(&live)))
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

/// Copies a user-supplied library copy (and its `-wal`/`-shm` sidecars, if any)
/// into a fresh `TempDir` before opening so the source file is never touched.
fn open_user_db_copy(src: &Path) -> (TempDir, Library, String) {
    let canonical = src.canonicalize().unwrap_or_else(|e| {
        eprintln!("perf_bench: cannot open --db {}: {e}", src.display());
        std::process::exit(2);
    });
    if is_live_library_path(&canonical) {
        eprintln!(
            "perf_bench: refusing --db {} (inside live app data dir; pass a copy instead)",
            canonical.display()
        );
        std::process::exit(2);
    }
    let started = Instant::now();
    let dir = tempfile::tempdir().expect("create tempdir for --db copy");
    let dst = dir.path().join("library.sqlite");
    std::fs::copy(&canonical, &dst).unwrap_or_else(|e| {
        eprintln!("perf_bench: cannot copy --db {} into tempdir: {e}", canonical.display());
        std::process::exit(1);
    });
    make_writable(&dst);
    for ext in ["-wal", "-shm"] {
        let mut side = canonical.as_os_str().to_owned();
        side.push(ext);
        let side_path = Path::new(&side);
        if side_path.exists() {
            let mut to = dst.as_os_str().to_owned();
            to.push(ext);
            std::fs::copy(side_path, &to).unwrap_or_else(|e| {
                eprintln!("perf_bench: cannot copy sidecar {}: {e}", side_path.display());
                std::process::exit(1);
            });
            make_writable(Path::new(&to));
        }
    }
    let lib = Library::open(&dst).unwrap_or_else(|e| {
        eprintln!("perf_bench: cannot open copied library {}: {e}", dst.display());
        std::process::exit(1);
    });
    let label = src
        .file_name()
        .map_or_else(|| "db copy".to_owned(), |f| format!("copy of {}", f.to_string_lossy()));
    eprintln!("perf_bench: library: copied --db into tempdir in {:.2} s", started.elapsed().as_secs_f64());
    (dir, lib, label)
}

struct LyricsPool {
    synced: Vec<String>,
    plain: Vec<String>,
    word_json: Vec<String>,
    line_json: Vec<String>,
}

fn build_lyrics_pool() -> LyricsPool {
    let ru_lines = [
        "Тёплое место, но улицы ждут отпечатков наших ног",
        "Звёздная пыль на сапогах и группа огней вдали",
        "Ночной ветер несёт знакомый мотив сквозь тишину",
        "Крыши домов дрожат под тяжестью длинных дней",
        "Ещё один шаг навстречу рассвету над сонным городом",
        "Холодный дождь рисует линии на тёмном стекле",
        "Сигнал из прошлого звучит на старой волне",
        "Свет маяка ведёт нас через тихий океан",
    ];
    let en_lines = [
        "Tuning the midnight radio across a quiet northern sky",
        "Static hums beneath the bridges while the city sleeps",
        "Paper lanterns drift above the harbor in the rain",
        "Analog memories spinning slow on magnetic tape",
        "Distant lights keep blinking through the winter fog",
        "Electric bloom along the skyline before the dawn",
        "Every chorus echoes back from velvet horizons",
        "Hold the frequency steady until the morning comes",
    ];

    let mut synced = Vec::with_capacity(6);
    let mut plain = Vec::with_capacity(6);
    for variant in 0..6usize {
        let lines = if variant.is_multiple_of(2) { &ru_lines } else { &en_lines };
        let mut lrc = String::with_capacity(1024);
        let mut txt = String::with_capacity(800);
        for rep in 0..2 {
            for (idx, line) in lines.iter().enumerate() {
                let sec = (rep * lines.len() + idx) * 4 + 5 + variant;
                let _ = writeln!(lrc, "[{:02}:{:02}.{:02}]{line}", sec / 60, sec % 60, (idx * 17) % 100);
                let _ = writeln!(txt, "{line}");
            }
        }
        synced.push(lrc);
        plain.push(txt);
    }

    let mut word_json = Vec::with_capacity(4);
    let mut line_json = Vec::with_capacity(4);
    for variant in 0..4usize {
        let lines = if variant.is_multiple_of(2) { &ru_lines } else { &en_lines };
        let mut wj = String::with_capacity(2048);
        let mut lj = String::with_capacity(1024);
        wj.push('[');
        lj.push('[');
        for (idx, line) in lines.iter().enumerate() {
            if idx > 0 {
                wj.push(',');
                lj.push(',');
            }
            let start_s = idx * 4 + 3 + variant;
            let _ = write!(
                lj,
                r#"{{"start":{{"secs":{start_s},"nanos":0}},"end":{{"secs":{},"nanos":500000000}},"text":"{line}","words":[]}}"#,
                start_s + 3
            );
            let _ = write!(
                wj,
                r#"{{"start":{{"secs":{start_s},"nanos":0}},"end":{{"secs":{},"nanos":500000000}},"text":"{line}","words":["#,
                start_s + 3
            );
            for (wi, word) in line.split_whitespace().enumerate() {
                if wi > 0 {
                    wj.push(',');
                }
                let ws = start_s + wi / 2;
                let wn = (wi % 2) * 450_000_000;
                let _ = write!(
                    wj,
                    r#"{{"start":{{"secs":{ws},"nanos":{wn}}},"end":{{"secs":{ws},"nanos":{}}},"text":"{word}"}}"#,
                    wn + 400_000_000
                );
            }
            wj.push_str("]}");
        }
        wj.push(']');
        lj.push(']');
        word_json.push(wj);
        line_json.push(lj);
    }

    LyricsPool { synced, plain, word_json, line_json }
}

/// Builds a realistic ~12 KiB word-timed JSON payload matching `lyrics_align.body`
/// so `put_lyrics_aligned` compresses it with `NKZ1` zlib and `lyrics_aligned`
/// inflates it back.
fn build_aligned_json(target_bytes: usize) -> String {
    let lines = [
        "Группа крови на рукаве мой порядковый номер на рукаве",
        "Пожелай мне удачи в бою пожелай мне не остаться в этой траве",
        "Midnight radio humming through the cold electric rain tonight",
        "Звёздная пыль на тёплых улицах ведёт нас сквозь тишину",
        "Static waves rolling past the harbor lights before the dawn",
        "Ещё один шаг по мокрому асфальту под серебряным небом",
    ];
    let mut out = String::with_capacity(target_bytes + 512);
    out.push('[');
    let mut idx = 0usize;
    while out.len() < target_bytes {
        if idx > 0 {
            out.push(',');
        }
        let line = lines[idx % lines.len()];
        let start_s = idx * 4 + 2;
        let _ = write!(
            out,
            r#"{{"start":{{"secs":{start_s},"nanos":100000000}},"end":{{"secs":{},"nanos":900000000}},"text":"{line} ({idx})","words":["#,
            start_s + 3
        );
        for (wi, word) in line.split_whitespace().enumerate() {
            if wi > 0 {
                out.push(',');
            }
            let ws = start_s + wi / 3;
            let wn = (wi % 3) * 300_000_000;
            let _ = write!(
                out,
                r#"{{"start":{{"secs":{ws},"nanos":{wn}}},"end":{{"secs":{ws},"nanos":{}}},"text":"{word}"}}"#,
                wn + 280_000_000
            );
        }
        out.push_str("]}");
        idx += 1;
    }
    out.push(']');
    out
}

fn make_source(
    rng: &mut Rng,
    track_id: TrackId,
    artist_idx: usize,
    release_idx: usize,
    track_no: u32,
    added_at: UnixMs,
) -> Source {
    let flac = (rng.next_u64() % 5) < 3;
    let (codec, ext) = if flac { (Codec::Flac, "flac") } else { (Codec::Opus, "opus") };
    let locator = format!("M/a{artist_idx:04}/r{release_idx:05}/{track_no:02}.{ext}");
    let mut src = Source::new(track_id, SourceKind::LocalFile, locator, codec);
    src.id = SourceId::from_uuid(rng.next_uuid());
    src.added_at = added_at;
    if flac {
        src.sample_rate = Some(44_100);
        src.bit_depth = Some(16);
        src.size_bytes = Some(26_000_000 + (rng.next_u64() % 14_000_000));
    } else {
        src.bitrate = Some(160);
        src.sample_rate = Some(48_000);
        src.size_bytes = Some(4_200_000 + (rng.next_u64() % 2_000_000));
    }
    src.with_quality(false)
}

fn make_track_title(rng: &mut Rng, cyrillic: bool, serial: usize) -> String {
    if cyrillic {
        let base = *rng.pick(RU_TRACK_WORDS);
        if serial.is_multiple_of(13) {
            format!("Группа {base} #{serial}")
        } else {
            format!("{base} #{serial}")
        }
    } else {
        let base = *rng.pick(EN_TRACK_WORDS);
        if serial.is_multiple_of(13) {
            format!("Radio {base} #{serial}")
        } else {
            format!("{base} #{serial}")
        }
    }
}

fn make_album_title(rng: &mut Rng, cyrillic: bool, serial: usize) -> String {
    if cyrillic {
        let base = *rng.pick(RU_TRACK_WORDS);
        if serial.is_multiple_of(11) {
            format!("Группа: {base} {serial}")
        } else {
            format!("{base} ({serial})")
        }
    } else {
        let base = *rng.pick(EN_TRACK_WORDS);
        if serial.is_multiple_of(11) {
            format!("Radio {base} Vol. {serial}")
        } else {
            format!("{base} Vol. {serial}")
        }
    }
}

fn seed_synthetic(seed: u64, target_tracks: usize) -> (TempDir, Library, String) {
    let started = Instant::now();
    let mut rng = Rng::new(seed);
    let dir = tempfile::tempdir().expect("create tempdir for synthetic library");
    let db_path = dir.path().join("library.sqlite");

    let lib = Library::open(&db_path).expect("open synthetic library");
    let device = DeviceId::from("perf-bench-device");
    lib.set_device_id(device.clone()).expect("set_device_id");

    let artist_count = (target_tracks / 40).clamp(60, 625);
    let mut artists: Vec<Artist> = Vec::with_capacity(artist_count);
    for i in 0..artist_count {
        let cyrillic = i.is_multiple_of(2);
        let name = if cyrillic {
            let p = RU_ARTIST_PREFIX[(i / 2) % RU_ARTIST_PREFIX.len()];
            let n = RU_ARTIST_NOUN[(i / 2 + i / 24) % RU_ARTIST_NOUN.len()];
            if (i / 2).is_multiple_of(8) {
                format!("Группа {p} {n} {}", i + 1)
            } else {
                format!("{p} {n} {}", i + 1)
            }
        } else {
            let p = EN_ARTIST_PREFIX[(i / 2) % EN_ARTIST_PREFIX.len()];
            let n = EN_ARTIST_NOUN[(i / 2 + i / 24) % EN_ARTIST_NOUN.len()];
            if (i / 2).is_multiple_of(8) {
                format!("Radio {p} {n} {}", i + 1)
            } else {
                format!("{p} {n} {}", i + 1)
            }
        };
        let mut a = Artist::new(name);
        a.id = ArtistId::from_uuid(rng.next_uuid());
        a.added_at = BASE_TS + (i as i64) * 60_000;
        artists.push(a);
    }

    let est_releases = target_tracks / 9 + 32;
    let mut releases: Vec<Release> = Vec::with_capacity(est_releases);
    let mut tracks: Vec<Track> = Vec::with_capacity(target_tracks + 16);
    let mut sources: Vec<Source> = Vec::with_capacity(target_tracks + 16);
    let mut release_tracks: Vec<(ReleaseId, Vec<TrackId>)> = Vec::with_capacity(est_releases);

    let mut album_seq = 0usize;
    let mut track_serial = 0usize;
    while tracks.len() < target_tracks {
        let artist_idx = album_seq % artist_count;
        let artist = &artists[artist_idx];
        let cyrillic = artist_idx.is_multiple_of(2);
        let credit = ArtistCredit::single(artist.name.clone(), Some(artist.id));
        let remaining = target_tracks - tracks.len();
        let added_at = BASE_TS + 100_000_000 + (album_seq as i64) * 3_600_000;
        let year = Some(1985 + (album_seq % 41) as i32);

        let make_deluxe_pair = album_seq.is_multiple_of(12) && remaining >= 19;
        let make_mbid_pair = (album_seq + 6).is_multiple_of(12) && remaining >= 18;

        if make_deluxe_pair || make_mbid_pair {
            let base_title = make_album_title(&mut rng, cyrillic, album_seq);
            let base_len: usize = 8;
            let bonus_len: usize = if make_deluxe_pair { 3 } else { 2 };
            let rg_mbid = make_mbid_pair.then(|| rng.next_uuid().hyphenated().to_string());

            let mut std_rel = Release::new(base_title.clone(), credit.clone());
            std_rel.id = ReleaseId::from_uuid(rng.next_uuid());
            std_rel.release_group_mbid = rg_mbid.clone();
            std_rel.year = year;
            std_rel.release_type = ReleaseType::Album;
            std_rel.total_tracks = Some(base_len as u32);
            std_rel.added_at = added_at;
            let std_idx = releases.len();
            let std_id = std_rel.id;
            releases.push(std_rel);

            let expanded_title = if make_deluxe_pair {
                format!("{base_title} (Deluxe Edition)")
            } else {
                format!("{base_title} (Japanese Edition)")
            };
            let mut exp_rel = Release::new(expanded_title, credit.clone());
            exp_rel.id = ReleaseId::from_uuid(rng.next_uuid());
            exp_rel.release_group_mbid = rg_mbid;
            exp_rel.year = year;
            exp_rel.release_type = ReleaseType::Album;
            exp_rel.total_tracks = Some((base_len + bonus_len) as u32);
            exp_rel.added_at = added_at + 1_000;
            let exp_idx = releases.len();
            let exp_id = exp_rel.id;
            releases.push(exp_rel);

            let mut shared_specs: Vec<(String, u32)> = Vec::with_capacity(base_len);
            for _ in 0..base_len {
                track_serial += 1;
                let title = make_track_title(&mut rng, cyrillic, track_serial);
                let dur = 165_000 + (rng.next_u64() % 130_000) as u32;
                shared_specs.push((title, dur));
            }

            let mut std_tids = Vec::with_capacity(base_len);
            let mut exp_tids = Vec::with_capacity(base_len + bonus_len);
            for (k, (title, dur)) in shared_specs.iter().enumerate() {
                let no = (k + 1) as u32;
                let mut t1 = Track::new(title.clone(), credit.clone());
                t1.id = TrackId::from_uuid(rng.next_uuid());
                t1.release_id = Some(std_id);
                t1.disc_no = 1;
                t1.track_no = no;
                t1.duration_ms = Some(*dur);
                t1.added_at = added_at + i64::from(no) * 100;
                sources.push(make_source(&mut rng, t1.id, artist_idx, std_idx, no, t1.added_at));
                std_tids.push(t1.id);
                tracks.push(t1);

                let mut t2 = Track::new(title.clone(), credit.clone());
                t2.id = TrackId::from_uuid(rng.next_uuid());
                t2.release_id = Some(exp_id);
                t2.disc_no = 1;
                t2.track_no = no;
                // Slightly shifted duration (within SLACK_MS) like real pressings.
                t2.duration_ms = Some(*dur + 250);
                t2.added_at = added_at + 1_000 + i64::from(no) * 100;
                sources.push(make_source(&mut rng, t2.id, artist_idx, exp_idx, no, t2.added_at));
                exp_tids.push(t2.id);
                tracks.push(t2);
            }
            for b in 0..bonus_len {
                track_serial += 1;
                let no = (base_len + b + 1) as u32;
                let title = format!("{} (Bonus)", make_track_title(&mut rng, cyrillic, track_serial));
                let mut tb = Track::new(title, credit.clone());
                tb.id = TrackId::from_uuid(rng.next_uuid());
                tb.release_id = Some(exp_id);
                tb.disc_no = 1;
                tb.track_no = no;
                tb.duration_ms = Some(180_000 + (rng.next_u64() % 90_000) as u32);
                tb.added_at = added_at + 1_000 + i64::from(no) * 100;
                sources.push(make_source(&mut rng, tb.id, artist_idx, exp_idx, no, tb.added_at));
                exp_tids.push(tb.id);
                tracks.push(tb);
            }
            release_tracks.push((std_id, std_tids));
            release_tracks.push((exp_id, exp_tids));
        } else {
            let (kind, want_len) = if album_seq.is_multiple_of(17) {
                (ReleaseType::Single, 2)
            } else if album_seq.is_multiple_of(11) {
                (ReleaseType::Ep, 4)
            } else {
                (ReleaseType::Album, 8 + rng.next_usize(5))
            };
            let len = want_len.min(remaining).max(1);
            let title = make_album_title(&mut rng, cyrillic, album_seq);
            let mut rel = Release::new(title, credit.clone());
            rel.id = ReleaseId::from_uuid(rng.next_uuid());
            rel.year = year;
            rel.release_type = kind;
            rel.total_tracks = Some(len as u32);
            rel.added_at = added_at;
            let rel_idx = releases.len();
            let rel_id = rel.id;
            releases.push(rel);

            let mut tids = Vec::with_capacity(len);
            for k in 0..len {
                track_serial += 1;
                let no = (k + 1) as u32;
                let mut t = Track::new(make_track_title(&mut rng, cyrillic, track_serial), credit.clone());
                t.id = TrackId::from_uuid(rng.next_uuid());
                t.release_id = Some(rel_id);
                t.disc_no = 1;
                t.track_no = no;
                t.duration_ms = Some(150_000 + (rng.next_u64() % 170_000) as u32);
                t.added_at = added_at + i64::from(no) * 100;
                sources.push(make_source(&mut rng, t.id, artist_idx, rel_idx, no, t.added_at));
                tids.push(t.id);
                tracks.push(t);
            }
            release_tracks.push((rel_id, tids));
        }

        album_seq += 1;
    }

    // Lyrics & lyrics_text rows (~40% of tracks in `lyrics`, ~16.7% in `lyrics_text`).
    let pool = build_lyrics_pool();
    let mut lyrics_rows: Vec<(TrackId, Option<&str>, Option<&str>, bool, UnixMs)> =
        Vec::with_capacity(tracks.len() * 2 / 5 + 16);
    let mut lyrics_texts: Vec<(TrackId, &str, Option<&str>, UnixMs)> =
        Vec::with_capacity(tracks.len() / 6 + 16);
    for (i, t) in tracks.iter().enumerate() {
        let fetched_at = BASE_TS + 500_000_000 + (i as i64) * 1_000;
        match i % 10 {
            0 | 1 => {
                let s = pool.synced[i % pool.synced.len()].as_str();
                let p = pool.plain[i % pool.plain.len()].as_str();
                lyrics_rows.push((t.id, Some(s), Some(p), false, fetched_at));
            }
            2 => {
                let p = pool.plain[i % pool.plain.len()].as_str();
                lyrics_rows.push((t.id, None, Some(p), false, fetched_at));
            }
            3 => {
                let instrumental = i.is_multiple_of(20);
                lyrics_rows.push((t.id, None, None, instrumental, fetched_at));
            }
            _ => {}
        }
        if i.is_multiple_of(6) {
            if (i / 6).is_multiple_of(2) {
                let body = pool.word_json[(i / 12) % pool.word_json.len()].as_str();
                lyrics_texts.push((t.id, "lyricsplus", Some(body), fetched_at));
            } else {
                let body = pool.line_json[(i / 12) % pool.line_json.len()].as_str();
                lyrics_texts.push((t.id, "musixmatch", Some(body), fetched_at));
            }
        }
    }

    // Likes (~8% of tracks, ~10% of releases).
    let mut likes: Vec<(LikeTarget, UnixMs)> = Vec::new();
    for (i, t) in tracks.iter().enumerate() {
        if i.is_multiple_of(12) {
            likes.push((LikeTarget::Track(t.id), BASE_TS + 600_000_000 + (i as i64) * 500));
        }
    }
    for (i, r) in releases.iter().enumerate() {
        if i.is_multiple_of(10) {
            likes.push((LikeTarget::Release(r.id), BASE_TS + 650_000_000 + (i as i64) * 1_000));
        }
    }

    // Listening events so `often_played_releases(12)` has >12 scored releases.
    let mut events: Vec<Event> = Vec::with_capacity(2_400);
    let mut ev_ts = BASE_TS + 700_000_000;
    let hot_releases = release_tracks.len().min(32);
    for (ri, (_, tids)) in release_tracks.iter().take(hot_releases).enumerate() {
        let rounds = 3 + (ri % 5);
        for round in 0..rounds {
            for &tid in tids.iter().take(3) {
                ev_ts += 240_000;
                let mut start = Event::new(tid, EventType::Start, ev_ts, device.clone());
                start.id = EventId::from_uuid(rng.next_uuid());
                start.source_kind = Some(SourceKind::LocalFile);
                start.position_ms = Some(0);
                start.context = EventContext::Album;
                events.push(start);

                ev_ts += 185_000;
                let is_skip = round == 0 && ri.is_multiple_of(4);
                let mut end = Event::new(
                    tid,
                    if is_skip { EventType::Skip } else { EventType::Complete },
                    ev_ts,
                    device.clone(),
                );
                end.id = EventId::from_uuid(rng.next_uuid());
                end.source_kind = Some(SourceKind::LocalFile);
                end.position_ms = Some(if is_skip { 18_000 } else { 185_000 });
                end.context = EventContext::Album;
                events.push(end);
            }
        }
    }
    let scatter_count = (target_tracks / 10).min(1_000);
    for s in 0..scatter_count {
        let tid = tracks[(s * 97) % tracks.len()].id;
        ev_ts += 180_000;
        let mut ev = Event::new(tid, EventType::Start, ev_ts, device.clone());
        ev.id = EventId::from_uuid(rng.next_uuid());
        ev.source_kind = Some(SourceKind::LocalFile);
        ev.position_ms = Some(0);
        ev.context = EventContext::Library;
        events.push(ev);
    }

    lib.bench_seed_catalog(
        &artists,
        &releases,
        &tracks,
        &sources,
        &lyrics_rows,
        &lyrics_texts,
        &likes,
        &events,
    )
    .expect("bench_seed_catalog");

    // Playlists (16 user playlists, 40 distinct tracks each).
    let per_playlist = 40.min(tracks.len());
    let stride = (tracks.len() / per_playlist.max(1)).max(1);
    for (pi, &name) in RU_PLAYLISTS.iter().chain(EN_PLAYLISTS.iter()).enumerate() {
        let pid = PlaylistId::from_uuid(rng.next_uuid());
        let pl = lib.create_playlist_with_id(pid, name).expect("create_playlist_with_id");
        let mut chosen: Vec<TrackId> = Vec::with_capacity(per_playlist);
        let offset = (pi * 31) % tracks.len().max(1);
        for k in 0..per_playlist {
            let tid = tracks[(offset + k * stride) % tracks.len()].id;
            if !chosen.contains(&tid) {
                chosen.push(tid);
            }
        }
        lib.playlist_add_many(pl.id, &chosen).expect("playlist_add_many");
    }

    let n_tracks = tracks.len();
    let n_releases = releases.len();
    let n_artists = artists.len();
    // Flush WAL and run `PRAGMA optimize(0x10002)` on reopen so query-planner
    // statistics match a real library database.
    drop(lib);
    let lib = Library::open(&db_path).expect("reopen seeded synthetic library");
    eprintln!(
        "perf_bench: library: seeded {n_tracks} tracks, {n_releases} releases, {n_artists} artists in {:.2} s",
        started.elapsed().as_secs_f64()
    );
    (dir, lib, format!("synthetic {}k", target_tracks / 1_000))
}

pub fn run(cfg: &Config) -> Vec<MicroBenchResult> {
    if !BENCH_NAMES.iter().any(|name| cfg.wants(name)) {
        return Vec::new();
    }

    let (tmp_dir, lib, db_label) = match cfg.db.as_deref() {
        Some(path) => open_user_db_copy(path),
        None => seed_synthetic(cfg.seed, if cfg.large { LARGE_TRACKS } else { DEFAULT_TRACKS }),
    };

    let mut out = Vec::new();

    // 1. `db_load_library_full`: exact query sequence of
    //    `crates/runtime/src/library_load.rs::read()` (only_local = false).
    if cfg.wants("db_load_library_full") {
        let mut summary = (0usize, 0usize, 0u32);
        let res = micro(SUITE, "db_load_library_full", Unit::Ms, 3, 20, 1, || {
            let releases = lib
                .releases(0, 20_000, Sort::asc(ReleaseSortKey::Artist))
                .expect("releases");
            let playlists = lib.list_playlists().expect("list_playlists");
            let liked = lib.liked_releases(0, 10_000).expect("liked_releases");
            let artists = lib
                .artists(0, 20_000, Sort::asc(ArtistSortKey::Name))
                .expect("artists");
            let count = lib.count_tracks(TrackFilter::All).expect("count_tracks");
            let per_artist = lib
                .artist_library_track_counts(false)
                .expect("artist_library_track_counts");
            let often = lib.often_played_releases(12).expect("often_played_releases");
            let brought = lib
                .releases_of_imported_playlists()
                .expect("releases_of_imported_playlists");
            let tracks = lib
                .tracks_filtered(0, FIRST_TRACKS, Sort::asc(TrackSortKey::Artist), TrackFilter::All)
                .expect("tracks_filtered");
            summary = (releases.len(), artists.len(), count);
            black_box((
                releases.len(),
                playlists.len(),
                liked.len(),
                artists.len(),
                count,
                per_artist.len(),
                often.len(),
                brought.len(),
                tracks.len(),
            ));
        });
        out.push(res.with_notes(format!(
            "{db_label}: {} rel, {} art, {} trk",
            summary.0, summary.1, summary.2
        )));
    }

    // 2. `db_track_facts`
    if cfg.wants("db_track_facts") {
        let mut rows = 0usize;
        let res = micro(SUITE, "db_track_facts", Unit::Ms, 3, 20, 1, || {
            let facts = lib.track_facts().expect("track_facts");
            rows = facts.len();
            black_box(facts.len());
        });
        out.push(res.with_notes(format!("{db_label}: {rows} tracks")));
    }

    // 3. `db_lyrics_stamp` vs `db_lyrics_samples`
    if cfg.wants("db_lyrics_stamp") {
        let mut stamp = 0u64;
        let res = micro(SUITE, "db_lyrics_stamp", Unit::Ms, 3, 20, 1, || {
            stamp = lib.lyrics_stamp().expect("lyrics_stamp");
            black_box(stamp);
        });
        out.push(res.with_notes(format!("{db_label}: metadata fingerprint {stamp:#018x}")));
    }

    if cfg.wants("db_lyrics_samples") {
        let mut rows = 0usize;
        let res = micro(SUITE, "db_lyrics_samples", Unit::Ms, 3, 20, 1, || {
            let samples = lib.lyrics_samples().expect("lyrics_samples");
            rows = samples.len();
            black_box(samples.len());
        });
        out.push(res.with_notes(format!("{db_label}: {rows} lyric rows")));
    }

    // 4 & 5. `db_lyrics_align_zlib_write` / `db_lyrics_align_zlib_read`
    // Always operates exclusively on the disposable temp DB copy.
    if cfg.wants("db_lyrics_align_zlib_write") || cfg.wants("db_lyrics_align_zlib_read") {
        let mut align_tracks: Vec<TrackId> = lib
            .tracks(0, 64, Sort::asc(TrackSortKey::Added))
            .expect("tracks for lyrics_align bench")
            .into_iter()
            .map(|t| t.id)
            .collect();
        if align_tracks.is_empty() {
            let mut fallback = Rng::new(cfg.seed ^ 0xA116_0001);
            align_tracks.push(TrackId::from_uuid(fallback.next_uuid()));
        }
        let body = build_aligned_json(ALIGN_JSON_TARGET_BYTES);
        let body_len = body.len();
        let aligned = AlignedLyrics {
            source: ALIGN_SOURCE.to_owned(),
            text_hash: "perf_bench_hash_v1".to_owned(),
            fit: 0.94,
            timing: "fits".to_owned(),
            offset_ms: -120,
            covered: 0.96,
            body: Some(body),
            made_by: "align-v1".to_owned(),
            made_at: BASE_TS + 900_000_000,
            saved: false,
            fits: true,
        };

        let mut written = false;
        if cfg.wants("db_lyrics_align_zlib_write") {
            let mut idx = 0usize;
            let res = micro(SUITE, "db_lyrics_align_zlib_write", Unit::Us, 10, 100, 1, || {
                let tid = align_tracks[idx % align_tracks.len()];
                idx += 1;
                lib.put_lyrics_aligned(tid, &aligned).expect("put_lyrics_aligned");
            });
            out.push(res.with_notes(format!(
                "{:.1} KiB JSON, NKZ1 zlib UPSERT (temp DB)",
                body_len as f64 / 1024.0
            )));
            written = true;
        }

        if cfg.wants("db_lyrics_align_zlib_read") {
            if !written {
                for &tid in &align_tracks {
                    lib.put_lyrics_aligned(tid, &aligned).expect("seed lyrics_align for read");
                }
            }
            let mut idx = 0usize;
            let mut decoded_bytes = 0usize;
            let res = micro(SUITE, "db_lyrics_align_zlib_read", Unit::Us, 20, 200, 1, || {
                let tid = align_tracks[idx % align_tracks.len()];
                idx += 1;
                let rows = lib.lyrics_aligned(tid).expect("lyrics_aligned");
                decoded_bytes = rows
                    .iter()
                    .find(|r| r.source == ALIGN_SOURCE)
                    .and_then(|r| r.body.as_ref())
                    .map_or(0, String::len);
                black_box((rows.len(), decoded_bytes));
            });
            out.push(res.with_notes(format!(
                "{:.1} KiB JSON inflated from NKZ1 BLOB",
                decoded_bytes as f64 / 1024.0
            )));
        }
    }

    // 6. `db_plan_editions` (read-only `Library::bench_plan_editions`)
    if cfg.wants("db_plan_editions") {
        let mut folds = 0usize;
        let res = micro(SUITE, "db_plan_editions", Unit::Ms, 3, 15, 1, || {
            folds = lib.bench_plan_editions().expect("bench_plan_editions");
            black_box(folds);
        });
        out.push(res.with_notes(format!("{db_label}: {folds} candidate folds (read-only)")));
    }

    // 7. `db_find_release_editions` (read-only `nikgob_import::find_release_editions`)
    if cfg.wants("db_find_release_editions") {
        let mut groups = 0usize;
        let res = micro(SUITE, "db_find_release_editions", Unit::Ms, 3, 15, 1, || {
            let found = nikgob_import::find_release_editions(&lib).expect("find_release_editions");
            groups = found.len();
            black_box(groups);
        });
        out.push(res.with_notes(format!("{db_label}: {groups} edition groups (read-only)")));
    }

    // 8. `db_fts_search_cyrillic` ("группа" + "radio")
    if cfg.wants("db_fts_search_cyrillic") {
        let mut ru_hits = (0usize, 0usize, 0usize);
        let mut en_hits = (0usize, 0usize, 0usize);
        let res = micro(SUITE, "db_fts_search_cyrillic", Unit::Ms, 10, 50, 1, || {
            let ru = lib.search("группа", SEARCH_LIMIT).expect("search cyrillic");
            let en = lib.search("radio", SEARCH_LIMIT).expect("search latin");
            ru_hits = (ru.tracks.len(), ru.releases.len(), ru.artists.len());
            en_hits = (en.tracks.len(), en.releases.len(), en.artists.len());
            black_box((ru_hits, en_hits));
        });
        out.push(res.with_notes(format!(
            "\"группа\" ({}t/{}r/{}a) + \"radio\" ({}t/{}r/{}a), limit {SEARCH_LIMIT}",
            ru_hits.0, ru_hits.1, ru_hits.2, en_hits.0, en_hits.1, en_hits.2
        )));
    }

    // Close SQLite handles before removing the temporary directory (Windows).
    drop(lib);
    drop(tmp_dir);
    out
}
