//! Offline causal calibration runner for «Моя волна».
//!
//! Safety contract:
//! * NEVER opens or locks the user's live `library.sqlite`. Copies
//!   `library.sqlite` and `library.sqlite-wal` into an isolated temporary
//!   directory (refusing any overlap with the live app data directory),
//!   reads real `prefs.json`, and cleans up automatically on exit.
//! * Runs leak-free causal prequential [`nikgob_recs::model::replay`], builds
//!   cached 2nd-half causal [`nikgob_recs::eval::WaveCalCache`] snapshots once,
//!   sweeps Grids A/B/C across `WAVE_MODEL_RANKING` off/on × blend × sign
//!   guards × skip/fatigue/bandit ablations, checks all 8 release gates
//!   (G1–G8), optionally cross-checks `synthetic::Kind::ALL`, and optionally
//!   exports a zero-PII `.nkcal.json.gz` bundle.
//!
//! Usage:
//! ```text
//! cargo run -p nikgob-runtime --release --example wave_calibrate -- \
//!   --moments 120 --mornings 14 --wave-len 20 --seeds 5 \
//!   --out target/cal/wave-calibration-results.json \
//!   --export-nkcal target/cal/owner.nkcal.json.gz
//! ```

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use nikgob_core::model::{ArtistId, ReleaseId, TrackId, UnixMs, Uuid};
use nikgob_core::streaming::{RemoteId, StreamTrack};
use nikgob_library::Library;
use nikgob_recs::eval::{
    DNew, DPlay, DTrack, Dataset, Parts, WaveCalCache, WaveEvalSummary, WaveNoveltyMetrics, synthetic,
};
use nikgob_recs::model::{FEATURES, Hits, ReplayReport, replay};
use nikgob_recs::open_world::{
    Part, WaveTuning, set_model_blend, set_model_ranking, set_off, set_wave_tuning,
};
use nikgob_recs::taste::DAY_MS;
use nikgob_recs::{Compact, EMBEDDED_WITH, SongTypes, stream_song_key};
use nikgob_runtime::ModelPreview;
use nikgob_view::Prefs;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const WEEK_MS: i64 = 7 * DAY_MS;

#[derive(Clone, Debug)]
struct Cli {
    db: Option<PathBuf>,
    prefs: Option<PathBuf>,
    nkcal_in: Option<PathBuf>,
    export_nkcal: Option<PathBuf>,
    out_json: Option<PathBuf>,
    out_md: Option<PathBuf>,
    synthetic_only: bool,
    skip_synthetic: bool,
    include_big: bool,
    moments: usize,
    mornings: usize,
    wave_len: usize,
    seeds: usize,
}

impl Default for Cli {
    fn default() -> Self {
        Self {
            db: None,
            prefs: None,
            nkcal_in: None,
            export_nkcal: None,
            out_json: None,
            out_md: None,
            synthetic_only: false,
            skip_synthetic: false,
            include_big: false,
            moments: 120,
            mornings: 14,
            wave_len: 20,
            seeds: 5,
        }
    }
}

fn parse_cli() -> Result<Cli, String> {
    let mut cli = Cli::default();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let next = |args: &mut std::iter::Skip<std::env::Args>, flag: &str| -> Result<String, String> {
            args.next().ok_or_else(|| format!("missing value for {flag}"))
        };
        match arg.as_str() {
            "--db" => cli.db = Some(PathBuf::from(next(&mut args, "--db")?)),
            "--prefs" => cli.prefs = Some(PathBuf::from(next(&mut args, "--prefs")?)),
            "--nkcal" => cli.nkcal_in = Some(PathBuf::from(next(&mut args, "--nkcal")?)),
            "--export-nkcal" => cli.export_nkcal = Some(PathBuf::from(next(&mut args, "--export-nkcal")?)),
            "--out" => cli.out_json = Some(PathBuf::from(next(&mut args, "--out")?)),
            "--markdown" => cli.out_md = Some(PathBuf::from(next(&mut args, "--markdown")?)),
            "--synthetic" => cli.synthetic_only = true,
            "--skip-synthetic" => cli.skip_synthetic = true,
            "--include-big" => cli.include_big = true,
            "--moments" => cli.moments = next(&mut args, "--moments")?.parse().map_err(|e| format!("--moments: {e}"))?,
            "--mornings" => cli.mornings = next(&mut args, "--mornings")?.parse().map_err(|e| format!("--mornings: {e}"))?,
            "--wave-len" => cli.wave_len = next(&mut args, "--wave-len")?.parse().map_err(|e| format!("--wave-len: {e}"))?,
            "--seeds" => cli.seeds = next(&mut args, "--seeds")?.parse().map_err(|e| format!("--seeds: {e}"))?,
            "-h" | "--help" => {
                println!(
                    "wave_calibrate — read-only offline causal calibration for «Моя волна»\n\
                     Flags:\n\
                       --db <path>             Source library.sqlite (copied to temp dir; never opened live)\n\
                       --prefs <path>          Source prefs.json (defaults to sibling ../config/prefs.json)\n\
                       --nkcal <path>          Load an anonymized .nkcal.json.gz bundle instead of SQLite\n\
                       --export-nkcal <path>   Export zero-PII anonymized .nkcal.json.gz bundle\n\
                       --moments <N>           2nd-half causal moments to sample (default 120)\n\
                       --mornings <N>          2nd-half mornings for wave_session & restart Jaccard (default 14)\n\
                       --wave-len <N>          Picks replayed per wave moment (default 20)\n\
                       --seeds <N>             Restart seeds for Jaccard variety check (default 5)\n\
                       --out <path.json>       Write full JSON results\n\
                       --markdown <path.md>    Write Markdown summary report\n\
                       --synthetic             Run only on synthetic cohorts\n\
                       --skip-synthetic        Skip synthetic cross-check after real-DB sweep\n\
                       --include-big           Include synthetic::Big (135k events) latency check"
                );
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(cli)
}

fn default_live_paths() -> (PathBuf, PathBuf) {
    #[cfg(windows)]
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("nikgob")
        .join("music.nikgob");
    #[cfg(not(windows))]
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .unwrap_or_else(|| PathBuf::from("."))
        .join("nikgob")
        .join("music.nikgob");

    (base.join("data").join("library.sqlite"), base.join("config").join("prefs.json"))
}

fn load_prefs(path: &Path) -> Prefs {
    let Ok(bytes) = fs::read(path) else {
        eprintln!("prefs: {} not found, falling back to Prefs::default()", path.display());
        return Prefs::default();
    };
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        eprintln!("prefs: failed to parse JSON {}, falling back to Prefs::default()", path.display());
        return Prefs::default();
    };
    match Prefs::from_json_lenient(val) {
        Ok(p) => {
            eprintln!(
                "prefs: loaded {} (graph_use={}, graph_personal={}, dislike_in_recs={}, bg_less={}, profiles_split={}, lib_prior={})",
                path.display(),
                p.graph_use,
                p.graph_personal,
                p.dislike_in_recs,
                p.background_counts_less,
                p.profiles_split,
                p.library_as_taste
            );
            p
        }
        Err(e) => {
            eprintln!("prefs: lenient parse error ({e}), falling back to Prefs::default()");
            Prefs::default()
        }
    }
}

/// Copies `source` (`library.sqlite`) and its `-wal` journal (never `-shm`)
/// into a fresh temporary directory, verifying the live directory is never
/// opened or written, then builds a full [`Dataset`] including `sketches` and
/// `new_embeddings`.
fn snapshot_dataset_from_sqlite(source: &Path, prefs: &Prefs) -> Result<Dataset, String> {
    if !source.exists() {
        return Err(format!("database not found: {}", source.display()));
    }
    let source_canon = source.canonicalize().map_err(|e| format!("canonicalize {}: {e}", source.display()))?;
    let source_dir = source_canon.parent().ok_or_else(|| "source DB has no parent directory".to_owned())?;

    let tmp = tempfile::tempdir().map_err(|e| format!("tempdir: {e}"))?;
    let tmp_canon = tmp.path().canonicalize().map_err(|e| format!("canonicalize tempdir: {e}"))?;
    if tmp_canon.starts_with(source_dir) || source_dir.starts_with(&tmp_canon) {
        return Err(format!("refusing unsafe temp dir {} overlapping live dir {}", tmp_canon.display(), source_dir.display()));
    }

    let tmp_db = tmp.path().join("library.sqlite");
    fs::copy(&source_canon, &tmp_db).map_err(|e| format!("copy library.sqlite: {e}"))?;
    let wal_src = PathBuf::from(format!("{}-wal", source_canon.display()));
    if wal_src.exists() {
        let wal_dst = PathBuf::from(format!("{}-wal", tmp_db.display()));
        fs::copy(&wal_src, &wal_dst).map_err(|e| format!("copy library.sqlite-wal: {e}"))?;
    }
    eprintln!("snapshot: copied {} (+wal={}) -> {}", source_canon.display(), wal_src.exists(), tmp_db.display());

    let lib = Library::open(&tmp_db).map_err(|e| format!("open temp copy: {e}"))?;
    let preview = ModelPreview::of_with(&lib, prefs)?;
    let mut dataset = preview.dataset("real_library");

    // Populate `new_embeddings` from the temp copy's `sound_embedding` table so
    // neural preview matching (`neural_near` & `neural_pushed`) matches live runs.
    let mut by_track: HashMap<TrackId, Compact> = HashMap::new();
    if let Ok(rows) = lib.embedding_vectors(EMBEDDED_WITH) {
        for (id, bytes) in rows {
            if let Some(c) = Compact::from_bytes(&bytes) {
                by_track.insert(id, c);
            }
        }
    }
    let mut seen_keys: HashSet<String> = HashSet::new();
    for item in &dataset.new {
        let key = stream_song_key(&item.track);
        if !seen_keys.insert(key.clone()) {
            continue;
        }
        if let Ok(Some(tid)) = lib.track_by_remote(&item.track.id)
            && let Some(c) = by_track.get(&tid)
        {
            dataset.new_embeddings.push((key, c.scale, c.q.to_vec()));
        }
    }
    eprintln!(
        "snapshot: {} tracks, {} vectors, {} embeddings, {} sketches, {} events, {} new ({} with neural embeddings)",
        dataset.tracks.len(),
        dataset.vectors.len(),
        dataset.embeddings.len(),
        dataset.sketches.len(),
        dataset.events.len(),
        dataset.new.len(),
        dataset.new_embeddings.len()
    );
    Ok(dataset)
}

// ---------------------------------------------------------------------------
// Zero-PII `.nkcal.json.gz` export & loader
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
struct NkcalBundle {
    schema_version: u32,
    app_version: String,
    feature_version: u32,
    dataset: Dataset,
}

fn ephemeral_salt() -> [u8; 32] {
    let mut hasher = Sha256::new();
    for _ in 0..4 {
        hasher.update(TrackId::new().as_uuid().as_bytes());
    }
    hasher.update(fastrand::u64(..).to_le_bytes());
    hasher.update(fastrand::u64(..).to_le_bytes());
    let now_ns = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    hasher.update(now_ns.to_le_bytes());
    hasher.finalize().into()
}

fn keyed_uuid(salt: &[u8; 32], domain: &[u8], raw: &[u8]) -> Uuid {
    let mut h = Sha256::new();
    h.update(salt);
    h.update(domain);
    h.update(raw);
    let digest = h.finalize();
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    Uuid::from_bytes(bytes)
}

fn keyed_u64(salt: &[u8; 32], domain: &[u8], raw: &[u8]) -> u64 {
    let mut h = Sha256::new();
    h.update(salt);
    h.update(domain);
    h.update(raw);
    let digest = h.finalize();
    u64::from_le_bytes([digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7]])
}

fn family_canonical_tag(family: u8) -> Option<&'static str> {
    match family {
        1 => Some("jpop"),
        2 => Some("kpop"),
        3 => Some("jrock"),
        4 => Some("post punk"),
        5 => Some("latin"),
        6 => Some("reggae"),
        7 => Some("hip hop"),
        8 => Some("metal"),
        9 => Some("punk"),
        10 => Some("indie"),
        11 => Some("rock"),
        12 => Some("pop"),
        13 => Some("soundtrack"),
        14 => Some("lofi"),
        15 => Some("ambient"),
        16 => Some("electro"),
        17 => Some("r&b"),
        18 => Some("jazz"),
        19 => Some("blues"),
        20 => Some("classical"),
        21 => Some("country"),
        22 => Some("folk"),
        23 => Some("disco"),
        _ => None,
    }
}

fn round_ms_to_sec(ms: Option<u32>) -> Option<u32> {
    ms.map(|d| ((u64::from(d) + 500) / 1_000 * 1_000).min(u64::from(u32::MAX)) as u32)
}

fn round_ms_to_sec_u64(ms: Option<u64>) -> Option<u64> {
    ms.map(|d| (d + 500) / 1_000 * 1_000)
}

fn round_vec_1e4(v: &[f32]) -> Vec<f32> {
    v.iter().map(|x| (x * 1e4).round() / 1e4).collect()
}

fn anonymize_dataset(src: &Dataset, salt: &[u8; 32]) -> Dataset {
    let t_id = |id: TrackId| TrackId::from_uuid(keyed_uuid(salt, b"track:", id.as_uuid().as_bytes()));
    let a_id = |id: ArtistId| ArtistId::from_uuid(keyed_uuid(salt, b"artist:", id.as_uuid().as_bytes()));
    let r_id = |id: ReleaseId| ReleaseId::from_uuid(keyed_uuid(salt, b"release:", id.as_uuid().as_bytes()));
    let w_id = |w: u64| keyed_u64(salt, b"world:", &w.to_le_bytes());

    let utc_offset_min = ((src.utc_offset_min as f32 / 60.0).round() as i32) * 60;
    let offset_ms = i64::from(utc_offset_min) * 60_000;

    // Anchor relative timestamps to local Monday 00:00 of the earliest event
    // week (1970-01-01 was Thursday -> +3 days aligns Monday to 0 mod 7).
    let min_ts = src
        .events
        .iter()
        .map(|e| e.ts)
        .chain(src.like_times.iter().map(|(_, ts)| *ts))
        .chain(src.playlist_entries.iter().map(|(_, ts)| *ts))
        .min()
        .unwrap_or(0);
    let local_min = min_ts + offset_ms;
    let day_num = local_min.div_euclid(DAY_MS);
    let dow_mon0 = (day_num + 3).rem_euclid(7);
    let base_monday_local = (day_num - dow_mon0) * DAY_MS;
    let base_ts = base_monday_local - offset_ms;
    let shift = |ts: UnixMs| if ts == 0 { 0 } else { ts.saturating_sub(base_ts) };

    // Map raw artist tags strictly to coarse genre family canonical keywords so
    // zero custom/identifying tag strings leak while `genres(&parts)` matches.
    let mut artist_tags: HashMap<ArtistId, Vec<(String, f32)>> = HashMap::new();
    for (aid, tag, w) in &src.tags {
        artist_tags.entry(*aid).or_default().push((tag.clone(), *w));
    }
    let mut anon_tags: Vec<(ArtistId, String, f32)> = Vec::new();
    for (aid, list) in artist_tags {
        if let Some(fam) = nikgob_recs::mix_names::leading(&list)
            && let Some(canon) = family_canonical_tag(fam)
        {
            anon_tags.push((a_id(aid), canon.to_owned(), 1.0));
        }
    }

    let anon_types = SongTypes {
        by_track: src.types.by_track.iter().map(|(&id, st)| (t_id(id), *st)).collect(),
        artist_langs: HashMap::new(),
    };

    // Anonymize open-pool stream tracks: strip title, artists, album, isrc,
    // cover_url; replace RemoteId with keyed hex; remap `new_embeddings` keys.
    let emb_lookup: HashMap<&str, &(String, f32, Vec<i8>)> = src.new_embeddings.iter().map(|e| (e.0.as_str(), e)).collect();
    let mut anon_new: Vec<DNew> = Vec::with_capacity(src.new.len());
    let mut anon_new_emb: Vec<(String, f32, Vec<i8>)> = Vec::new();
    let mut seen_new_emb: HashSet<String> = HashSet::new();
    for d in &src.new {
        let old_key = stream_song_key(&d.track);
        let raw_rid = format!("{}:{}", d.track.id.service.as_str(), d.track.id.id);
        let anon_rid = format!("{:016x}", keyed_u64(salt, b"remote:", raw_rid.as_bytes()));
        let mut st = StreamTrack::new(RemoteId::new(d.track.id.service, anon_rid.clone()), format!("n:{anon_rid}"));
        st.duration_ms = round_ms_to_sec_u64(d.track.duration_ms);
        st.kind = d.track.kind;
        st.playable = d.track.playable;
        let new_key = stream_song_key(&st);
        if let Some((_, scale, q)) = emb_lookup.get(old_key.as_str())
            && seen_new_emb.insert(new_key.clone())
        {
            anon_new_emb.push((new_key, *scale, q.clone()));
        }
        anon_new.push(DNew {
            track: st,
            vector: d.vector.as_ref().map(|v| round_vec_1e4(v)),
            near: d.near.iter().map(|&id| t_id(id)).collect(),
            weight: (d.weight * 1e4).round() / 1e4,
            artist: d.artist.map(a_id),
        });
    }

    Dataset {
        name: "nkcal-anon".to_owned(),
        tracks: src
            .tracks
            .iter()
            .map(|t| DTrack {
                id: t_id(t.id),
                artists: t.artists.iter().map(|&a| a_id(a)).collect(),
                release: t.release.map(r_id),
                local: t.local,
                song: t.song.map(t_id),
                world: t.world.map(w_id),
                duration_ms: round_ms_to_sec(t.duration_ms),
                position: t.position,
                added_at: shift(t.added_at),
            })
            .collect(),
        aliases: src.aliases.iter().map(|&(a, b)| (t_id(a), t_id(b))).collect(),
        vectors: src.vectors.iter().map(|(id, v)| (t_id(*id), round_vec_1e4(v))).collect(),
        types: anon_types,
        events: src
            .events
            .iter()
            .map(|e| DPlay {
                track: t_id(e.track),
                ts: shift(e.ts),
                ..*e
            })
            .collect(),
        likes: src.likes.iter().map(|&id| t_id(id)).collect(),
        like_times: src.like_times.iter().map(|&(id, ts)| (t_id(id), shift(ts))).collect(),
        saved: src.saved.iter().map(|&id| t_id(id)).collect(),
        saved_elsewhere: src.saved_elsewhere.iter().map(|(id, arts)| (t_id(*id), arts.iter().map(|&a| a_id(a)).collect())).collect(),
        playlist_entries: src.playlist_entries.iter().map(|&(id, ts)| (t_id(id), shift(ts))).collect(),
        playlists: src.playlists.iter().map(|pl| pl.iter().map(|&id| t_id(id)).collect()).collect(),
        disliked_tracks: src.disliked_tracks.iter().map(|&id| t_id(id)).collect(),
        disliked_artists: src.disliked_artists.iter().map(|&id| a_id(id)).collect(),
        utc_offset_min,
        personal_graph: src.personal_graph,
        library_prior: src.library_prior,
        dislike_neighbours: src.dislike_neighbours,
        graph_tracks: src.graph_tracks.iter().map(|&(a, b, r, o, s)| (t_id(a), t_id(b), r, o, s)).collect(),
        graph_artists: src.graph_artists.iter().map(|&(a, b, r, o, s)| (a_id(a), a_id(b), r, o, s)).collect(),
        tags: anon_tags,
        popular: src.popular.iter().map(|&(id, r, o)| (t_id(id), r, o)).collect(),
        graph_outside_tracks: src
            .graph_outside_tracks
            .iter()
            .map(|&(id, out, w)| (t_id(id), keyed_u64(salt, b"out_t:", &out.to_le_bytes()) as u32, w))
            .collect(),
        graph_outside_artists: src
            .graph_outside_artists
            .iter()
            .map(|&(id, out, w)| (a_id(id), keyed_u64(salt, b"out_a:", &out.to_le_bytes()) as u32, w))
            .collect(),
        truth: src.truth.iter().map(|&(id, v)| (t_id(id), v)).collect(),
        new: anon_new,
        embeddings: src.embeddings.iter().map(|(id, s, q)| (t_id(*id), *s, q.clone())).collect(),
        sketches: src.sketches.iter().map(|(id, b)| (t_id(*id), b.clone())).collect(),
        new_embeddings: anon_new_emb,
    }
}

fn export_nkcal(src: &Dataset, path: &Path) -> Result<(usize, usize), String> {
    let salt = ephemeral_salt();
    let anon = anonymize_dataset(src, &salt);
    let bundle = NkcalBundle {
        schema_version: 1,
        app_version: env!("CARGO_PKG_VERSION").to_owned(),
        feature_version: nikgob_recs::FEATURE_VERSION,
        dataset: anon,
    };
    let json = serde_json::to_vec(&bundle).map_err(|e| format!("serialize nkcal: {e}"))?;

    // Built-in zero-PII self-check against non-trivial source strings.
    let json_text = String::from_utf8_lossy(&json);
    for d in src.new.iter().take(64) {
        if d.track.title.len() >= 8 && json_text.contains(&d.track.title) {
            return Err("PII check failed: source stream title leaked into nkcal export".to_owned());
        }
        if d.track.id.id.len() >= 8 && json_text.contains(&d.track.id.id) {
            return Err("PII check failed: source remote_id leaked into nkcal export".to_owned());
        }
    }

    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|e| format!("create dir {}: {e}", parent.display()))?;
    }
    let file = File::create(path).map_err(|e| format!("create {}: {e}", path.display()))?;
    let mut enc = GzEncoder::new(file, Compression::best());
    enc.write_all(&json).map_err(|e| format!("write gzip: {e}"))?;
    let file = enc.finish().map_err(|e| format!("finish gzip: {e}"))?;
    let gz_bytes = file.metadata().map(|m| m.len() as usize).unwrap_or(0);
    Ok((json.len(), gz_bytes))
}

fn load_nkcal(path: &Path) -> Result<Dataset, String> {
    let file = File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    let mut dec = GzDecoder::new(file);
    let mut raw = Vec::new();
    dec.read_to_end(&mut raw).map_err(|e| format!("gunzip {}: {e}", path.display()))?;
    if let Ok(bundle) = serde_json::from_slice::<NkcalBundle>(&raw) {
        Ok(bundle.dataset)
    } else {
        serde_json::from_slice::<Dataset>(&raw).map_err(|e| format!("parse {}: {e}", path.display()))
    }
}

// ---------------------------------------------------------------------------
// Sweep definitions, G1–G8 Release Gates, and Reporting
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize)]
struct ConfigSpec {
    id: String,
    grid: &'static str,
    model_ranking: bool,
    model_blend: f32,
    tuning: WaveTuning,
    parts_off: Vec<String>,
}

impl ConfigSpec {
    fn pull_baseline() -> Self {
        Self {
            id: "baseline_pull".to_owned(),
            grid: "A",
            model_ranking: false,
            model_blend: nikgob_recs::open_world::WAVE_MODEL_BLEND,
            tuning: WaveTuning::DEFAULT,
            parts_off: Vec::new(),
        }
    }

    fn apply(&self) {
        set_model_ranking(Some(self.model_ranking));
        set_model_blend(Some(self.model_blend));
        set_wave_tuning(Some(self.tuning));
        let off: Vec<Part> = self
            .parts_off
            .iter()
            .filter_map(|p| match p.as_str() {
                "works" => Some(Part::Works),
                "rest" => Some(Part::Rest),
                "probe" => Some(Part::Probe),
                "sequence" => Some(Part::Sequence),
                "rejected" => Some(Part::Rejected),
                "arrivals" => Some(Part::Arrivals),
                _ => None,
            })
            .collect();
        set_off(&off);
    }
}

fn reset_globals() {
    set_model_ranking(None);
    set_model_blend(None);
    set_wave_tuning(None);
    set_off(&[]);
}

#[derive(Clone, Debug, Serialize)]
struct GateCheck {
    name: &'static str,
    passed: bool,
    detail: String,
}

#[derive(Clone, Debug, Serialize)]
struct GateVerdict {
    all_passed: bool,
    passed_count: usize,
    total: usize,
    gates: Vec<GateCheck>,
}

fn rel_delta(val: f32, base: f32) -> f32 {
    if base.abs() < 1e-6 { 0.0 } else { (val - base) / base }
}

/// Evaluates all 8 quantitative release gates (G1–G8) for `cand` against `base`.
fn check_gates(base: &WaveEvalSummary, cand: &WaveEvalSummary, max_p95_ms: f32) -> GateVerdict {
    let q_fam_rel = rel_delta(cand.familiar.q_mean, base.familiar.q_mean);
    let q_bal_rel = rel_delta(cand.balance.q_mean, base.balance.q_mean);
    let q_fam_abs = cand.familiar.q_mean - base.familiar.q_mean;
    let q_bal_abs = cand.balance.q_mean - base.balance.q_mean;
    let g1 = (q_fam_rel >= 0.025 || q_fam_abs >= 0.015) && (q_bal_rel >= 0.025 || q_bal_abs >= 0.015);

    let g2 = cand.balance.prec_7d >= base.balance.prec_7d - 1e-4
        && cand.balance.session >= base.balance.session - 1e-4
        && cand.familiar.prec_7d >= base.familiar.prec_7d - 1e-4
        && cand.familiar.session >= base.familiar.session - 1e-4;

    let g3 = cand.balance.replay_skipped_lib <= base.balance.replay_skipped_lib + 1e-4
        && cand.familiar.replay_skipped_lib <= base.familiar.replay_skipped_lib + 1e-4
        && cand.balance.history_skip_rate <= base.balance.history_skip_rate + 1e-4;

    let g4 = cand.balance.skipped_sound_back_per_list <= base.balance.skipped_sound_back_per_list + 1e-4
        && cand.familiar.skipped_sound_back_per_list <= base.familiar.skipped_sound_back_per_list + 1e-4;

    let g5 = cand.balance.artists_per_pick >= base.balance.artists_per_pick - 0.02
        && cand.familiar.artists_per_pick >= base.familiar.artists_per_pick - 0.02
        && cand.balance.top_world_share <= base.balance.top_world_share + 0.03
        && cand.familiar.top_world_share <= base.familiar.top_world_share + 0.03
        && cand.balance.coverage >= 0.90 * base.balance.coverage
        && cand.familiar.coverage >= 0.90 * base.familiar.coverage;

    let g6 = cand.five_starts_jaccard_balance <= (base.five_starts_jaccard_balance + 0.05).min(0.55)
        && cand.five_starts_jaccard_familiar <= (base.five_starts_jaccard_familiar + 0.05).min(0.55);

    let g7 = cand.balance.mean_sound_step <= base.balance.mean_sound_step * 1.05 + 1e-4
        && cand.balance.jumps_rate <= base.balance.jumps_rate * 1.05 + 0.005;

    let worst_p95 = cand.familiar.extend3_p95_ms.max(cand.balance.extend3_p95_ms).max(cand.more.extend3_p95_ms);
    let g8 = worst_p95 <= max_p95_ms;

    let gates = vec![
        GateCheck {
            name: "G1_kept_taste",
            passed: g1,
            detail: format!("fam {:+.2}% ({:+.4}), bal {:+.2}% ({:+.4})", q_fam_rel * 100.0, q_fam_abs, q_bal_rel * 100.0, q_bal_abs),
        },
        GateCheck {
            name: "G2_prec_sess",
            passed: g2,
            detail: format!(
                "bal prec {:.3} (base {:.3}), sess {:.3} (base {:.3})",
                cand.balance.prec_7d, base.balance.prec_7d, cand.balance.session, base.balance.session
            ),
        },
        GateCheck {
            name: "G3_early_skips",
            passed: g3,
            detail: format!(
                "bal lib_skip {:.3} (base {:.3}), hist_skip {:.3} (base {:.3})",
                cand.balance.replay_skipped_lib, base.balance.replay_skipped_lib, cand.balance.history_skip_rate, base.balance.history_skip_rate
            ),
        },
        GateCheck {
            name: "G4_skip_bounce",
            passed: g4,
            detail: format!(
                "bal {:.3} (base {:.3}), fam {:.3} (base {:.3})",
                cand.balance.skipped_sound_back_per_list, base.balance.skipped_sound_back_per_list,
                cand.familiar.skipped_sound_back_per_list, base.familiar.skipped_sound_back_per_list
            ),
        },
        GateCheck {
            name: "G5_diversity_cov",
            passed: g5,
            detail: format!(
                "bal art {:.3} (base {:.3}), topW {:.3} (base {:.3}), cov {:.3} (base {:.3})",
                cand.balance.artists_per_pick, base.balance.artists_per_pick,
                cand.balance.top_world_share, base.balance.top_world_share,
                cand.balance.coverage, base.balance.coverage
            ),
        },
        GateCheck {
            name: "G6_restart_jaccard",
            passed: g6,
            detail: format!(
                "bal {:.3} (base {:.3}), fam {:.3} (base {:.3})",
                cand.five_starts_jaccard_balance, base.five_starts_jaccard_balance,
                cand.five_starts_jaccard_familiar, base.five_starts_jaccard_familiar
            ),
        },
        GateCheck {
            name: "G7_sound_flow",
            passed: g7,
            detail: format!(
                "step {:.3} (base {:.3}), jumps {:.3} (base {:.3})",
                cand.balance.mean_sound_step, base.balance.mean_sound_step,
                cand.balance.jumps_rate, base.balance.jumps_rate
            ),
        },
        GateCheck {
            name: "G8_latency_p95",
            passed: g8,
            detail: format!("worst_p95 {:.2} ms (limit {:.1} ms)", worst_p95, max_p95_ms),
        },
    ];
    let passed_count = gates.iter().filter(|g| g.passed).count();
    let total = gates.len();
    GateVerdict { all_passed: passed_count == total, passed_count, total, gates }
}

#[derive(Clone, Debug, Serialize)]
struct SweepRow {
    config: ConfigSpec,
    summary: WaveEvalSummary,
    gates: GateVerdict,
    eval_ms: f32,
}

#[derive(Clone, Debug, Serialize)]
struct ReplaySplitRow {
    split: String,
    model: String,
    n: usize,
    hit1: f32,
    hit10: f32,
    hit50: f32,
    mrr: f32,
    ndcg10: f32,
}

#[derive(Clone, Debug, Serialize)]
struct ReplaySummaryJson {
    splits: Vec<ReplaySplitRow>,
    skip_auc: Option<f32>,
    skip_auc_affinity: Option<f32>,
    skip_auc_history: Option<f32>,
    skip_test: usize,
    coverage: f32,
    cand_recall: f32,
    next_seen: u32,
    skip_seen: u32,
    learned_next_weights: Vec<(String, f32)>,
    negative_next_weights: Vec<(String, f32)>,
}

fn summarize_replay(r: &ReplayReport) -> ReplaySummaryJson {
    let mut splits = Vec::new();
    for split in ["all", "free", "listened", "listened_free", "listened:second_half"] {
        for model in ["phase1_affinity", "hand", "learned"] {
            let h: Hits = r.get(split, model);
            if h.n > 0 {
                splits.push(ReplaySplitRow {
                    split: split.to_owned(),
                    model: model.to_owned(),
                    n: h.n,
                    hit1: h.hit1,
                    hit10: h.hit10,
                    hit50: h.hit50,
                    mrr: h.mrr,
                    ndcg10: h.ndcg10,
                });
            }
        }
    }
    let learned_next_weights: Vec<(String, f32)> = FEATURES.iter().zip(r.weights.next.w).map(|(n, w)| ((*n).to_owned(), w)).collect();
    let negative_next_weights: Vec<(String, f32)> = learned_next_weights.iter().filter(|(_, w)| *w < 0.0).cloned().collect();
    ReplaySummaryJson {
        splits,
        skip_auc: r.skip_auc,
        skip_auc_affinity: r.skip_auc_affinity,
        skip_auc_history: r.skip_auc_history,
        skip_test: r.skip_test,
        coverage: r.coverage,
        cand_recall: r.cand_recall,
        next_seen: r.weights.next.seen,
        skip_seen: r.weights.skip.seen,
        learned_next_weights,
        negative_next_weights,
    }
}

#[derive(Clone, Debug, Serialize)]
struct SyntheticCohortRow {
    kind: String,
    baseline_q_bal: f32,
    cand_id: String,
    cand_q_bal: f32,
    q_delta_pct: f32,
    cand_lib_skip: f32,
    base_lib_skip: f32,
    truth_base: Option<f32>,
    truth_cand: Option<f32>,
    p95_ms: f32,
}

#[derive(Clone, Debug, Serialize)]
struct FullReport {
    dataset_name: String,
    tracks: usize,
    events: usize,
    starts: usize,
    days: f32,
    moments: usize,
    mornings: usize,
    wave_len: usize,
    seeds: usize,
    full_build_ms: f32,
    replay: ReplaySummaryJson,
    rows: Vec<SweepRow>,
    synthetic_check: Vec<SyntheticCohortRow>,
    recommendation: String,
}

fn eval_spec(cache: &WaveCalCache, parts: &Parts, spec: ConfigSpec, base: Option<&WaveEvalSummary>, wave_len: usize, seeds: usize, max_p95_ms: f32) -> SweepRow {
    spec.apply();
    let t0 = Instant::now();
    let summary = cache.evaluate_wave(parts, wave_len, seeds);
    let eval_ms = t0.elapsed().as_secs_f32() * 1e3;
    reset_globals();
    let gates = check_gates(base.unwrap_or(&summary), &summary, max_p95_ms);
    SweepRow { config: spec, summary, gates, eval_ms }
}

fn grid_a_specs() -> Vec<ConfigSpec> {
    let mut out = vec![ConfigSpec::pull_baseline()];
    for &blend in &[0.10f32, 0.20, 0.30, 0.35, 0.50, 0.75, 1.00] {
        for guard in [false, true] {
            let tag = if guard { "guard" } else { "raw" };
            out.push(ConfigSpec {
                id: format!("model_b{blend:.2}_{tag}"),
                grid: "A",
                model_ranking: true,
                model_blend: blend,
                tuning: WaveTuning { guard_liked: guard, guard_sess_co: guard, ..WaveTuning::DEFAULT },
                parts_off: Vec::new(),
            });
        }
    }
    // Ablation: HAND prior weights vs learned weights at blend=0.35.
    out.push(ConfigSpec {
        id: "model_b0.35_hand".to_owned(),
        grid: "A",
        model_ranking: true,
        model_blend: 0.35,
        tuning: WaveTuning { use_hand_next: true, ..WaveTuning::DEFAULT },
        parts_off: Vec::new(),
    });
    out
}

fn grid_b_specs(best_model: &ConfigSpec) -> Vec<ConfigSpec> {
    let mut out = Vec::new();
    let bt = best_model.tuning;
    let m_push = |out: &mut Vec<ConfigSpec>, id: String, tuning: WaveTuning| {
        out.push(ConfigSpec { id, grid: "B", model_ranking: true, model_blend: best_model.model_blend, tuning, parts_off: Vec::new() });
    };
    for &sv in &[1.0f32, 2.2] {
        m_push(&mut out, format!("m_skipv_{sv:.1}"), WaveTuning { skip_value: sv, ..bt });
    }
    for &cool in &[0.2f32, 0.7] {
        m_push(&mut out, format!("m_cool_{cool:.1}"), WaveTuning { cool, ..bt });
    }
    for &fat in &[2.0f32, 4.5] {
        m_push(&mut out, format!("m_artfat_{fat:.1}"), WaveTuning { model_artist_fatigue: fat, ..bt });
    }
    for &sa in &[1.0f32, 2.0] {
        m_push(&mut out, format!("m_skipart_{sa:.1}"), WaveTuning { model_skip_artist: sa, ..bt });
    }
    for &jit in &[0.15f32, 0.30] {
        m_push(&mut out, format!("m_jitter_{jit:.2}"), WaveTuning { wave_jitter: jit, ..bt });
    }

    // Pull-path fallback refinements.
    let p_push = |out: &mut Vec<ConfigSpec>, id: String, tuning: WaveTuning| {
        out.push(ConfigSpec {
            id,
            grid: "B",
            model_ranking: false,
            model_blend: nikgob_recs::open_world::WAVE_MODEL_BLEND,
            tuning,
            parts_off: Vec::new(),
        });
    };
    for &sw in &[0.20f32, 0.45] {
        p_push(&mut out, format!("pull_skipw_{sw:.2}"), WaveTuning { pull_skip_weight: sw, ..WaveTuning::DEFAULT });
    }
    for &np in &[0.45f32, 0.70] {
        p_push(&mut out, format!("pull_push_{np:.2}"), WaveTuning { new_push_lib: np, ..WaveTuning::DEFAULT });
    }
    for &wp in &[0.75f32, 1.40] {
        p_push(&mut out, format!("pull_worn_{wp:.2}"), WaveTuning { worn_pull: wp, ..WaveTuning::DEFAULT });
    }
    for &fe in &[0.20f32, 0.45] {
        p_push(&mut out, format!("pull_fatextra_{fe:.2}"), WaveTuning { artist_fatigue_extra: fe, ..WaveTuning::DEFAULT });
    }
    out
}

fn grid_c_specs(best_overall: &ConfigSpec) -> Vec<ConfigSpec> {
    let mut out = Vec::new();
    for part in ["probe", "rejected", "rest", "sequence", "works"] {
        out.push(ConfigSpec {
            id: format!("ablate_no_{part}"),
            grid: "C",
            model_ranking: best_overall.model_ranking,
            model_blend: best_overall.model_blend,
            tuning: best_overall.tuning,
            parts_off: vec![part.to_owned()],
        });
    }
    out
}

fn format_markdown(report: &FullReport) -> String {
    let mut md = String::new();
    md += &format!(
        "# «Моя волна» Offline Calibration Results (`{}`)\n\n\
         - **Catalog / History:** {} tracks, {} events, {} starts over {:.1} days\n\
         - **Evaluation window:** {} causal 2nd-half moments × {} picks, {} mornings × {} restart seeds (full model build: {:.1} ms)\n\n",
        report.dataset_name,
        report.tracks,
        report.events,
        report.starts,
        report.days,
        report.moments,
        report.wave_len,
        report.mornings,
        report.seeds,
        report.full_build_ms
    );

    md += "## Stage 0 — Leak-Free Causal Prequential Replay\n\n";
    md += "| Split | Model | n | hit@1 | hit@10 | hit@50 | MRR | NDCG@10 |\n";
    md += "| :--- | :--- | ---: | ---: | ---: | ---: | ---: | ---: |\n";
    for s in &report.replay.splits {
        md += &format!(
            "| `{}` | `{}` | {} | {:.3} | {:.3} | {:.3} | {:.3} | {:.3} |\n",
            s.split, s.model, s.n, s.hit1, s.hit10, s.hit50, s.mrr, s.ndcg10
        );
    }
    md += &format!(
        "\n- **Early-skip ROC-AUC (`n={}`):** model `{:.3}` vs history `{:.3}` vs affinity `{:.3}`\n\
         - **Candidate recall:** `{:.3}`, **top-10 coverage:** `{:.3}`, **seen:** `next={}` / `skip={}`\n",
        report.replay.skip_test,
        report.replay.skip_auc.unwrap_or(0.0),
        report.replay.skip_auc_history.unwrap_or(0.0),
        report.replay.skip_auc_affinity.unwrap_or(0.0),
        report.replay.cand_recall,
        report.replay.coverage,
        report.replay.next_seen,
        report.replay.skip_seen
    );
    if !report.replay.negative_next_weights.is_empty() {
        let neg: Vec<String> = report.replay.negative_next_weights.iter().map(|(k, v)| format!("`{k}={v:+.3}`")).collect();
        md += &format!("- **Negative learned `next.w` weights:** {}\n", neg.join(", "));
    }

    md += "\n## Stage 2 — Grids A / B / C Sweep (`Balance` & `Familiar`)\n\n";
    md += "| Grid | Config | Gates | Q (Bal) | Q (Fam) | prec@7d | sess | lib_skip | hist_skip | bounce | art/pick | topW | cov | Jaccard | step | p95 ms |\n";
    md += "| :---: | :--- | :---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |\n";
    for r in &report.rows {
        let b: &WaveNoveltyMetrics = &r.summary.balance;
        let f: &WaveNoveltyMetrics = &r.summary.familiar;
        let p95 = b.extend3_p95_ms.max(f.extend3_p95_ms).max(r.summary.more.extend3_p95_ms);
        let gate_str = if r.config.id == "baseline_pull" {
            "BASE".to_owned()
        } else {
            format!("{}/{}", r.gates.passed_count, r.gates.total)
        };
        md += &format!(
            "| {} | `{}` | {} | {:.4} | {:.4} | {:.3} | {:.3} | {:.3} | {:.3} | {:.3} | {:.3} | {:.3} | {:.3} | {:.3} | {:.3} | {:.2} |\n",
            r.config.grid,
            r.config.id,
            gate_str,
            b.q_mean,
            f.q_mean,
            b.prec_7d,
            b.session,
            b.replay_skipped_lib,
            b.history_skip_rate,
            b.skipped_sound_back_per_list,
            b.artists_per_pick,
            b.top_world_share,
            b.coverage,
            r.summary.five_starts_jaccard_balance,
            b.mean_sound_step,
            p95
        );
    }

    if let Some(base) = report.rows.first() {
        let s = &base.summary.sessions;
        md += &format!(
            "\n- **Baseline Bandit (`wave_session`, n={}):** clusters `{:.1}`, moved `{:.3}` after `{:.2}` skips (rejected `{}`, missed `{}`, not-now `{}`)\n",
            s.sessions, s.clusters, s.skips_moved, s.skips_to_move, s.verdicts[0], s.verdicts[1], s.verdicts[2]
        );
    }

    // Detail gate breakdown for top model candidate.
    if let Some(best_m) = report
        .rows
        .iter()
        .filter(|r| r.config.model_ranking)
        .max_by(|a, b| a.gates.passed_count.cmp(&b.gates.passed_count).then(a.summary.balance.q_mean.total_cmp(&b.summary.balance.q_mean)))
    {
        md += &format!("\n### Top Model Candidate Gate Breakdown (`{}` — {}/{})\n\n", best_m.config.id, best_m.gates.passed_count, best_m.gates.total);
        for g in &best_m.gates.gates {
            let mark = if g.passed { "PASS" } else { "FAIL" };
            md += &format!("- **[{mark}] `{}`:** {}\n", g.name, g.detail);
        }
    }

    if !report.synthetic_check.is_empty() {
        md += "\n## Stage 4 — Synthetic Cohort Cross-Check\n\n";
        md += "| Cohort | Candidate | Q Base | Q Cand | ΔQ | Skip Base | Skip Cand | Truth Base | Truth Cand | p95 ms |\n";
        md += "| :--- | :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |\n";
        for s in &report.synthetic_check {
            md += &format!(
                "| {} | `{}` | {:.4} | {:.4} | {:+.2}% | {:.3} | {:.3} | {:.3} | {:.3} | {:.2} |\n",
                s.kind,
                s.cand_id,
                s.baseline_q_bal,
                s.cand_q_bal,
                s.q_delta_pct,
                s.base_lib_skip,
                s.cand_lib_skip,
                s.truth_base.unwrap_or(0.0),
                s.truth_cand.unwrap_or(0.0),
                s.p95_ms
            );
        }
    }

    md += &format!("\n## Decision\n\n{}\n", report.recommendation);
    md
}

fn run_calibration(dataset: &Dataset, cli: &Cli) -> FullReport {
    let parts: Parts = dataset.parts();
    eprintln!("stage 0: running leak-free causal prequential replay...");
    let rep = replay(&parts.catalog, &parts.input, parts.model_input());
    let replay_json = summarize_replay(&rep);

    eprintln!("stage 1: building cached causal snapshots ({} moments, {} mornings)...", cli.moments, cli.mornings);
    let t_cache = Instant::now();
    let cache = WaveCalCache::build(&parts, cli.moments, cli.mornings, WEEK_MS);
    eprintln!(
        "stage 1: ready in {:.2}s ({} moments, {} mornings)",
        t_cache.elapsed().as_secs_f32(),
        cache.moments_len(),
        cache.mornings_len()
    );

    let max_p95_ms = 15.0f32;
    let mut rows: Vec<SweepRow> = Vec::new();

    // Grid A
    let specs_a = grid_a_specs();
    let base_row = eval_spec(&cache, &parts, specs_a[0].clone(), None, cli.wave_len, cli.seeds, max_p95_ms);
    let base_summary = base_row.summary.clone();
    rows.push(base_row);
    for spec in specs_a.into_iter().skip(1) {
        rows.push(eval_spec(&cache, &parts, spec, Some(&base_summary), cli.wave_len, cli.seeds, max_p95_ms));
    }

    // Pick best Grid A model candidate for Grid B refinement.
    let best_a_model = rows
        .iter()
        .filter(|r| r.config.model_ranking)
        .max_by(|a, b| {
            a.gates
                .passed_count
                .cmp(&b.gates.passed_count)
                .then((a.summary.balance.q_mean + a.summary.familiar.q_mean).total_cmp(&(b.summary.balance.q_mean + b.summary.familiar.q_mean)))
        })
        .map(|r| r.config.clone())
        .unwrap_or_else(ConfigSpec::pull_baseline);

    // Grid B
    for spec in grid_b_specs(&best_a_model) {
        rows.push(eval_spec(&cache, &parts, spec, Some(&base_summary), cli.wave_len, cli.seeds, max_p95_ms));
    }

    // Pick best passing model candidate, else best overall candidate, for Grid C ablations.
    let best_passing_model = rows
        .iter()
        .filter(|r| r.config.model_ranking && r.gates.all_passed)
        .max_by(|a, b| (a.summary.balance.q_mean + a.summary.familiar.q_mean).total_cmp(&(b.summary.balance.q_mean + b.summary.familiar.q_mean)))
        .cloned();
    let best_model_any = rows
        .iter()
        .filter(|r| r.config.model_ranking)
        .max_by(|a, b| {
            a.gates
                .passed_count
                .cmp(&b.gates.passed_count)
                .then((a.summary.balance.q_mean + a.summary.familiar.q_mean).total_cmp(&(b.summary.balance.q_mean + b.summary.familiar.q_mean)))
        })
        .cloned();

    let c_target = best_passing_model.as_ref().or(best_model_any.as_ref()).map(|r| &r.config).unwrap_or(&rows[0].config).clone();
    for spec in grid_c_specs(&c_target) {
        rows.push(eval_spec(&cache, &parts, spec, Some(&base_summary), cli.wave_len, cli.seeds, max_p95_ms));
    }

    // Stage 4: Synthetic Cohort Cross-Check.
    let mut synthetic_check = Vec::new();
    if !cli.skip_synthetic {
        let mut check_cands: Vec<ConfigSpec> = Vec::new();
        if let Some(m) = best_passing_model.as_ref().or(best_model_any.as_ref()) {
            check_cands.push(m.config.clone());
            // Also test cold-start safety gate `min_model_seen = 100`.
            let mut gated = m.config.clone();
            gated.id = format!("{}_seen100", gated.id);
            gated.tuning.min_model_seen = 100;
            check_cands.push(gated);
        }
        if let Some(best_pull) = rows
            .iter()
            .filter(|r| !r.config.model_ranking && r.config.grid == "B")
            .max_by(|a, b| {
                a.gates
                    .passed_count
                    .cmp(&b.gates.passed_count)
                    .then((a.summary.balance.q_mean + a.summary.familiar.q_mean).total_cmp(&(b.summary.balance.q_mean + b.summary.familiar.q_mean)))
            })
        {
            check_cands.push(best_pull.config.clone());
        }

        for kind in synthetic::Kind::ALL {
            if kind == synthetic::Kind::Big && !cli.include_big {
                continue;
            }
            let syn_d = synthetic::user(kind, 7);
            let syn_p = syn_d.parts();
            let (m_n, d_n) = if kind == synthetic::Kind::Big { (8, 2) } else { (30, 6) };
            let syn_cache = WaveCalCache::build(&syn_p, m_n, d_n, WEEK_MS);
            let syn_base = eval_spec(&syn_cache, &syn_p, ConfigSpec::pull_baseline(), None, 10, 3, 60.0);
            for cand in &check_cands {
                let syn_row = eval_spec(&syn_cache, &syn_p, cand.clone(), Some(&syn_base.summary), 10, 3, 60.0);
                let p95 = syn_row.summary.balance.extend3_p95_ms.max(syn_row.summary.familiar.extend3_p95_ms);
                synthetic_check.push(SyntheticCohortRow {
                    kind: kind.name().to_owned(),
                    baseline_q_bal: syn_base.summary.balance.q_mean,
                    cand_id: cand.id.clone(),
                    cand_q_bal: syn_row.summary.balance.q_mean,
                    q_delta_pct: rel_delta(syn_row.summary.balance.q_mean, syn_base.summary.balance.q_mean) * 100.0,
                    cand_lib_skip: syn_row.summary.balance.replay_skipped_lib,
                    base_lib_skip: syn_base.summary.balance.replay_skipped_lib,
                    truth_base: syn_base.summary.balance.truth,
                    truth_cand: syn_row.summary.balance.truth,
                    p95_ms: p95,
                });
            }
        }
    }

    let recommendation = match best_passing_model {
        Some(win) => format!(
            "**PASS — Ready to flip `WAVE_MODEL_RANKING = true`** with config `{}` (blend `{:.2}`, guard_liked `{}`, guard_sess_co `{}`). Passed all {}/{} release gates on real listening history.",
            win.config.id, win.config.model_blend, win.config.tuning.guard_liked, win.config.tuning.guard_sess_co, win.gates.passed_count, win.gates.total
        ),
        None => {
            let best_desc = best_model_any
                .as_ref()
                .map(|m| {
                    let failed: Vec<&str> = m.gates.gates.iter().filter(|g| !g.passed).map(|g| g.name).collect();
                    format!("best model candidate `{}` passed {}/{} gates (failed: {})", m.config.id, m.gates.passed_count, m.gates.total, failed.join(", "))
                })
                .unwrap_or_else(|| "no model candidate evaluated".to_owned());
            format!(
                "**HOLD — Keep `WAVE_MODEL_RANKING = false`** ({best_desc}). Inspect Grid B pull-path candidates and failing gate details above before flipping."
            )
        }
    };

    FullReport {
        dataset_name: dataset.name.clone(),
        tracks: cache.tracks(),
        events: cache.events(),
        starts: cache.starts(),
        days: cache.days(),
        moments: cache.moments_len(),
        mornings: cache.mornings_len(),
        wave_len: cli.wave_len,
        seeds: cli.seeds,
        full_build_ms: cache.build_ms(),
        replay: replay_json,
        rows,
        synthetic_check,
        recommendation,
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = parse_cli().map_err(|e| format!("CLI error: {e}"))?;

    let dataset = if cli.synthetic_only {
        synthetic::user(synthetic::Kind::Omnivore, 7)
    } else if let Some(ref nkcal_path) = cli.nkcal_in {
        eprintln!("loading anonymized bundle: {}", nkcal_path.display());
        load_nkcal(nkcal_path)?
    } else {
        let (def_db, def_prefs) = default_live_paths();
        let db_path = cli.db.clone().unwrap_or(def_db);
        let prefs_path = cli.prefs.clone().unwrap_or_else(|| {
            db_path
                .parent()
                .and_then(|d| d.parent())
                .map(|root| root.join("config").join("prefs.json"))
                .filter(|p| p.exists())
                .unwrap_or(def_prefs)
        });
        let prefs = load_prefs(&prefs_path);
        snapshot_dataset_from_sqlite(&db_path, &prefs)?
    };

    if let Some(ref out_nkcal) = cli.export_nkcal {
        let (raw_len, gz_len) = export_nkcal(&dataset, out_nkcal)?;
        eprintln!(
            "nkcal: exported zero-PII bundle -> {} ({} bytes raw JSON -> {} bytes gzip, {:.1}x)",
            out_nkcal.display(),
            raw_len,
            gz_len,
            raw_len as f32 / gz_len.max(1) as f32
        );
    }

    let report = run_calibration(&dataset, &cli);
    let md = format_markdown(&report);
    println!("{md}");

    if let Some(ref out_json) = cli.out_json {
        if let Some(parent) = out_json.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }
        fs::write(out_json, serde_json::to_string_pretty(&report)?)?;
        eprintln!("wrote JSON report -> {}", out_json.display());
    }
    if let Some(ref out_md) = cli.out_md {
        if let Some(parent) = out_md.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }
        fs::write(out_md, &md)?;
        eprintln!("wrote Markdown report -> {}", out_md.display());
    }

    reset_globals();
    Ok(())
}
