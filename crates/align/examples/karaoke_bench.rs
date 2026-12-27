//! Standalone karaoke vocal-separation test bench (isolated dev example).
//!
//! Decodes input tracks to 44.1 kHz stereo, separates vocals using:
//!   1. `Mid-Side` (instant bass-preserving center cancel, 0 MB AI)
//!   2. `Kim Vocal 2` (MDX-Net)
//!   3. `Mel-Band RoFormer` (deep vocal model)
//! and writes sample-aligned `*_inst.wav` + `*_vocals.wav` stems plus metadata,
//! cover art, and adjacent `.ttml`/`.lrc` lyrics into an output directory.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use nikgob_align::audio::{self, Audio};
use nikgob_align::catalog::{Catalog, ModelId};
use nikgob_align::engine::{self, Device, Model};
use nikgob_align::separate::{self, KIM_VOCAL_2, ROFORMER_CHUNK};
use serde::Serialize;

const ROFORMER_VRAM_MIN: u64 = 5_500 << 20;
const ROFORMER_OVERLAP_VRAM: u64 = 7_300 << 20;

#[derive(Serialize)]
struct ModelReport {
    id: &'static str,
    name: &'static str,
    device: String,
    elapsed_s: f64,
    overlap: bool,
    inst: String,
    vocals: String,
    vocal_rms_db: f32,
    inst_rms_db: f32,
}

#[derive(Serialize)]
struct TrackReport {
    id: String,
    title: String,
    artist: String,
    duration_s: f64,
    sample_rate: u32,
    has_cover: bool,
    lyrics_file: Option<String>,
    vram_free_mb: Option<u64>,
    models: Vec<ModelReport>,
}

fn default_models_dir() -> PathBuf {
    let appdata = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    appdata.join("nikgob").join("music.nikgob").join("data").join("models")
}

fn write_wav(path: &Path, audio: &Audio) -> Result<(), Box<dyn std::error::Error>> {
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: audio.rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut w = hound::WavWriter::create(path, spec)?;
    let n = audio.frames();
    let l = &audio.channels[0];
    let r = if audio.channels.len() > 1 { &audio.channels[1] } else { &audio.channels[0] };
    for i in 0..n {
        let sl = (l[i].clamp(-1.0, 1.0) * 32767.0).round() as i16;
        let sr = (r[i].clamp(-1.0, 1.0) * 32767.0).round() as i16;
        w.write_sample(sl)?;
        w.write_sample(sr)?;
    }
    w.finalize()?;
    Ok(())
}

fn subtract(mix: &Audio, vocals: &Audio) -> Audio {
    let n = mix.frames().min(vocals.frames());
    let mut channels = Vec::with_capacity(2);
    for c in 0..2 {
        let m = &mix.channels[c.min(mix.channels.len() - 1)];
        let v = &vocals.channels[c.min(vocals.channels.len() - 1)];
        let inst: Vec<f32> = (0..n).map(|i| (m[i] - v[i]).clamp(-1.0, 1.0)).collect();
        channels.push(inst);
    }
    Audio { rate: mix.rate, channels }
}

fn rms_db(audio: &Audio) -> f32 {
    let n = audio.frames();
    if n == 0 || audio.channels.is_empty() {
        return -120.0;
    }
    let mut sum = 0.0f64;
    for ch in &audio.channels {
        for &s in ch {
            sum += f64::from(s) * f64::from(s);
        }
    }
    let rms = (sum / (n * audio.channels.len()) as f64).sqrt();
    if rms <= 1e-6 { -120.0 } else { (20.0 * rms.log10()) as f32 }
}

/// Fast zero-AI vocal attenuation: keeps mono bass (< 180 Hz) intact and
/// cancels centered mid-band content, leaving stereo sides + low end.
fn mid_side_bass_preserve(mix: &Audio) -> (Audio, Audio) {
    let n = mix.frames();
    let l = &mix.channels[0];
    let r = &mix.channels[1];
    let dt = 1.0 / mix.rate as f32;
    let rc = 1.0 / (std::f32::consts::TAU * 180.0);
    let alpha = dt / (rc + dt);

    let mut inst_l = vec![0.0f32; n];
    let mut inst_r = vec![0.0f32; n];
    let mut voc_l = vec![0.0f32; n];
    let mut voc_r = vec![0.0f32; n];
    let mut lp = 0.0f32;

    for i in 0..n {
        let mid = 0.5 * (l[i] + r[i]);
        let side = 0.5 * (l[i] - r[i]);
        lp += alpha * (mid - lp);
        let il = (lp + side).clamp(-1.0, 1.0);
        let ir = (lp - side).clamp(-1.0, 1.0);
        inst_l[i] = il;
        inst_r[i] = ir;
        voc_l[i] = (l[i] - il).clamp(-1.0, 1.0);
        voc_r[i] = (r[i] - ir).clamp(-1.0, 1.0);
    }

    (
        Audio { rate: mix.rate, channels: vec![inst_l, inst_r] },
        Audio { rate: mix.rate, channels: vec![voc_l, voc_r] },
    )
}

fn slug_for(path: &Path) -> String {
    use std::hash::{Hash, Hasher};
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("track");
    let mut h = std::collections::hash_map::DefaultHasher::new();
    path.to_string_lossy().hash(&mut h);
    let hash = h.finish() & 0xffff_ffff;
    let ascii: String = stem
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' })
        .collect();
    let compact: String = ascii
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    if compact.is_empty() {
        format!("track-{hash:08x}")
    } else {
        let short: String = compact.chars().take(32).collect();
        format!("{short}-{hash:08x}")
    }
}

fn guess_artist_title(path: &Path) -> (String, String) {
    let raw_title = path.file_stem().and_then(|s| s.to_str()).unwrap_or("Track").to_owned();
    let title = raw_title
        .split_once(" - ")
        .filter(|(p, _)| p.chars().all(|c| c.is_ascii_digit() || c == '-'))
        .map_or(raw_title.clone(), |(_, rest)| rest.to_owned());
    let artist = path
        .parent()
        .and_then(|album| album.parent())
        .and_then(|a| a.file_name())
        .and_then(|s| s.to_str())
        .filter(|s| !s.eq_ignore_ascii_case("uploads") && !s.eq_ignore_ascii_case("music"))
        .unwrap_or("Local Track")
        .to_owned();
    (artist, title)
}

fn copy_adjacent_lyrics(audio_path: &Path, dst_dir: &Path) -> Option<String> {
    for ext in ["ttml", "lrc"] {
        let cand = audio_path.with_extension(ext);
        if cand.is_file() {
            let name = format!("lyrics.{ext}");
            if fs::copy(&cand, dst_dir.join(&name)).is_ok() {
                return Some(name);
            }
        }
    }
    None
}

fn copy_adjacent_cover(audio_path: &Path, dst_dir: &Path) -> bool {
    let Some(dir) = audio_path.parent() else { return false };
    for name in ["cover.jpg", "cover.jpeg", "cover.png"] {
        let cand = dir.join(name);
        if cand.is_file() && fs::copy(&cand, dst_dir.join("cover.jpg")).is_ok() {
            return true;
        }
    }
    false
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let mut models_dir = default_models_dir();
    let mut out_dir = PathBuf::from("karaoke-bench-out");
    let mut force_overlap = false;
    let mut skip_roformer = false;
    let mut skip_kim = false;
    let mut inputs: Vec<PathBuf> = Vec::new();

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--models" => {
                models_dir = PathBuf::from(args.next().ok_or("missing --models value")?);
            }
            "--out" => {
                out_dir = PathBuf::from(args.next().ok_or("missing --out value")?);
            }
            "--overlap" => force_overlap = true,
            "--skip-roformer" => skip_roformer = true,
            "--skip-kim" => skip_kim = true,
            _ => inputs.push(PathBuf::from(arg)),
        }
    }

    if inputs.is_empty() {
        eprintln!("Usage: karaoke_bench [--models DIR] [--out DIR] [--overlap] <audio1> [audio2 ...]");
        std::process::exit(2);
    }

    let catalog = Catalog::new(&models_dir);
    let rt_dir = catalog.path(ModelId::Runtime);
    eprintln!("Loading ONNX Runtime from {} ...", rt_dir.display());
    engine::load_runtime(&rt_dir)?;

    let vram_free = engine::card_free();
    eprintln!(
        "GPU free VRAM: {}",
        vram_free.map_or_else(|| "unknown".into(), |b| format!("{} MiB", b >> 20))
    );

    let tracks_root = out_dir.join("tracks");
    fs::create_dir_all(&tracks_root)?;

    for input in &inputs {
        let t_total = Instant::now();
        let slug = slug_for(input);
        let dir = tracks_root.join(&slug);
        fs::create_dir_all(&dir)?;

        let (artist, title) = guess_artist_title(input);
        eprintln!("\n=== Processing: {} - {} ({}) ===", artist, title, input.display());

        let mix = audio::decode_for(input, separate::RATE, 2)?.stereo();
        let duration_s = f64::from(mix.secs());
        eprintln!("Decoded: {:.1}s @ {} Hz stereo", duration_s, mix.rate);

        let has_cover = copy_adjacent_cover(input, &dir);
        let lyrics_file = copy_adjacent_lyrics(input, &dir);

        let mut models = Vec::new();

        // 1. Instant Mid-Side (0 MB AI baseline)
        {
            let t0 = Instant::now();
            let (inst, voc) = mid_side_bass_preserve(&mix);
            let elapsed_s = t0.elapsed().as_secs_f64();
            write_wav(&dir.join("midside_inst.wav"), &inst)?;
            write_wav(&dir.join("midside_vocals.wav"), &voc)?;
            models.push(ModelReport {
                id: "midside",
                name: "Mid-Side (без ИИ)",
                device: "CPU".into(),
                elapsed_s,
                overlap: false,
                inst: "midside_inst.wav".into(),
                vocals: "midside_vocals.wav".into(),
                vocal_rms_db: rms_db(&voc),
                inst_rms_db: rms_db(&inst),
            });
            eprintln!("  [midside] done in {:.2}s", elapsed_s);
        }

        // 2. Kim Vocal 2 (MDX-Net)
        if !skip_kim && catalog.ready(ModelId::Separator) {
            let file = catalog.file(ModelId::Separator, "Kim_Vocal_2.onnx");
            let t0 = Instant::now();
            let mut model = Model::load(&file, Device::Gpu, 4)?;
            let dev = format!("{:?}", model.device);
            let vocals = separate::vocals(&mut model, KIM_VOCAL_2, mix.clone(), &mut |p| {
                eprint!("\r  [kim-vocal-2 / {}] {:3.0}%", dev, p * 100.0);
                true
            })?;
            drop(model);
            let elapsed_s = t0.elapsed().as_secs_f64();
            eprintln!("\r  [kim-vocal-2 / {}] done in {:.2}s ({:.1}x realtime)", dev, elapsed_s, duration_s / elapsed_s.max(0.01));

            let inst = subtract(&mix, &vocals);
            write_wav(&dir.join("kim_inst.wav"), &inst)?;
            write_wav(&dir.join("kim_vocals.wav"), &vocals)?;
            models.push(ModelReport {
                id: "kim",
                name: "Kim Vocal 2 (MDX-Net)",
                device: dev,
                elapsed_s,
                overlap: false,
                inst: "kim_inst.wav".into(),
                vocals: "kim_vocals.wav".into(),
                vocal_rms_db: rms_db(&vocals),
                inst_rms_db: rms_db(&inst),
            });
        }

        // 3. Mel-Band RoFormer (deep model)
        if !skip_roformer && catalog.ready(ModelId::SeparatorDeep) {
            let free = engine::card_free();
            let use_gpu = free.is_none_or(|b| b >= ROFORMER_VRAM_MIN);
            let req_dev = if use_gpu { Device::Gpu } else { Device::Cpu };
            let overlap = force_overlap || (use_gpu && free.is_some_and(|b| b >= ROFORMER_OVERLAP_VRAM));
            let step = if overlap { ROFORMER_CHUNK / 2 } else { ROFORMER_CHUNK };

            let file = catalog.file(ModelId::SeparatorDeep, ModelId::SeparatorDeep.model_file());
            let t0 = Instant::now();
            let mut model = Model::load(&file, req_dev, 4)?;
            let dev = format!("{:?}", model.device);
            let vocals = separate::vocals_roformer(&mut model, mix.clone(), step, false, &mut |p| {
                eprint!("\r  [mel-roformer / {} / overlap={}] {:3.0}%", dev, overlap, p * 100.0);
                true
            })?;
            drop(model);
            let elapsed_s = t0.elapsed().as_secs_f64();
            eprintln!(
                "\r  [mel-roformer / {} / overlap={}] done in {:.2}s ({:.1}x realtime)",
                dev,
                overlap,
                elapsed_s,
                duration_s / elapsed_s.max(0.01)
            );

            let inst = subtract(&mix, &vocals);
            write_wav(&dir.join("roformer_inst.wav"), &inst)?;
            write_wav(&dir.join("roformer_vocals.wav"), &vocals)?;
            models.push(ModelReport {
                id: "roformer",
                name: "Mel-Band RoFormer",
                device: dev,
                elapsed_s,
                overlap,
                inst: "roformer_inst.wav".into(),
                vocals: "roformer_vocals.wav".into(),
                vocal_rms_db: rms_db(&vocals),
                inst_rms_db: rms_db(&inst),
            });
        }

        let report = TrackReport {
            id: slug.clone(),
            title,
            artist,
            duration_s,
            sample_rate: mix.rate,
            has_cover,
            lyrics_file,
            vram_free_mb: vram_free.map(|b| b >> 20),
            models,
        };
        fs::write(dir.join("track.json"), serde_json::to_string_pretty(&report)?)?;
        eprintln!("  Saved track '{}' in {:.2}s total", slug, t_total.elapsed().as_secs_f64());
    }

    Ok(())
}
