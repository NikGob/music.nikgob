//! Karaoke («Караоке») vocal-stem separation, warm session reuse, progressive
//! chunk streaming, and bounded LRU Ogg Opus cache.
//!
//! Splits any decodable audio file (local library track or cached stream file)
//! into sample-aligned stereo stems using the downloaded neural vocal
//! separators (`Mel-Band RoFormer` or `Kim Vocal 2` — never Mid-Side fallback):
//! - Progressive streaming via [`StemSeparator::separate_progressive`] delivers
//!   44.1 kHz stereo chunks in ~1–2 s starting at the user's current playback
//!   position and keeps the ONNX session warm across tracks until
//!   [`StemSeparator::unload`] is called.
//! - Completed tracks are encoded to 48 kHz stereo Ogg Opus (`inst.opus` at
//!   ~192 kbps VBR and `vocals.opus` at ~160 kbps VBR) and stored atomically
//!   under `<data_dir>/cache/stems/<key>/` with LRU budget enforcement,
//!   active-entry pinning, and persistent `saved` pinning.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs::{self, File};
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use nikgob_import::resample::Resampler;
use nikgob_import::sanitize::{is_reserved_name, long_path};
use ogg::writing::{PacketWriteEndInfo, PacketWriter};
use ropus::{Application, Bitrate, Channels, Encoder as OpusEncoder};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::audio::{self, Audio, StereoAudio};
use crate::catalog::{self, Catalog, ModelId};
use crate::engine::{self, Device, Model};
use crate::separate::{self, KIM_VOCAL_2, KIM_VOCAL_2_STEP, ROFORMER_CHUNK, ROFORMER_STREAM_STEP};
use crate::Error;

/// Minimum free GPU VRAM (3,800 MiB) required in [`StemModelPref::Auto`] to
/// load Mel-Band RoFormer on DirectML cleanly (so 8 GB cards with desktop VRAM
/// usage stay on GPU instead of falling back to Kim Vocal 2 or CPU).
pub const ROFORMER_MIN_VRAM: u64 = 3_800 << 20;

/// Minimum free GPU VRAM (2,800 MiB) required in [`StemModelPref::RoFormerOnly`]
/// to run Mel-Band RoFormer on GPU; falls back to CPU only when free VRAM is
/// confirmed below this threshold or DirectML fails at runtime.
pub const ROFORMER_ONLY_GPU_MIN_VRAM: u64 = 2_800 << 20;

/// Minimum free GPU VRAM (6,800 MiB) required before enabling 2× overlapping
/// RoFormer chunks (`ROFORMER_CHUNK / 2`) in non-streaming GPU foreground mode;
/// below this, in background mode, or on CPU, non-overlapping chunks
/// (`ROFORMER_CHUNK`) are always used.
pub const ROFORMER_OVERLAP_VRAM: u64 = 6_800 << 20;

/// Default disk budget for the stem cache: 1 GiB.
pub const DEFAULT_CACHE_BUDGET_BYTES: u64 = 1024 * 1024 * 1024;

/// Default VBR target for instrumental stems (`inst.opus`), 48 kHz stereo.
pub const INST_BITRATE_KBPS: u32 = 192;

/// Default VBR target for vocal stems (`vocals.opus`), 48 kHz stereo.
pub const VOCALS_BITRATE_KBPS: u32 = 160;

/// Output sample rate of cached Ogg Opus stem files.
pub const STEM_OPUS_RATE: u32 = 48_000;

/// File names inside each `<cache_root>/<key>/` entry directory.
pub const INST_FILE: &str = "inst.opus";
pub const VOCALS_FILE: &str = "vocals.opus";
pub const META_FILE: &str = "meta.json";

/// Current on-disk `meta.json` schema version.
const META_VERSION: u32 = 1;

/// Minimum interval (1 hour) between persisting `last_used_ms` touches to
/// `meta.json` on disk; in-memory LRU order stays exact between flushes.
const TOUCH_THROTTLE_MS: u64 = 60 * 60 * 1000;

/// Subdirectory under `<cache_root>` holding process-scoped temporary spill
/// files for >6 min tracks.
const SPILL_SUBDIR: &str = ".spill";

/// Minimum free disk headroom required before encoding new Opus stem files.
const ENCODE_MIN_HEADROOM_BYTES: u64 = 32 * 1024 * 1024;
const ENCODE_DISK_RESERVE_BYTES: u64 = 64 * 1024 * 1024;

/// Opus frame duration: 20 ms at 48 kHz.
const OPUS_FRAME: usize = 960;
const OPUS_MAX_PACKET: usize = 4000;
const OPUS_COMPLEXITY: u8 = 10;
const OPUS_VENDOR: &str = "nikgob-align (ropus)";
const ENCODE_CHUNK_FRAMES: usize = 4096;

/// Ogg bitstream serials for instrumental and vocal stem files.
const INST_OGG_SERIAL: u32 = 0x494E_5354;
const VOCALS_OGG_SERIAL: u32 = 0x564F_434C;

/// Bytes read from each end when computing [`fingerprint_file`].
const FINGERPRINT_WINDOW: usize = 64 * 1024;

/// Process-local monotonic counter for unique temporary staging names.
static STAGE_SEQ: AtomicU64 = AtomicU64::new(1);

// ---------------------------------------------------------------------------
// Model selection policy
// ---------------------------------------------------------------------------

/// User preference for which neural vocal separator produces karaoke stems.
///
/// Mid-Side center-cancellation fallback is intentionally unsupported.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StemModelPref {
    /// Prefer Mel-Band RoFormer on GPU when downloaded and free VRAM >=
    /// [`ROFORMER_MIN_VRAM`]; otherwise fall back to Kim Vocal 2 and record the
    /// explicit [`FallbackReason`].
    #[default]
    Auto,
    /// Always use Mel-Band RoFormer (GPU when free VRAM >=
    /// [`ROFORMER_ONLY_GPU_MIN_VRAM`] or unknown, else CPU — never silently
    /// downgrade to Kim Vocal 2).
    RoFormerOnly,
    /// Always use Kim Vocal 2.
    KimOnly,
}

/// Which neural vocal separator produced a cached or freshly separated stem pair.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StemModelUsed {
    RoFormer,
    KimVocal2,
}

impl StemModelUsed {
    /// Corresponding downloadable catalog entry.
    pub const fn model_id(self) -> ModelId {
        match self {
            Self::RoFormer => ModelId::SeparatorDeep,
            Self::KimVocal2 => ModelId::Separator,
        }
    }

    /// Exact non-overlapping streaming chunk size in 44.1 kHz frames for this model.
    pub const fn streaming_chunk_frames(self) -> usize {
        match self {
            Self::RoFormer => ROFORMER_STREAM_STEP,
            Self::KimVocal2 => KIM_VOCAL_2_STEP,
        }
    }

    /// Whether a cached entry produced by `self` satisfies a caller asking for `pref`.
    ///
    /// Switching from `Auto`/`KimOnly` to `RoFormerOnly` causes a clean cache
    /// miss on `KimVocal2` entries so the track upgrades to `RoFormer`.
    pub const fn satisfies(self, pref: StemModelPref) -> bool {
        match pref {
            StemModelPref::Auto => true,
            StemModelPref::RoFormerOnly => matches!(self, Self::RoFormer),
            StemModelPref::KimOnly => matches!(self, Self::KimVocal2),
        }
    }
}

/// Explicit reason why separation did not run Mel-Band RoFormer on GPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FallbackReason {
    /// Free VRAM was below the required threshold ([`ROFORMER_MIN_VRAM`] in
    /// `Auto`, or [`ROFORMER_ONLY_GPU_MIN_VRAM`] in `RoFormerOnly`).
    LowVram,
    /// `ModelId::SeparatorDeep` (Mel-Band RoFormer) is not downloaded.
    ModelNotDownloaded,
    /// Execution was explicitly configured for CPU in `Auto` mode.
    CpuDevice,
    /// Mel-Band RoFormer failed during load or inference (e.g. DirectML error).
    RoFormerFailed,
}

/// Resolved execution plan returned by [`plan_separation`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SeparationPlan {
    pub model: StemModelUsed,
    pub device: Device,
    /// Chunk hop in samples for RoFormer (`ROFORMER_CHUNK / 2` with overlap, or
    /// `ROFORMER_CHUNK` without overlap). Unused for Kim Vocal 2.
    pub roformer_step: usize,
    /// Present when `Auto` fell back to Kim Vocal 2 or `RoFormerOnly` stepped
    /// down from GPU to CPU due to tight VRAM.
    pub fallback: Option<FallbackReason>,
    /// Whether an unexpected RoFormer load/inference error may fall back to
    /// Kim Vocal 2 (`true` only in `Auto` when Kim Vocal 2 is ready).
    pub runtime_fallback_to_kim: bool,
}

/// Computes the safe Mel-Band RoFormer chunk hop for `device`, `free_vram`, and
/// `background` mode.
///
/// 2× overlapping chunks (`ROFORMER_CHUNK / 2`) are ONLY enabled on GPU in
/// foreground mode when free VRAM is confirmed to be at least
/// [`ROFORMER_OVERLAP_VRAM`] (6,800 MiB). On CPU (or in background mode),
/// non-overlapping chunks (`ROFORMER_CHUNK`) are always used.
pub fn roformer_step(device: Device, free_vram: Option<u64>, background: bool) -> usize {
    let allow_overlap = !background
        && device == Device::Gpu
        && free_vram.is_some_and(|free| free >= ROFORMER_OVERLAP_VRAM);
    if allow_overlap {
        ROFORMER_CHUNK / 2
    } else {
        ROFORMER_CHUNK
    }
}

/// Which model should be downloaded first when no usable separator is ready.
pub fn required_model(
    pref: StemModelPref,
    preferred_device: Device,
    free_vram: Option<u64>,
) -> ModelId {
    match pref {
        StemModelPref::RoFormerOnly => ModelId::SeparatorDeep,
        StemModelPref::KimOnly => ModelId::Separator,
        StemModelPref::Auto => {
            if preferred_device == Device::Gpu
                && free_vram.is_some_and(|free| free >= ROFORMER_MIN_VRAM)
            {
                ModelId::SeparatorDeep
            } else {
                ModelId::Separator
            }
        }
    }
}

/// Decides which separator model, device, and chunk overlap to run.
///
/// Pure policy function with no I/O or global state so every VRAM / model
/// readiness combination can be verified deterministically.
pub fn plan_separation(
    pref: StemModelPref,
    preferred_device: Device,
    roformer_ready: bool,
    kim_ready: bool,
    free_vram: Option<u64>,
    background: bool,
) -> Result<SeparationPlan, Error> {
    let gpu_fits_roformer =
        preferred_device == Device::Gpu && free_vram.is_some_and(|free| free >= ROFORMER_MIN_VRAM);

    match pref {
        StemModelPref::Auto => {
            if roformer_ready && gpu_fits_roformer {
                return Ok(SeparationPlan {
                    model: StemModelUsed::RoFormer,
                    device: Device::Gpu,
                    roformer_step: roformer_step(Device::Gpu, free_vram, background),
                    fallback: None,
                    runtime_fallback_to_kim: kim_ready,
                });
            }
            let reason = if !roformer_ready {
                FallbackReason::ModelNotDownloaded
            } else if preferred_device != Device::Gpu {
                FallbackReason::CpuDevice
            } else {
                FallbackReason::LowVram
            };
            if kim_ready {
                return Ok(SeparationPlan {
                    model: StemModelUsed::KimVocal2,
                    device: preferred_device,
                    roformer_step: ROFORMER_CHUNK,
                    fallback: Some(reason),
                    runtime_fallback_to_kim: false,
                });
            }
            if roformer_ready {
                // Only Mel-Band RoFormer is downloaded: run it on CPU rather
                // than spilling DirectML into shared WDDM memory or failing
                // when a real separator is already on disk.
                let fallback = if preferred_device == Device::Gpu {
                    Some(FallbackReason::LowVram)
                } else {
                    None
                };
                return Ok(SeparationPlan {
                    model: StemModelUsed::RoFormer,
                    device: Device::Cpu,
                    roformer_step: roformer_step(Device::Cpu, free_vram, background),
                    fallback,
                    runtime_fallback_to_kim: false,
                });
            }
            Err(Error::Missing(if gpu_fits_roformer {
                "Mel-Band RoFormer"
            } else {
                "Kim Vocal 2"
            }))
        }
        StemModelPref::RoFormerOnly => {
            if !roformer_ready {
                return Err(Error::Missing("Mel-Band RoFormer"));
            }
            let roformer_only_gpu = preferred_device == Device::Gpu
                && free_vram.is_none_or(|free| free >= ROFORMER_ONLY_GPU_MIN_VRAM);
            let (device, fallback) = if roformer_only_gpu {
                (Device::Gpu, None)
            } else if preferred_device == Device::Gpu {
                (Device::Cpu, Some(FallbackReason::LowVram))
            } else {
                (Device::Cpu, None)
            };
            Ok(SeparationPlan {
                model: StemModelUsed::RoFormer,
                device,
                roformer_step: roformer_step(device, free_vram, background),
                fallback,
                runtime_fallback_to_kim: false,
            })
        }
        StemModelPref::KimOnly => {
            if !kim_ready {
                return Err(Error::Missing("Kim Vocal 2"));
            }
            Ok(SeparationPlan {
                model: StemModelUsed::KimVocal2,
                device: preferred_device,
                roformer_step: ROFORMER_CHUNK,
                fallback: None,
                runtime_fallback_to_kim: false,
            })
        }
    }
}

// ---------------------------------------------------------------------------
// Separation options & DSP helpers
// ---------------------------------------------------------------------------

/// Configuration for one vocal-stem separation and caching job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SeparationOptions {
    pub pref: StemModelPref,
    pub device: Device,
    pub threads: usize,
    /// Set `true` for background pre-separation (e.g. next track in queue) to
    /// disable RoFormer overlap and keep GPU pressure gentle.
    pub background: bool,
    pub inst_bitrate_kbps: u32,
    pub vocals_bitrate_kbps: u32,
    pub budget_bytes: u64,
}

impl Default for SeparationOptions {
    fn default() -> Self {
        Self {
            pref: StemModelPref::Auto,
            device: Device::Gpu,
            threads: 3,
            background: false,
            inst_bitrate_kbps: INST_BITRATE_KBPS,
            vocals_bitrate_kbps: VOCALS_BITRATE_KBPS,
            budget_bytes: DEFAULT_CACHE_BUDGET_BYTES,
        }
    }
}

#[inline]
fn sanitize_sample(s: f32) -> f32 {
    if s.is_finite() { s } else { 0.0 }
}

#[inline]
fn subtract_sample(mix: f32, vocal: f32) -> f32 {
    (sanitize_sample(mix) - sanitize_sample(vocal)).clamp(-1.0, 1.0)
}

/// Computes the exact sample-aligned instrumental stem:
/// `inst[c][i] = (mix[c][i] - vocals[c][i]).clamp(-1.0, 1.0)`.
pub fn compute_instrumental(mix: &Audio, vocals: &Audio) -> Result<Audio, Error> {
    validate_stem_pair(mix, vocals)?;
    let channels = mix
        .channels
        .iter()
        .zip(&vocals.channels)
        .map(|(m, v)| {
            m.iter()
                .zip(v)
                .map(|(&ms, &vs)| subtract_sample(ms, vs))
                .collect()
        })
        .collect();
    Ok(Audio {
        rate: mix.rate,
        channels,
    })
}

/// In-place variant of [`compute_instrumental`] that overwrites `mix` with the
/// instrumental stem so peak RAM never holds three full-song PCM buffers.
fn subtract_instrumental_in_place(mix: &mut Audio, vocals: &Audio) -> Result<(), Error> {
    validate_stem_pair(mix, vocals)?;
    for (m, v) in mix.channels.iter_mut().zip(&vocals.channels) {
        for (ms, &vs) in m.iter_mut().zip(v) {
            *ms = subtract_sample(*ms, vs);
        }
    }
    Ok(())
}

fn validate_stem_pair(mix: &Audio, vocals: &Audio) -> Result<(), Error> {
    if mix.channels.len() != 2 || vocals.channels.len() != 2 {
        return Err(Error::Audio(format!(
            "stems require stereo audio (got {} and {} channels)",
            mix.channels.len(),
            vocals.channels.len()
        )));
    }
    if mix.rate == 0 || mix.rate != vocals.rate {
        return Err(Error::Audio(format!(
            "stem sample rate mismatch ({} Hz vs {} Hz)",
            mix.rate, vocals.rate
        )));
    }
    for (c, (m, v)) in mix.channels.iter().zip(&vocals.channels).enumerate() {
        if m.len() != v.len() {
            return Err(Error::Audio(format!(
                "stem frame length mismatch on channel {c} ({} vs {})",
                m.len(),
                v.len()
            )));
        }
    }
    if mix.channels[0].len() != mix.channels[1].len() {
        return Err(Error::Audio(format!(
            "unequal stereo channel lengths ({} vs {})",
            mix.channels[0].len(),
            mix.channels[1].len()
        )));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Ogg Opus PCM encoder (RFC 7845, 48 kHz stereo)
// ---------------------------------------------------------------------------

/// Summary of an encoded Ogg Opus stem file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EncodedStemInfo {
    /// Decoded length in 48 kHz frames (excluding pre-skip).
    pub frames_48k: u64,
    /// Written file size in bytes.
    pub bytes: u64,
    /// `OpusHead` pre-skip in 48 kHz samples.
    pub pre_skip: u16,
}

fn opus_head(channels: u8, pre_skip: u16, input_rate: u32) -> Vec<u8> {
    let mut v = Vec::with_capacity(19);
    v.extend_from_slice(b"OpusHead");
    v.push(1);
    v.push(channels);
    v.extend_from_slice(&pre_skip.to_le_bytes());
    v.extend_from_slice(&input_rate.to_le_bytes());
    v.extend_from_slice(&0i16.to_le_bytes());
    v.push(0);
    v
}

fn opus_tags_empty() -> Vec<u8> {
    let mut v = Vec::with_capacity(16 + OPUS_VENDOR.len());
    v.extend_from_slice(b"OpusTags");
    v.extend_from_slice(&(OPUS_VENDOR.len() as u32).to_le_bytes());
    v.extend_from_slice(OPUS_VENDOR.as_bytes());
    v.extend_from_slice(&0u32.to_le_bytes());
    v
}

/// Encodes planar stereo `audio` (typically 44.1 kHz from the separator) into a
/// 48 kHz stereo VBR Ogg Opus file at `dst` using `nikgob-import`'s polyphase
/// resampler and `ropus`.
///
/// Two stems encoded from equal-length inputs always receive the exact same
/// `pre_skip` and `frames_48k` grid so `nikgob-audio` can play and seek them
/// sample-for-sample in lockstep. On cancellation or error, `dst` is removed.
pub fn encode_pcm_to_opus(
    audio: &Audio,
    dst: &Path,
    bitrate_kbps: u32,
    serial: u32,
    progress: &mut dyn FnMut(f32) -> bool,
) -> Result<EncodedStemInfo, Error> {
    if audio.channels.len() != 2 {
        return Err(Error::Audio(format!(
            "opus stem encoder expects stereo audio, got {} channels",
            audio.channels.len()
        )));
    }
    let frames = audio.frames();
    if frames == 0 || audio.channels[1].len() != frames || audio.rate == 0 {
        return Err(Error::Audio("empty or invalid stereo audio for opus encoding".into()));
    }

    let result = encode_pcm_to_opus_inner(audio, dst, bitrate_kbps, serial, progress);
    if result.is_err() {
        let _ = fs::remove_file(long_path(dst));
    }
    result
}

struct OpusStream {
    enc: OpusEncoder,
    writer: PacketWriter<'static, BufWriter<File>>,
    serial: u32,
    packet_buf: Vec<u8>,
    prev: Option<Vec<u8>>,
    packets: u64,
    pre_skip: u64,
    pre_skip_u16: u16,
}

impl OpusStream {
    fn new(dst: &Path, input_rate: u32, bitrate_kbps: u32, serial: u32) -> Result<Self, Error> {
        let kbps = bitrate_kbps.clamp(32, 510);
        let enc = OpusEncoder::builder(STEM_OPUS_RATE, Channels::Stereo, Application::Audio)
            .bitrate(Bitrate::Bits(kbps * 1000))
            .complexity(OPUS_COMPLEXITY)
            .vbr(true)
            .build()
            .map_err(|e| Error::Audio(format!("opus encoder init: {e:?}")))?;
        let pre_skip = u64::from(enc.lookahead());
        let pre_skip_u16 = u16::try_from(pre_skip)
            .map_err(|_| Error::Audio(format!("opus pre-skip out of range: {pre_skip}")))?;

        let file = File::create(dst)?;
        let mut writer = PacketWriter::new(BufWriter::new(file));
        writer.write_packet(
            opus_head(2, pre_skip_u16, input_rate),
            serial,
            PacketWriteEndInfo::EndPage,
            0,
        )?;
        writer.write_packet(
            opus_tags_empty(),
            serial,
            PacketWriteEndInfo::EndPage,
            0,
        )?;

        Ok(Self {
            enc,
            writer,
            serial,
            packet_buf: vec![0u8; OPUS_MAX_PACKET],
            prev: None,
            packets: 0,
            pre_skip,
            pre_skip_u16,
        })
    }

    fn encode_frame(&mut self, pcm_frame: &[f32]) -> Result<(), Error> {
        let n = self
            .enc
            .encode_float(pcm_frame, &mut self.packet_buf)
            .map_err(|e| Error::Audio(format!("opus encode: {e:?}")))?;
        let data = self.packet_buf[..n].to_vec();
        self.packets += 1;
        if let Some(prev_pkt) = self.prev.replace(data) {
            let granule = (self.packets - 1) * OPUS_FRAME as u64;
            self.writer.write_packet(
                prev_pkt,
                self.serial,
                PacketWriteEndInfo::NormalPacket,
                granule,
            )?;
        }
        Ok(())
    }

    fn finish(mut self, total: u64) -> Result<(), Error> {
        let silence = vec![0.0f32; OPUS_FRAME * 2];
        while self.packets * (OPUS_FRAME as u64) < total + self.pre_skip {
            self.encode_frame(&silence)?;
        }
        let final_granule = total + self.pre_skip;
        let last = self
            .prev
            .take()
            .ok_or_else(|| Error::Audio("opus encoder produced no packets".into()))?;
        self.writer.write_packet(
            last,
            self.serial,
            PacketWriteEndInfo::EndStream,
            final_granule,
        )?;
        let mut buf = self.writer.into_inner();
        buf.flush()?;
        Ok(())
    }
}

fn encode_pcm_to_opus_inner(
    audio: &Audio,
    dst: &Path,
    bitrate_kbps: u32,
    serial: u32,
    progress: &mut dyn FnMut(f32) -> bool,
) -> Result<EncodedStemInfo, Error> {
    let long_dst = long_path(dst);
    let mut stream = OpusStream::new(&long_dst, audio.rate, bitrate_kbps, serial)?;
    let pre_skip_u16 = stream.pre_skip_u16;

    let left = &audio.channels[0];
    let right = &audio.channels[1];
    let total_in_frames = left.len();
    let frame_samples = OPUS_FRAME * 2;

    let mut resampler = Resampler::new(audio.rate, STEM_OPUS_RATE, 2);
    let mut interleaved = Vec::with_capacity(ENCODE_CHUNK_FRAMES * 2);
    let mut resampled = Vec::with_capacity(ENCODE_CHUNK_FRAMES * 3);
    let mut pending = Vec::with_capacity(frame_samples * 8);

    let mut pos = 0usize;
    while pos < total_in_frames {
        let end = (pos + ENCODE_CHUNK_FRAMES).min(total_in_frames);
        interleaved.clear();
        for (&l, &r) in left[pos..end].iter().zip(&right[pos..end]) {
            interleaved.push(sanitize_sample(l));
            interleaved.push(sanitize_sample(r));
        }
        resampled.clear();
        resampler.process(&interleaved, &mut resampled);
        pending.extend_from_slice(&resampled);

        let mut offset = 0usize;
        while pending.len() - offset >= frame_samples {
            stream.encode_frame(&pending[offset..offset + frame_samples])?;
            offset += frame_samples;
        }
        if offset > 0 {
            pending.drain(..offset);
        }
        pos = end;
        if !progress(pos as f32 / total_in_frames as f32) {
            return Err(Error::Stopped);
        }
    }

    resampled.clear();
    resampler.finish(&mut resampled);
    pending.extend_from_slice(&resampled);
    let total = resampler.frames_out();
    if total == 0 {
        return Err(Error::Audio("no audio frames produced after resampling".into()));
    }

    // Pad any partial trailing 20 ms frame with silence and encode until
    // total coded frames cover `total + pre_skip`.
    let rem = pending.len() % frame_samples;
    if rem != 0 {
        pending.resize(pending.len() + frame_samples - rem, 0.0);
    }
    let mut offset = 0usize;
    while pending.len() - offset >= frame_samples {
        stream.encode_frame(&pending[offset..offset + frame_samples])?;
        offset += frame_samples;
    }
    pending.clear();

    stream.finish(total)?;
    let bytes = fs::metadata(&long_dst)?.len();

    Ok(EncodedStemInfo {
        frames_48k: total,
        bytes,
        pre_skip: pre_skip_u16,
    })
}

/// Streams planar stereo chunks from `read_chunk(chunk_idx, &mut l, &mut r)`
/// directly into a 48 kHz stereo VBR Ogg Opus file without holding full-track
/// PCM buffers in RAM. On cancellation or error, `dst` is removed.
#[allow(clippy::too_many_arguments)]
fn encode_chunks_to_opus(
    input_rate: u32,
    total_chunks: usize,
    dst: &Path,
    bitrate_kbps: u32,
    serial: u32,
    read_chunk: &mut dyn FnMut(usize, &mut Vec<f32>, &mut Vec<f32>) -> Result<bool, Error>,
    progress: &mut dyn FnMut(f32) -> bool,
) -> Result<EncodedStemInfo, Error> {
    if input_rate == 0 || total_chunks == 0 {
        return Err(Error::Audio(
            "empty or invalid stereo stream for opus encoding".into(),
        ));
    }
    let res = encode_chunks_to_opus_inner(
        input_rate,
        total_chunks,
        dst,
        bitrate_kbps,
        serial,
        read_chunk,
        progress,
    );
    if res.is_err() {
        let _ = fs::remove_file(long_path(dst));
    }
    res
}

#[allow(clippy::too_many_arguments)]
fn encode_chunks_to_opus_inner(
    input_rate: u32,
    total_chunks: usize,
    dst: &Path,
    bitrate_kbps: u32,
    serial: u32,
    read_chunk: &mut dyn FnMut(usize, &mut Vec<f32>, &mut Vec<f32>) -> Result<bool, Error>,
    progress: &mut dyn FnMut(f32) -> bool,
) -> Result<EncodedStemInfo, Error> {
    let long_dst = long_path(dst);
    let mut stream = OpusStream::new(&long_dst, input_rate, bitrate_kbps, serial)?;
    let pre_skip_u16 = stream.pre_skip_u16;

    let frame_samples = OPUS_FRAME * 2;
    let mut resampler = Resampler::new(input_rate, STEM_OPUS_RATE, 2);
    let mut chunk_l = Vec::new();
    let mut chunk_r = Vec::new();
    let mut interleaved = Vec::with_capacity(ENCODE_CHUNK_FRAMES * 2);
    let mut resampled = Vec::with_capacity(ENCODE_CHUNK_FRAMES * 3);
    let mut pending = Vec::with_capacity(frame_samples * 8);

    for chunk_idx in 0..total_chunks {
        chunk_l.clear();
        chunk_r.clear();
        if !read_chunk(chunk_idx, &mut chunk_l, &mut chunk_r)? {
            return Err(Error::Audio(format!(
                "missing progressive stem chunk {chunk_idx} during opus encoding"
            )));
        }
        let chunk_len = chunk_l.len().min(chunk_r.len());
        let mut pos = 0usize;
        while pos < chunk_len {
            let end = (pos + ENCODE_CHUNK_FRAMES).min(chunk_len);
            interleaved.clear();
            for (&l, &r) in chunk_l[pos..end].iter().zip(&chunk_r[pos..end]) {
                interleaved.push(sanitize_sample(l));
                interleaved.push(sanitize_sample(r));
            }
            resampled.clear();
            resampler.process(&interleaved, &mut resampled);
            pending.extend_from_slice(&resampled);

            let mut offset = 0usize;
            while pending.len() - offset >= frame_samples {
                stream.encode_frame(&pending[offset..offset + frame_samples])?;
                offset += frame_samples;
            }
            if offset > 0 {
                pending.drain(..offset);
            }
            pos = end;
        }
        if !progress((chunk_idx + 1) as f32 / total_chunks as f32) {
            return Err(Error::Stopped);
        }
    }

    resampled.clear();
    resampler.finish(&mut resampled);
    pending.extend_from_slice(&resampled);
    let total = resampler.frames_out();
    if total == 0 {
        return Err(Error::Audio("no audio frames produced after resampling".into()));
    }

    let rem = pending.len() % frame_samples;
    if rem != 0 {
        pending.resize(pending.len() + frame_samples - rem, 0.0);
    }
    let mut offset = 0usize;
    while pending.len() - offset >= frame_samples {
        stream.encode_frame(&pending[offset..offset + frame_samples])?;
        offset += frame_samples;
    }
    pending.clear();

    stream.finish(total)?;
    let bytes = fs::metadata(&long_dst)?.len();

    Ok(EncodedStemInfo {
        frames_48k: total,
        bytes,
        pre_skip: pre_skip_u16,
    })
}

// ---------------------------------------------------------------------------
// Cache key, fingerprinting & path safety
// ---------------------------------------------------------------------------

/// Validates a stem cache directory key: strictly 1..=128 ASCII alphanumeric,
/// `_`, or `-` characters, no dots/slashes/traversal, and not a Windows
/// reserved device name.
pub fn is_valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 128
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        && !is_reserved_name(key)
}

fn hex_128(digest: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(32);
    for &b in digest.iter().take(16) {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Derives a deterministic, path-safe lowercase hex cache key (32 ASCII hex
/// chars = 128-bit SHA-256 prefix) from `(track_key, source_fingerprint)`.
pub fn cache_key(track_key: &str, source_fingerprint: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"nikgob-stems-v1\0");
    hasher.update((track_key.len() as u64).to_le_bytes());
    hasher.update(track_key.as_bytes());
    hasher.update((source_fingerprint.len() as u64).to_le_bytes());
    hasher.update(source_fingerprint.as_bytes());
    hex_128(&hasher.finalize())
}

/// Computes a fast content fingerprint for a local audio file or cached stream
/// file (exact byte length + SHA-256 over the first and last 64 KiB).
pub fn fingerprint_file(path: &Path) -> Result<String, Error> {
    let mut file = File::open(long_path(path))?;
    let len = file.metadata()?.len();
    let mut hasher = Sha256::new();
    hasher.update(b"nikgob-stem-src-v1\0");
    hasher.update(len.to_le_bytes());

    let mut buf = vec![0u8; FINGERPRINT_WINDOW];
    if len <= (FINGERPRINT_WINDOW * 2) as u64 {
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
    } else {
        read_up_to(&mut file, &mut buf, FINGERPRINT_WINDOW, &mut hasher)?;
        file.seek(SeekFrom::Start(len - FINGERPRINT_WINDOW as u64))?;
        read_up_to(&mut file, &mut buf, FINGERPRINT_WINDOW, &mut hasher)?;
    }
    Ok(hex_128(&hasher.finalize()))
}

fn read_up_to(
    file: &mut File,
    buf: &mut [u8],
    mut remaining: usize,
    hasher: &mut Sha256,
) -> Result<(), Error> {
    while remaining > 0 {
        let want = remaining.min(buf.len());
        let n = file.read(&mut buf[..want])?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        remaining -= n;
    }
    Ok(())
}

fn invalid_key_err(key: &str) -> Error {
    Error::Io(std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        format!("invalid stem cache key: {key:?}"),
    ))
}

fn is_tmp_name(name: &str) -> bool {
    name.ends_with(".tmp") || name.ends_with(".part")
}

// ---------------------------------------------------------------------------
// Bounded LRU StemCache
// ---------------------------------------------------------------------------

/// Metadata persisted as `meta.json` inside each `<cache_root>/<key>/` folder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StemMeta {
    pub version: u32,
    pub model_used: StemModelUsed,
    pub device: Device,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback: Option<FallbackReason>,
    pub source_fingerprint: String,
    pub created_ms: u64,
    pub last_used_ms: u64,
    /// Combined size of `inst.opus` and `vocals.opus` in bytes.
    pub bytes: u64,
    /// Exact length of both stems in 48 kHz frames (excluding pre-skip).
    #[serde(default)]
    pub frames_48k: u64,
    /// Whether the user explicitly saved/pinned this track for karaoke
    /// (never LRU-evicted by [`StemCache::enforce_budget`]).
    #[serde(default)]
    pub saved: bool,
    /// Optional content-addressed generation subdirectory (`<key>/<gen>/`)
    /// containing `inst.opus` and `vocals.opus` so upgrading an entry never
    /// collides with open file handles on Windows. `None` for legacy flat entries.
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "gen")]
    pub generation: Option<String>,
}

/// Provenance details supplied when storing a stem pair in [`StemCache`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StemProvenance {
    pub model_used: StemModelUsed,
    pub device: Device,
    pub fallback: Option<FallbackReason>,
    pub source_fingerprint: String,
    pub frames_48k: u64,
}

/// A verified cached stem pair ready for dual-stem playback.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CachedStems {
    pub key: String,
    pub inst_path: PathBuf,
    pub vocals_path: PathBuf,
    pub model_used: StemModelUsed,
    pub device: Device,
    pub fallback: Option<FallbackReason>,
    pub source_fingerprint: String,
    pub created_ms: u64,
    pub last_used_ms: u64,
    pub bytes: u64,
    pub frames_48k: u64,
    /// Whether this entry is persistently saved against LRU budget eviction.
    pub saved: bool,
}

/// Summary statistics of the stem cache on disk.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StemCacheStats {
    /// Total valid cached entries (`saved_entries + evictable_entries`).
    pub entries: usize,
    /// Total cached stem bytes (`saved_bytes + evictable_bytes`).
    pub total_bytes: u64,
    /// Persistently saved entries excluded from the LRU quota.
    pub saved_entries: usize,
    /// Bytes held by persistently saved entries (excluded from the LRU quota).
    pub saved_bytes: u64,
    /// Evictable (unsaved) LRU entries.
    pub evictable_entries: usize,
    /// Bytes held by evictable (unsaved) entries governed by the LRU budget.
    pub evictable_bytes: u64,
}

/// Result of a budget enforcement or cache clear pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EvictionReport {
    pub evicted_entries: usize,
    pub freed_bytes: u64,
    pub removed_corrupt: usize,
    pub removed_tmp: usize,
    pub skipped_protected: usize,
    pub failed_removals: usize,
}

#[derive(Default)]
struct CacheState {
    pinned: HashMap<String, usize>,
    in_flight: HashSet<String>,
    recent_touches: HashMap<String, u64>,
    last_ts_ms: u64,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// RAII guard pinning a cache key against LRU eviction and [`StemCache::clear`].
pub struct PinGuard {
    key: String,
    state: Arc<Mutex<CacheState>>,
}

impl PinGuard {
    pub fn key(&self) -> &str {
        &self.key
    }
}

impl fmt::Debug for PinGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PinGuard").field("key", &self.key).finish()
    }
}

impl Drop for PinGuard {
    fn drop(&mut self) {
        let mut s = lock(&self.state);
        if let Some(count) = s.pinned.get_mut(&self.key) {
            if *count <= 1 {
                s.pinned.remove(&self.key);
            } else {
                *count -= 1;
            }
        }
    }
}

/// RAII guard for a temporary staging directory under `<cache_root>`.
struct StageDir {
    name: String,
    path: PathBuf,
    state: Arc<Mutex<CacheState>>,
    committed: bool,
}

impl Drop for StageDir {
    fn drop(&mut self) {
        if !self.committed {
            let _ = fs::remove_dir_all(long_path(&self.path));
        }
        lock(&self.state).in_flight.remove(&self.name);
    }
}

/// RAII guard removing a temporary name from `in_flight` on scope exit.
struct InFlightName {
    name: String,
    state: Arc<Mutex<CacheState>>,
}

impl Drop for InFlightName {
    fn drop(&mut self) {
        lock(&self.state).in_flight.remove(&self.name);
    }
}

enum ScannedEntry {
    Valid {
        key: String,
        dir: PathBuf,
        meta: StemMeta,
        actual_bytes: u64,
    },
    Corrupt {
        key: String,
        dir: PathBuf,
    },
}

/// Bounded LRU on-disk cache of 48 kHz stereo Opus vocal/instrumental stems.
///
/// Lock order invariant: always acquire `io_lock` before `state` (never hold
/// `io_lock` during slow Opus encoding or file copying).
#[derive(Clone)]
pub struct StemCache {
    root: PathBuf,
    io_lock: Arc<Mutex<()>>,
    state: Arc<Mutex<CacheState>>,
}

impl fmt::Debug for StemCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StemCache").field("root", &self.root).finish()
    }
}

impl StemCache {
    /// Opens a stem cache rooted directly at `root`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            io_lock: Arc::new(Mutex::new(())),
            state: Arc::new(Mutex::new(CacheState::default())),
        }
    }

    /// Opens the standard app stem cache at `<data_dir>/cache/stems`.
    pub fn from_data_dir(data_dir: impl AsRef<Path>) -> Self {
        Self::new(data_dir.as_ref().join("cache").join("stems"))
    }

    /// Root directory of this cache.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Directory for process-scoped spill files (isolated from LRU entries).
    pub fn spill_dir(&self) -> PathBuf {
        self.root.join(SPILL_SUBDIR)
    }

    /// Derives a deterministic cache key from `(track_key, source_fingerprint)`.
    pub fn cache_key(track_key: &str, source_fingerprint: &str) -> String {
        cache_key(track_key, source_fingerprint)
    }

    /// Pins `key` so neither [`Self::enforce_budget`] nor [`Self::clear`] will
    /// evict it while the returned [`PinGuard`] is alive.
    pub fn pin(&self, key: &str) -> Result<PinGuard, Error> {
        if !is_valid_key(key) {
            return Err(invalid_key_err(key));
        }
        Ok(self.pin_unchecked(key))
    }

    fn pin_unchecked(&self, key: &str) -> PinGuard {
        *lock(&self.state).pinned.entry(key.to_owned()).or_insert(0) += 1;
        PinGuard {
            key: key.to_owned(),
            state: Arc::clone(&self.state),
        }
    }

    /// Whether `key` currently has at least one active [`PinGuard`].
    pub fn is_pinned(&self, key: &str) -> bool {
        lock(&self.state).pinned.contains_key(key)
    }

    fn now_ms(&self) -> u64 {
        let raw = unix_ms();
        let mut s = lock(&self.state);
        if raw > s.last_ts_ms {
            s.last_ts_ms = raw;
        } else {
            s.last_ts_ms = s.last_ts_ms.saturating_add(1);
        }
        s.last_ts_ms
    }

    fn entry_dir(&self, key: &str) -> PathBuf {
        self.root.join(key)
    }

    fn begin_stage(&self, key: &str) -> Result<StageDir, Error> {
        fs::create_dir_all(long_path(&self.root))?;
        let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
        let name = format!(".{key}.{}.{seq}.tmp", std::process::id());
        let path = self.root.join(&name);
        lock(&self.state).in_flight.insert(name.clone());
        if let Err(e) = fs::create_dir(long_path(&path)) {
            lock(&self.state).in_flight.remove(&name);
            return Err(e.into());
        }
        Ok(StageDir {
            name,
            path,
            state: Arc::clone(&self.state),
            committed: false,
        })
    }

    /// Installs staged `inst.opus` / `vocals.opus` inside a fresh generation
    /// subdirectory `<root>/<key>/<gen>/`, atomically updates `<key>/meta.json`,
    /// pins `key`, and best-effort prunes old generations when unpinned.
    ///
    /// Never renames `<root>/<key>/` itself, preventing Windows `os error 5`
    /// when a player still holds an open handle to the previous generation.
    fn commit_stage_and_pin_locked(
        &self,
        mut stage: StageDir,
        key: &str,
        mut meta: StemMeta,
        actual_bytes: u64,
        _io_guard: &MutexGuard<'_, ()>,
    ) -> Result<(CachedStems, PinGuard), Error> {
        let dir = self.entry_dir(key);
        let long_dir = long_path(&dir);
        if let Ok(m) = fs::symlink_metadata(&long_dir)
            && !m.is_dir()
        {
            let _ = fs::remove_file(&long_dir);
        }
        fs::create_dir_all(&long_dir)?;

        let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
        let gen_name = format!("g_{}_{seq}", std::process::id());
        let gen_dir = dir.join(&gen_name);
        let long_gen = long_path(&gen_dir);
        let long_stage = long_path(&stage.path);

        // Preserve any `saved` flag set concurrently while encoding ran.
        if !meta.saved
            && let Some((existing, _)) = read_valid_entry(&dir)
            && existing.saved
        {
            meta.saved = true;
        }
        meta.generation = Some(gen_name.clone());

        fs::rename(&long_stage, &long_gen)?;
        stage.committed = true;

        if let Err(e) = self.write_meta_atomic(&dir, &meta) {
            let _ = fs::remove_dir_all(&long_gen);
            return Err(e);
        }

        let was_pinned = self.is_pinned(key);
        let pin = self.pin_unchecked(key);
        lock(&self.state)
            .recent_touches
            .insert(key.to_owned(), meta.last_used_ms);

        // Only prune older generations immediately when nobody else holds a
        // pin on `key`; otherwise `cleanup_stale_tmp` sweeps them once closed.
        if !was_pinned {
            prune_superseded_generations(&dir, &gen_name);
        }

        Ok((cached_from_parts(key, &dir, &meta, actual_bytes), pin))
    }

    fn write_meta_atomic(&self, dir: &Path, meta: &StemMeta) -> Result<(), Error> {
        let json = serde_json::to_vec_pretty(meta)
            .map_err(|e| Error::Io(std::io::Error::other(e)))?;
        let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_name = format!(".meta.{}.{seq}.tmp", std::process::id());
        let tmp_path = dir.join(&tmp_name);
        let meta_path = dir.join(META_FILE);
        lock(&self.state).in_flight.insert(tmp_name.clone());
        let _guard = InFlightName {
            name: tmp_name,
            state: Arc::clone(&self.state),
        };
        let long_tmp = long_path(&tmp_path);
        let write_res = (|| -> std::io::Result<()> {
            let mut file = File::create(&long_tmp)?;
            file.write_all(&json)?;
            file.flush()?;
            Ok(())
        })();
        if let Err(e) = write_res {
            let _ = fs::remove_file(&long_tmp);
            return Err(e.into());
        }
        if let Err(e) = fs::rename(&long_tmp, long_path(&meta_path)) {
            let _ = fs::remove_file(&long_tmp);
            return Err(e.into());
        }
        Ok(())
    }

    fn lookup_inner(&self, key: &str, wanted: StemModelPref, pin: bool) -> Option<(CachedStems, Option<PinGuard>)> {
        if !is_valid_key(key) {
            return None;
        }
        let _io = lock(&self.io_lock);
        let dir = self.entry_dir(key);
        let (mut meta, actual_bytes) = read_valid_entry(&dir)?;
        if !meta.model_used.satisfies(wanted) {
            return None;
        }
        let touched = self.now_ms();
        lock(&self.state)
            .recent_touches
            .insert(key.to_owned(), touched);
        let should_flush_meta =
            touched.saturating_sub(meta.last_used_ms) >= TOUCH_THROTTLE_MS || meta.bytes != actual_bytes;
        meta.last_used_ms = touched;
        meta.bytes = actual_bytes;
        if should_flush_meta
            && let Err(e) = self.write_meta_atomic(&dir, &meta)
        {
            log::warn!("stems: failed to touch metadata for {key}: {e}");
        }
        let guard = pin.then(|| self.pin_unchecked(key));
        Some((cached_from_parts(key, &dir, &meta, actual_bytes), guard))
    }

    /// Looks up `key` in the cache, returning `Some` only if the entry is intact
    /// on disk and its `model_used` satisfies `wanted`.
    ///
    /// Updates in-memory LRU order on every hit and throttles `meta.json` disk
    /// rewrites to at most once per hour. Never panics on corrupted `meta.json`
    /// or missing files.
    pub fn lookup(&self, key: &str, wanted: StemModelPref) -> Option<CachedStems> {
        self.lookup_inner(key, wanted, false).map(|(c, _)| c)
    }

    /// Atomically looks up `key` and acquires a [`PinGuard`] under the cache
    /// I/O lock so concurrent [`Self::enforce_budget`] or [`Self::clear`]
    /// cannot evict the entry between lookup and pin.
    pub fn lookup_pinned(
        &self,
        key: &str,
        wanted: StemModelPref,
    ) -> Option<(CachedStems, PinGuard)> {
        self.lookup_inner(key, wanted, true)
            .map(|(c, g)| (c, g.expect("pin requested")))
    }

    /// Persistently pins or unpins cached entry `key` as saved for karaoke.
    ///
    /// Saved entries are excluded from the LRU quota in [`Self::enforce_budget`],
    /// while explicit [`Self::clear`] still removes all non-active entries.
    /// Returns `Ok(true)` if the entry exists on disk and was updated, or
    /// `Ok(false)` if missing or corrupt.
    pub fn set_saved(&self, key: &str, saved: bool) -> Result<bool, Error> {
        if !is_valid_key(key) {
            return Err(invalid_key_err(key));
        }
        let _io = lock(&self.io_lock);
        let dir = self.entry_dir(key);
        let Some((mut meta, actual_bytes)) = read_valid_entry(&dir) else {
            return Ok(false);
        };
        if meta.saved != saved || meta.bytes != actual_bytes {
            meta.saved = saved;
            meta.bytes = actual_bytes;
            self.write_meta_atomic(&dir, &meta)?;
        }
        Ok(true)
    }

    /// Whether cached entry `key` exists on disk and is persistently saved.
    pub fn is_saved(&self, key: &str) -> bool {
        if !is_valid_key(key) {
            return false;
        }
        let _io = lock(&self.io_lock);
        read_valid_entry(&self.entry_dir(key)).is_some_and(|(meta, _)| meta.saved)
    }

    /// Stores already-encoded `inst_file` and `vocals_file` atomically under
    /// `key`, returning both the cached entry and an active [`PinGuard`]
    /// acquired atomically inside the commit lock before budget enforcement.
    pub fn store_pinned(
        &self,
        key: &str,
        inst_file: &Path,
        vocals_file: &Path,
        provenance: StemProvenance,
        budget_bytes: u64,
    ) -> Result<(CachedStems, PinGuard), Error> {
        if !is_valid_key(key) {
            return Err(invalid_key_err(key));
        }
        let preserved_saved = self.is_saved(key);
        let stage = self.begin_stage(key)?;
        let stage_inst = stage.path.join(INST_FILE);
        let stage_vocals = stage.path.join(VOCALS_FILE);

        let inst_bytes = fs::copy(long_path(inst_file), long_path(&stage_inst))?;
        let vocals_bytes = fs::copy(long_path(vocals_file), long_path(&stage_vocals))?;
        if inst_bytes == 0 || vocals_bytes == 0 {
            return Err(Error::Audio("cannot cache empty stem file".into()));
        }

        let now = self.now_ms();
        let total_bytes = inst_bytes.saturating_add(vocals_bytes);
        let meta = StemMeta {
            version: META_VERSION,
            model_used: provenance.model_used,
            device: provenance.device,
            fallback: provenance.fallback,
            source_fingerprint: provenance.source_fingerprint,
            created_ms: now,
            last_used_ms: now,
            bytes: total_bytes,
            frames_48k: provenance.frames_48k,
            saved: preserved_saved,
            generation: None,
        };

        let io = lock(&self.io_lock);
        let (cached, pin) = self.commit_stage_and_pin_locked(stage, key, meta, total_bytes, &io)?;
        if let Err(e) = self.enforce_budget_keeping_locked(budget_bytes, Some(key), &io) {
            log::warn!("stems: budget enforcement after store failed: {e}");
        }
        Ok((cached, pin))
    }

    /// Stores already-encoded `inst_file` and `vocals_file` atomically under
    /// `key` and enforces `budget_bytes` (keeping `key`). Preserves an existing
    /// `saved` flag when replacing/upgrading an entry in place.
    pub fn store(
        &self,
        key: &str,
        inst_file: &Path,
        vocals_file: &Path,
        provenance: StemProvenance,
        budget_bytes: u64,
    ) -> Result<CachedStems, Error> {
        self.store_pinned(key, inst_file, vocals_file, provenance, budget_bytes)
            .map(|(cached, _pin)| cached)
    }

    /// Encodes stereo PCM `inst` and `vocals` directly to 48 kHz Ogg Opus inside
    /// a temporary staging directory, commits and pins them atomically under
    /// `key`, and enforces `opts.budget_bytes`.
    pub fn store_audio_pinned(
        &self,
        key: &str,
        inst: &Audio,
        vocals: &Audio,
        provenance: StemProvenance,
        opts: SeparationOptions,
        progress: &mut dyn FnMut(f32) -> bool,
    ) -> Result<(CachedStems, PinGuard), Error> {
        if !is_valid_key(key) {
            return Err(invalid_key_err(key));
        }
        validate_stem_pair(inst, vocals)?;
        catalog::check_disk_headroom_for(
            catalog::available_space(&self.root),
            ENCODE_MIN_HEADROOM_BYTES,
            ENCODE_DISK_RESERVE_BYTES,
        )?;

        let preserved_saved = self.is_saved(key);
        let stage = self.begin_stage(key)?;
        let stage_inst = stage.path.join(INST_FILE);
        let stage_vocals = stage.path.join(VOCALS_FILE);

        let inst_info = encode_pcm_to_opus(
            inst,
            &stage_inst,
            opts.inst_bitrate_kbps,
            INST_OGG_SERIAL,
            &mut |f| progress(f * 0.5),
        )?;
        let vocals_info = encode_pcm_to_opus(
            vocals,
            &stage_vocals,
            opts.vocals_bitrate_kbps,
            VOCALS_OGG_SERIAL,
            &mut |f| progress(0.5 + f * 0.5),
        )?;

        if inst_info.frames_48k != vocals_info.frames_48k {
            return Err(Error::Audio(format!(
                "encoded stem frame mismatch ({} vs {})",
                inst_info.frames_48k, vocals_info.frames_48k
            )));
        }

        let now = self.now_ms();
        let total_bytes = inst_info.bytes.saturating_add(vocals_info.bytes);
        let meta = StemMeta {
            version: META_VERSION,
            model_used: provenance.model_used,
            device: provenance.device,
            fallback: provenance.fallback,
            source_fingerprint: provenance.source_fingerprint,
            created_ms: now,
            last_used_ms: now,
            bytes: total_bytes,
            frames_48k: inst_info.frames_48k,
            saved: preserved_saved,
            generation: None,
        };

        let io = lock(&self.io_lock);
        let (cached, pin) = self.commit_stage_and_pin_locked(stage, key, meta, total_bytes, &io)?;
        if let Err(e) = self.enforce_budget_keeping_locked(opts.budget_bytes, Some(key), &io) {
            log::warn!("stems: budget enforcement after store failed: {e}");
        }
        Ok((cached, pin))
    }

    /// Encodes stereo PCM `inst` and `vocals` directly to 48 kHz Ogg Opus inside
    /// a temporary staging directory, commits them atomically under `key`, and
    /// enforces `opts.budget_bytes`. Preserves an existing `saved` flag when
    /// upgrading an entry in place.
    pub fn store_audio(
        &self,
        key: &str,
        inst: &Audio,
        vocals: &Audio,
        provenance: StemProvenance,
        opts: SeparationOptions,
        progress: &mut dyn FnMut(f32) -> bool,
    ) -> Result<CachedStems, Error> {
        self.store_audio_pinned(key, inst, vocals, provenance, opts, progress)
            .map(|(cached, _pin)| cached)
    }

    /// Streams chunk-by-chunk stereo PCM directly from a progressive buffer
    /// into 48 kHz Ogg Opus files without materializing full-track instrumental
    /// or vocal buffers in RAM, then commits and pins atomically under `key`.
    #[allow(clippy::too_many_arguments)]
    pub fn store_progressive_pinned(
        &self,
        key: &str,
        input_rate: u32,
        total_chunks: usize,
        provenance: StemProvenance,
        opts: SeparationOptions,
        read_chunk: &mut dyn FnMut(usize, bool, &mut Vec<f32>, &mut Vec<f32>) -> Result<bool, Error>,
        progress: &mut dyn FnMut(f32) -> bool,
    ) -> Result<(CachedStems, PinGuard), Error> {
        if !is_valid_key(key) {
            return Err(invalid_key_err(key));
        }
        catalog::check_disk_headroom_for(
            catalog::available_space(&self.root),
            ENCODE_MIN_HEADROOM_BYTES,
            ENCODE_DISK_RESERVE_BYTES,
        )?;

        let preserved_saved = self.is_saved(key);
        let stage = self.begin_stage(key)?;
        let stage_inst = stage.path.join(INST_FILE);
        let stage_vocals = stage.path.join(VOCALS_FILE);

        let inst_info = encode_chunks_to_opus(
            input_rate,
            total_chunks,
            &stage_inst,
            opts.inst_bitrate_kbps,
            INST_OGG_SERIAL,
            &mut |idx, l, r| read_chunk(idx, true, l, r),
            &mut |f| progress(f * 0.5),
        )?;
        let vocals_info = encode_chunks_to_opus(
            input_rate,
            total_chunks,
            &stage_vocals,
            opts.vocals_bitrate_kbps,
            VOCALS_OGG_SERIAL,
            &mut |idx, l, r| read_chunk(idx, false, l, r),
            &mut |f| progress(0.5 + f * 0.5),
        )?;

        if inst_info.frames_48k != vocals_info.frames_48k {
            return Err(Error::Audio(format!(
                "encoded stem frame mismatch ({} vs {})",
                inst_info.frames_48k, vocals_info.frames_48k
            )));
        }

        let now = self.now_ms();
        let total_bytes = inst_info.bytes.saturating_add(vocals_info.bytes);
        let meta = StemMeta {
            version: META_VERSION,
            model_used: provenance.model_used,
            device: provenance.device,
            fallback: provenance.fallback,
            source_fingerprint: provenance.source_fingerprint,
            created_ms: now,
            last_used_ms: now,
            bytes: total_bytes,
            frames_48k: inst_info.frames_48k,
            saved: preserved_saved,
            generation: None,
        };

        let io = lock(&self.io_lock);
        let (cached, pin) = self.commit_stage_and_pin_locked(stage, key, meta, total_bytes, &io)?;
        if let Err(e) = self.enforce_budget_keeping_locked(opts.budget_bytes, Some(key), &io) {
            log::warn!("stems: budget enforcement after progressive store failed: {e}");
        }
        Ok((cached, pin))
    }

    /// Full separation-to-cache pipeline for one track (local file or cached
    /// stream file).
    ///
    /// Returns immediately on cache hit (when the cached model satisfies
    /// `opts.pref`). Otherwise delegates to a temporary [`StemSeparator`], drops
    /// the ONNX session immediately after inference to release VRAM/RAM, encodes
    /// both stems to 48 kHz Ogg Opus, commits atomically, and enforces
    /// `opts.budget_bytes`.
    pub fn separate_and_cache(
        &self,
        catalog: &Catalog,
        key: &str,
        source_path: &Path,
        source_fingerprint: &str,
        opts: SeparationOptions,
        progress: &mut dyn FnMut(f32) -> bool,
    ) -> Result<CachedStems, Error> {
        if !is_valid_key(key) {
            return Err(invalid_key_err(key));
        }
        if !progress(0.0) {
            return Err(Error::Stopped);
        }
        if let Some(hit) = self.lookup(key, opts.pref) {
            let _ = progress(1.0);
            return Ok(hit);
        }

        let mut separator = StemSeparator::new(catalog.clone());
        let out = separator.separate_full(
            source_path,
            source_fingerprint,
            opts,
            &mut |f| progress(f * 0.88),
        )?;
        // Drop the ONNX session immediately after inference to release VRAM/RAM.
        drop(separator);

        let cached = self.store_audio(
            key,
            &out.inst,
            &out.vocals,
            out.provenance,
            opts,
            &mut |f| progress(0.88 + f * 0.11),
        )?;
        let _ = progress(1.0);
        Ok(cached)
    }

    /// Evicts oldest unsaved `last_used_ms` entries until evictable cached
    /// bytes <= `budget_bytes`, keeping persistently `saved` entries outside
    /// the LRU quota and skipping currently pinned entries. Also removes
    /// leftover `.tmp` items and corrupted/incomplete entries.
    pub fn enforce_budget(&self, budget_bytes: u64) -> Result<EvictionReport, Error> {
        self.enforce_budget_keeping(budget_bytes, None)
    }

    /// Like [`Self::enforce_budget`], additionally protecting `keep_key`.
    pub fn enforce_budget_keeping(
        &self,
        budget_bytes: u64,
        keep_key: Option<&str>,
    ) -> Result<EvictionReport, Error> {
        let io = lock(&self.io_lock);
        self.enforce_budget_keeping_locked(budget_bytes, keep_key, &io)
    }

    fn enforce_budget_keeping_locked(
        &self,
        budget_bytes: u64,
        keep_key: Option<&str>,
        io_guard: &MutexGuard<'_, ()>,
    ) -> Result<EvictionReport, Error> {
        let mut report = EvictionReport {
            removed_tmp: self.cleanup_stale_tmp_locked(io_guard)?,
            ..EvictionReport::default()
        };
        let scanned = self.scan_entries();
        if scanned.is_empty() {
            return Ok(report);
        }

        let mut valid = Vec::new();
        for item in scanned {
            match item {
                ScannedEntry::Corrupt { key, dir } => {
                    if !self.is_protected(&key, keep_key)
                        && fs::remove_dir_all(long_path(&dir)).is_ok()
                    {
                        lock(&self.state).recent_touches.remove(&key);
                        report.removed_corrupt += 1;
                    }
                }
                ScannedEntry::Valid {
                    key,
                    dir,
                    meta,
                    actual_bytes,
                } => valid.push((key, dir, meta, actual_bytes)),
            }
        }

        // Persistently `saved` entries are excluded from the LRU quota so they
        // never starve normal tracks out of the cache budget.
        let mut evictable_bytes: u64 = valid
            .iter()
            .filter(|(_, _, m, _)| !m.saved)
            .map(|(_, _, _, b)| *b)
            .sum();
        if evictable_bytes <= budget_bytes {
            return Ok(report);
        }

        let touches: HashMap<String, u64> = lock(&self.state).recent_touches.clone();
        valid.sort_by(|a, b| {
            let a_used = a
                .2
                .last_used_ms
                .max(touches.get(&a.0).copied().unwrap_or(0));
            let b_used = b
                .2
                .last_used_ms
                .max(touches.get(&b.0).copied().unwrap_or(0));
            a_used
                .cmp(&b_used)
                .then_with(|| a.2.created_ms.cmp(&b.2.created_ms))
                .then_with(|| a.0.cmp(&b.0))
        });

        for (key, dir, meta, bytes) in valid {
            if evictable_bytes <= budget_bytes {
                break;
            }
            if meta.saved || self.is_protected(&key, keep_key) {
                continue;
            }
            match fs::remove_dir_all(long_path(&dir)) {
                Ok(()) => {
                    lock(&self.state).recent_touches.remove(&key);
                    evictable_bytes = evictable_bytes.saturating_sub(bytes);
                    report.evicted_entries += 1;
                    report.freed_bytes = report.freed_bytes.saturating_add(bytes);
                }
                Err(e) => log::warn!("stems: failed to evict cache entry {key}: {e}"),
            }
        }
        Ok(report)
    }

    /// Removes stale `.tmp`/`.part` files, staging directories, superseded
    /// unpinned generation directories, and dead-PID spill files under the
    /// cache root, rechecking `in_flight` right before every removal.
    pub fn cleanup_stale_tmp(&self) -> Result<usize, Error> {
        let io = lock(&self.io_lock);
        self.cleanup_stale_tmp_locked(&io)
    }

    fn cleanup_stale_tmp_locked(&self, _io_guard: &MutexGuard<'_, ()>) -> Result<usize, Error> {
        let long_root = long_path(&self.root);
        let rd = match fs::read_dir(&long_root) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(e) => return Err(e.into()),
        };

        let mut removed = 0usize;

        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = self.root.join(&name);
            let Ok(meta) = fs::symlink_metadata(long_path(&path)) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if name == SPILL_SUBDIR && meta.is_dir() {
                removed += cleanup_dead_spill_files(&path);
                continue;
            }
            if is_tmp_name(&name) {
                if !lock(&self.state).in_flight.contains(&name)
                    && remove_path_entry(&path, meta.is_dir())
                {
                    removed += 1;
                }
            } else if meta.is_dir() && is_valid_key(&name) {
                let active_gen = read_valid_entry(&path).and_then(|(m, _)| m.generation);
                let unpinned = !self.is_pinned(&name);
                let Ok(sub_rd) = fs::read_dir(long_path(&path)) else {
                    continue;
                };
                for sub in sub_rd.flatten() {
                    let sub_name = sub.file_name().to_string_lossy().into_owned();
                    let sub_path = path.join(&sub_name);
                    let Ok(sub_meta) = fs::symlink_metadata(long_path(&sub_path)) else {
                        continue;
                    };
                    if sub_meta.file_type().is_symlink() {
                        continue;
                    }
                    if is_tmp_name(&sub_name) {
                        if !lock(&self.state).in_flight.contains(&sub_name)
                            && remove_path_entry(&sub_path, sub_meta.is_dir())
                        {
                            removed += 1;
                        }
                    } else if unpinned
                        && let Some(ref cur_gen) = active_gen
                    {
                        let obsolete_gen =
                            sub_meta.is_dir() && sub_name.starts_with("g_") && &sub_name != cur_gen;
                        let obsolete_flat = sub_meta.is_file()
                            && (sub_name == INST_FILE || sub_name == VOCALS_FILE);
                        if (obsolete_gen || obsolete_flat)
                            && !lock(&self.state).in_flight.contains(&sub_name)
                            && remove_path_entry(&sub_path, sub_meta.is_dir())
                        {
                            removed += 1;
                        }
                    }
                }
            }
        }
        Ok(removed)
    }

    /// Counts valid cached entries and their combined stem audio bytes, broken
    /// down into persistently saved entries and LRU-evictable entries.
    pub fn stats(&self) -> StemCacheStats {
        let _io = lock(&self.io_lock);
        let mut stats = StemCacheStats::default();
        for item in self.scan_entries() {
            if let ScannedEntry::Valid {
                meta, actual_bytes, ..
            } = item
            {
                stats.entries += 1;
                stats.total_bytes = stats.total_bytes.saturating_add(actual_bytes);
                if meta.saved {
                    stats.saved_entries += 1;
                    stats.saved_bytes = stats.saved_bytes.saturating_add(actual_bytes);
                } else {
                    stats.evictable_entries += 1;
                    stats.evictable_bytes = stats.evictable_bytes.saturating_add(actual_bytes);
                }
            }
        }
        stats
    }

    /// Removes all non-active, non-saved entries (preserving `saved == true`
    /// offline karaoke tracks and any currently [`PinGuard`]-pinned entries,
    /// plus cleaning stale temp / corrupt directories). Used by the Storage
    /// Center's safe cache cleanup.
    pub fn clear_unsaved(&self, keep_key: Option<&str>) -> Result<EvictionReport, Error> {
        let io = lock(&self.io_lock);
        let mut report = EvictionReport {
            removed_tmp: self.cleanup_stale_tmp_locked(&io)?,
            ..EvictionReport::default()
        };
        for item in self.scan_entries() {
            match item {
                ScannedEntry::Corrupt { key, dir } => {
                    if self.is_protected(&key, keep_key) {
                        report.skipped_protected += 1;
                    } else if entry_confirmed_unsaved(&dir) {
                        match fs::remove_dir_all(long_path(&dir)) {
                            Ok(()) => {
                                lock(&self.state).recent_touches.remove(&key);
                                report.removed_corrupt += 1;
                            }
                            Err(e) => {
                                log::warn!("stems: failed to remove corrupt entry {key}: {e}");
                                report.failed_removals += 1;
                            }
                        }
                    }
                }
                ScannedEntry::Valid {
                    key,
                    dir,
                    meta,
                    actual_bytes,
                } => {
                    if meta.saved {
                        continue;
                    }
                    if self.is_protected(&key, keep_key) {
                        report.skipped_protected += 1;
                        continue;
                    }
                    match fs::remove_dir_all(long_path(&dir)) {
                        Ok(()) => {
                            lock(&self.state).recent_touches.remove(&key);
                            report.evicted_entries += 1;
                            report.freed_bytes = report.freed_bytes.saturating_add(actual_bytes);
                        }
                        Err(e) => {
                            log::warn!("stems: failed to remove cache entry {key}: {e}");
                            report.failed_removals += 1;
                        }
                    }
                }
            }
        }
        Ok(report)
    }

    /// Removes all non-active entries (including `saved == true` entries when
    /// the user explicitly clears cache in Settings, plus stale temp / corrupt
    /// directories), keeping `keep_key` and any currently [`PinGuard`]-pinned
    /// entries intact.
    pub fn clear(&self, keep_key: Option<&str>) -> Result<EvictionReport, Error> {
        let io = lock(&self.io_lock);
        let mut report = EvictionReport {
            removed_tmp: self.cleanup_stale_tmp_locked(&io)?,
            ..EvictionReport::default()
        };
        for item in self.scan_entries() {
            match item {
                ScannedEntry::Corrupt { key, dir } => {
                    if !self.is_protected(&key, keep_key)
                        && fs::remove_dir_all(long_path(&dir)).is_ok()
                    {
                        lock(&self.state).recent_touches.remove(&key);
                        report.removed_corrupt += 1;
                    }
                }
                ScannedEntry::Valid {
                    key,
                    dir,
                    actual_bytes,
                    ..
                } => {
                    if self.is_protected(&key, keep_key) {
                        continue;
                    }
                    match fs::remove_dir_all(long_path(&dir)) {
                        Ok(()) => {
                            lock(&self.state).recent_touches.remove(&key);
                            report.evicted_entries += 1;
                            report.freed_bytes = report.freed_bytes.saturating_add(actual_bytes);
                        }
                        Err(e) => log::warn!("stems: failed to remove cache entry {key}: {e}"),
                    }
                }
            }
        }
        Ok(report)
    }

    /// Removes one unpinned entry by key. Returns `Ok(true)` if removed,
    /// `Ok(false)` if missing or currently pinned.
    pub fn remove(&self, key: &str) -> Result<bool, Error> {
        if !is_valid_key(key) {
            return Err(invalid_key_err(key));
        }
        let _io = lock(&self.io_lock);
        if self.is_pinned(key) {
            return Ok(false);
        }
        let dir = self.entry_dir(key);
        let long_dir = long_path(&dir);
        match fs::symlink_metadata(&long_dir) {
            Ok(meta) if meta.file_type().is_symlink() => return Ok(false),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e.into()),
        }
        fs::remove_dir_all(&long_dir)?;
        lock(&self.state).recent_touches.remove(key);
        Ok(true)
    }

    fn is_protected(&self, key: &str, keep_key: Option<&str>) -> bool {
        keep_key == Some(key) || self.is_pinned(key)
    }

    fn scan_entries(&self) -> Vec<ScannedEntry> {
        let Ok(rd) = fs::read_dir(long_path(&self.root)) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if is_tmp_name(&name) || !is_valid_key(&name) {
                continue;
            }
            let dir = self.root.join(&name);
            let Ok(meta) = fs::symlink_metadata(long_path(&dir)) else {
                continue;
            };
            if meta.file_type().is_symlink() || !meta.is_dir() {
                continue;
            }
            match read_valid_entry(&dir) {
                Some((stem_meta, actual_bytes)) => out.push(ScannedEntry::Valid {
                    key: name,
                    dir,
                    meta: stem_meta,
                    actual_bytes,
                }),
                None => out.push(ScannedEntry::Corrupt { key: name, dir }),
            }
        }
        out
    }
}

fn cleanup_dead_spill_files(spill_dir: &Path) -> usize {
    let Ok(rd) = fs::read_dir(long_path(spill_dir)) else {
        return 0;
    };
    let my_pid = std::process::id().to_string();
    let mut removed = 0usize;
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        // Spill names are `mix_spill_<pid>_<seq>.pcm` or `prog_spill_<pid>_<seq>.pcm`.
        let belongs_to_me = name
            .strip_prefix("mix_spill_")
            .or_else(|| name.strip_prefix("prog_spill_"))
            .and_then(|rest| rest.split('_').next())
            .is_some_and(|pid| pid == my_pid);
        if belongs_to_me {
            continue;
        }
        let p = spill_dir.join(&name);
        if fs::remove_file(long_path(&p)).is_ok() {
            removed += 1;
        }
    }
    removed
}

fn prune_superseded_generations(dir: &Path, keep_gen: &str) {
    let Ok(rd) = fs::read_dir(long_path(dir)) else {
        return;
    };
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = dir.join(&name);
        let Ok(m) = fs::symlink_metadata(long_path(&path)) else {
            continue;
        };
        if m.file_type().is_symlink() {
            continue;
        }
        if m.is_dir() && name.starts_with("g_") && name != keep_gen {
            let _ = fs::remove_dir_all(long_path(&path));
        } else if m.is_file() && (name == INST_FILE || name == VOCALS_FILE) {
            let _ = fs::remove_file(long_path(&path));
        }
    }
}

fn remove_path_entry(path: &Path, is_dir: bool) -> bool {
    let long = long_path(path);
    if is_dir {
        fs::remove_dir_all(long).is_ok()
    } else {
        fs::remove_file(long).is_ok()
    }
}

fn plain_nonempty_size(path: &Path) -> Option<u64> {
    let meta = fs::symlink_metadata(long_path(path)).ok()?;
    if meta.file_type().is_file() && meta.len() > 0 {
        Some(meta.len())
    } else {
        None
    }
}

fn entry_audio_dir(dir: &Path, meta: &StemMeta) -> Option<PathBuf> {
    match &meta.generation {
        Some(gen_name) => {
            if !is_valid_key(gen_name) {
                return None;
            }
            let sub = dir.join(gen_name);
            let m = fs::symlink_metadata(long_path(&sub)).ok()?;
            if m.file_type().is_symlink() || !m.is_dir() {
                return None;
            }
            Some(sub)
        }
        None => Some(dir.to_path_buf()),
    }
}

fn read_valid_entry(dir: &Path) -> Option<(StemMeta, u64)> {
    let dir_meta = fs::symlink_metadata(long_path(dir)).ok()?;
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return None;
    }
    let meta_path = dir.join(META_FILE);
    let meta_stat = fs::symlink_metadata(long_path(&meta_path)).ok()?;
    if !meta_stat.file_type().is_file() {
        return None;
    }
    let raw = fs::read_to_string(long_path(&meta_path)).ok()?;
    let meta: StemMeta = serde_json::from_str(&raw).ok()?;
    if meta.version != META_VERSION {
        return None;
    }
    let audio_dir = entry_audio_dir(dir, &meta)?;
    let inst_len = plain_nonempty_size(&audio_dir.join(INST_FILE))?;
    let vocals_len = plain_nonempty_size(&audio_dir.join(VOCALS_FILE))?;
    Some((meta, inst_len.saturating_add(vocals_len)))
}

/// Returns `true` only when `dir`'s metadata does not mark the entry as saved:
/// either `meta.json` does not exist (`NotFound`) or it parses cleanly with
/// `saved == false`. Preserves entries whose `saved` flag is `true` or cannot
/// be established due to a transient I/O or parse failure.
fn entry_confirmed_unsaved(dir: &Path) -> bool {
    let meta_path = dir.join(META_FILE);
    match fs::symlink_metadata(long_path(&meta_path)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
        Err(_) => false,
        Ok(stat) if !stat.file_type().is_file() => false,
        Ok(_) => match fs::read_to_string(long_path(&meta_path)) {
            Ok(raw) => serde_json::from_str::<StemMeta>(&raw).is_ok_and(|m| !m.saved),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
            Err(_) => false,
        },
    }
}

fn cached_from_parts(key: &str, dir: &Path, meta: &StemMeta, actual_bytes: u64) -> CachedStems {
    let audio_dir = match &meta.generation {
        Some(g) if is_valid_key(g) => dir.join(g),
        _ => dir.to_path_buf(),
    };
    CachedStems {
        key: key.to_owned(),
        inst_path: audio_dir.join(INST_FILE),
        vocals_path: audio_dir.join(VOCALS_FILE),
        model_used: meta.model_used,
        device: meta.device,
        fallback: meta.fallback,
        source_fingerprint: meta.source_fingerprint.clone(),
        created_ms: meta.created_ms,
        last_used_ms: meta.last_used_ms,
        bytes: actual_bytes,
        frames_48k: meta.frames_48k,
        saved: meta.saved,
    }
}

// ---------------------------------------------------------------------------
// Warm model session holder & progressive chunk-streaming separation
// ---------------------------------------------------------------------------

/// One completed stereo PCM chunk emitted by [`StemSeparator::separate_progressive`].
#[derive(Clone, Debug)]
pub struct ProgressiveChunk {
    /// Sample rate of all PCM buffers (44.1 kHz).
    pub sample_rate: u32,
    /// Total frames in the full track at `sample_rate`.
    pub total_frames: usize,
    /// Nominal non-overlapping chunk stride in frames
    /// (`ROFORMER_STREAM_STEP` or `KIM_VOCAL_2_STEP`).
    pub chunk_frames: usize,
    /// Total number of chunks covering `total_frames`.
    pub total_chunks: usize,
    /// Zero-based chunk index (`0..total_chunks`).
    pub chunk_idx: usize,
    /// Number of chunks completed so far for the active model pass
    /// (`1..=total_chunks`; restarts at `1` if a runtime fallback switches models).
    pub completed_chunks: usize,
    /// Exact starting frame of this chunk in the full track (`chunk_idx * chunk_frames`).
    pub start_frame: usize,
    /// Neural separator model that produced this chunk.
    pub model_used: StemModelUsed,
    /// Actual execution device that produced this chunk.
    pub device: Device,
    /// Explicit fallback reason if separation stepped down from RoFormer GPU.
    pub fallback: Option<FallbackReason>,
    /// Shared RAM stereo mix (`Arc<[f32]>`) for normal tracks (≤6 min) so the
    /// progressive player derives `inst = (mix - voc).clamp(-1.0, 1.0)` on the
    /// fly with zero instrumental buffer duplication. `None` on disk-spilled
    /// long tracks.
    pub mix_ram: Option<(Arc<[f32]>, Arc<[f32]>)>,
    /// Planar stereo instrumental samples, populated only when `mix_ram` is
    /// `None` (disk-spilled long tracks).
    pub inst_l: Option<Vec<f32>>,
    pub inst_r: Option<Vec<f32>>,
    /// Planar stereo vocal samples.
    pub voc_l: Vec<f32>,
    pub voc_r: Vec<f32>,
}

/// Complete stereo PCM stems and provenance returned when full separation finishes.
#[derive(Clone, Debug)]
pub struct ProgressiveOutput {
    /// Full sample-aligned instrumental stem at 44.1 kHz stereo.
    pub inst: Audio,
    /// Full sample-aligned vocal stem at 44.1 kHz stereo.
    pub vocals: Audio,
    /// Model, device, fallback, and source fingerprint metadata.
    pub provenance: StemProvenance,
}

/// Metadata summary returned by zero-duplication [`StemSeparator::separate_progressive`]
/// once all chunks have been delivered via [`ProgressiveHooks::on_chunk`].
#[derive(Clone, Debug)]
pub struct ProgressiveSummary {
    pub sample_rate: u32,
    pub total_frames: usize,
    pub chunk_frames: usize,
    pub total_chunks: usize,
    pub provenance: StemProvenance,
}

/// Callbacks driving [`StemSeparator::separate_progressive`].
pub struct ProgressiveHooks<'a> {
    /// Checked before every chunk to preemptively jump to an uncomputed chunk
    /// index requested by a user seek.
    pub next_priority: &'a mut dyn FnMut() -> Option<usize>,
    /// Invoked immediately as soon as each individual chunk finishes.
    pub on_chunk: &'a mut dyn FnMut(ProgressiveChunk),
    /// Invoked when a runtime fallback switches models or devices mid-track so
    /// the caller can cancel any previously attached progressive stream, reset
    /// progress, and return the listener's live playback position in seconds.
    pub on_reset: &'a mut dyn FnMut(StemModelUsed, Device, Option<FallbackReason>) -> Option<f64>,
    /// Invoked with separation progress (`0.0..=1.0`); returning `false`
    /// cancels immediately with [`Error::Stopped`].
    pub progress: &'a mut dyn FnMut(f32) -> bool,
}

struct StreamingPass {
    model: StemModelUsed,
    device: Device,
    fallback: Option<FallbackReason>,
    reject_cpu_fallback: bool,
}

struct PassError {
    err: Error,
    failed_on_gpu: bool,
}

/// Converts a playback position in seconds into a clamped 44.1 kHz frame index.
pub fn frame_for_secs(secs: f64, rate: u32, total_frames: usize) -> usize {
    if !secs.is_finite() || secs <= 0.0 || rate == 0 || total_frames == 0 {
        return 0;
    }
    let raw = (secs * f64::from(rate)).round();
    if !raw.is_finite() || raw <= 0.0 {
        0
    } else if raw >= total_frames as f64 {
        total_frames - 1
    } else {
        raw as usize
    }
}

/// Like [`plan_separation`], additionally accounting for an already-loaded warm
/// GPU RoFormer session whose resident VRAM would otherwise reduce `free_vram`
/// and falsely trigger a downgrade on consecutive tracks.
fn plan_for_separator(
    loaded: Option<(StemModelUsed, Device)>,
    pref: StemModelPref,
    preferred_device: Device,
    roformer_ready: bool,
    kim_ready: bool,
    free_vram: Option<u64>,
    background: bool,
) -> Result<SeparationPlan, Error> {
    if loaded == Some((StemModelUsed::RoFormer, Device::Gpu))
        && preferred_device == Device::Gpu
        && roformer_ready
        && matches!(pref, StemModelPref::Auto | StemModelPref::RoFormerOnly)
    {
        return Ok(SeparationPlan {
            model: StemModelUsed::RoFormer,
            device: Device::Gpu,
            roformer_step: roformer_step(Device::Gpu, free_vram, background),
            fallback: None,
            runtime_fallback_to_kim: pref == StemModelPref::Auto && kim_ready,
        });
    }
    plan_separation(
        pref,
        preferred_device,
        roformer_ready,
        kim_ready,
        free_vram,
        background,
    )
}

/// Stateful vocal separator that holds the active ONNX model warm in VRAM/RAM
/// across consecutive tracks until [`Self::unload`] is called (or a different
/// `(model, device)` is needed).
pub struct StemSeparator {
    catalog: Catalog,
    loaded: Option<(StemModelUsed, Device, Model)>,
}

impl fmt::Debug for StemSeparator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StemSeparator")
            .field("loaded", &self.loaded_model())
            .finish()
    }
}

impl StemSeparator {
    /// Creates a separator backed by `catalog` with no model loaded yet.
    pub fn new(catalog: Catalog) -> Self {
        Self {
            catalog,
            loaded: None,
        }
    }

    /// Currently loaded `(model, device)` held in VRAM/RAM, if any.
    pub fn loaded_model(&self) -> Option<(StemModelUsed, Device)> {
        self.loaded
            .as_ref()
            .map(|(model, device, _)| (*model, *device))
    }

    /// Immediately drops the loaded ONNX session to release VRAM/RAM.
    pub fn unload(&mut self) {
        self.loaded = None;
    }

    /// Decodes `source_path` at 44.1 kHz stereo (in RAM up to ~6 min, or
    /// transparently spilled to `spill_dir` for longer mixes up to 2 h) and
    /// separates it progressively chunk-by-chunk starting at `start_pos_s`.
    ///
    /// Reuses an already-loaded `(model, device)` session if it matches (saving
    /// ~2–3 s model load on consecutive tracks), or drops the previous session
    /// before loading the new one. Keeps the session warm on completion and
    /// cancellation (`Error::Stopped`); drops it on runtime/inference failure.
    #[allow(clippy::too_many_arguments)]
    pub fn separate_progressive(
        &mut self,
        source_path: &Path,
        source_fingerprint: &str,
        start_pos_s: f64,
        spill_dir: &Path,
        opts: SeparationOptions,
        mut hooks: ProgressiveHooks<'_>,
    ) -> Result<ProgressiveSummary, Error> {
        if !(hooks.progress)(0.0) {
            return Err(Error::Stopped);
        }
        if !self.catalog.ready(ModelId::Runtime) {
            return Err(Error::Missing("ONNX Runtime"));
        }
        let plan = self.resolve_plan(opts)?;
        engine::load_runtime(&self.catalog.path(ModelId::Runtime))?;

        let mix = audio::decode_stereo_streaming(
            source_path,
            separate::RATE,
            audio::KARAOKE_MAX_SECONDS,
            audio::KARAOKE_RAM_LIMIT_FRAMES,
            spill_dir,
        )?;
        if mix.frames() == 0 {
            return Err(Error::Audio("decoded audio has no frames".into()));
        }
        if !(hooks.progress)(0.05) {
            return Err(Error::Stopped);
        }

        let start_frame = frame_for_secs(start_pos_s, mix.rate(), mix.frames());
        self.separate_audio_progressive_with_plan(
            &mix,
            source_fingerprint,
            start_frame,
            plan,
            opts,
            &mut hooks,
        )
    }

    /// Decodes `source_path` at 44.1 kHz stereo and runs full-song separation
    /// (allowing overlapping RoFormer chunks on high-VRAM GPUs when
    /// `!opts.background`). Reuses and retains the warm model session until
    /// [`Self::unload`] is called.
    pub fn separate_full(
        &mut self,
        source_path: &Path,
        source_fingerprint: &str,
        opts: SeparationOptions,
        progress: &mut dyn FnMut(f32) -> bool,
    ) -> Result<ProgressiveOutput, Error> {
        if !progress(0.0) {
            return Err(Error::Stopped);
        }
        if !self.catalog.ready(ModelId::Runtime) {
            return Err(Error::Missing("ONNX Runtime"));
        }
        let plan = self.resolve_plan(opts)?;
        engine::load_runtime(&self.catalog.path(ModelId::Runtime))?;

        let mut mix = audio::decode_for(source_path, separate::RATE, 2)?.stereo();
        if mix.frames() == 0 {
            return Err(Error::Audio("decoded audio has no frames".into()));
        }
        if !progress(0.05) {
            return Err(Error::Stopped);
        }

        let (vocals, model_used, actual_device, fallback) =
            self.run_full_separation(&mix, plan, opts, &mut |f| progress(0.05 + f * 0.90))?;

        subtract_instrumental_in_place(&mut mix, &vocals)?;
        let inst = mix;
        if !progress(1.0) {
            return Err(Error::Stopped);
        }

        Ok(ProgressiveOutput {
            inst,
            vocals,
            provenance: StemProvenance {
                model_used,
                device: actual_device,
                fallback,
                source_fingerprint: source_fingerprint.to_owned(),
                frames_48k: 0,
            },
        })
    }

    fn resolve_plan(&mut self, opts: SeparationOptions) -> Result<SeparationPlan, Error> {
        let roformer_ready = self.catalog.ready(ModelId::SeparatorDeep);
        let kim_ready = self.catalog.ready(ModelId::Separator);

        match self.loaded_model() {
            Some((_, Device::Gpu)) if opts.device == Device::Cpu => self.unload(),
            Some((StemModelUsed::KimVocal2, Device::Gpu))
                if opts.pref == StemModelPref::RoFormerOnly && roformer_ready =>
            {
                self.unload();
            }
            Some((StemModelUsed::RoFormer, Device::Gpu))
                if opts.pref == StemModelPref::KimOnly =>
            {
                self.unload();
            }
            _ => {}
        }

        let mut free_vram = engine::card_free();

        // If Kim Vocal 2 is warm on GPU and free VRAM is just shy of
        // `ROFORMER_MIN_VRAM`, releasing Kim (~400 MiB) may allow RoFormer to
        // fit cleanly on GPU in `Auto` mode.
        if opts.pref == StemModelPref::Auto
            && opts.device == Device::Gpu
            && roformer_ready
            && self.loaded_model() == Some((StemModelUsed::KimVocal2, Device::Gpu))
            && free_vram.is_some_and(|f| {
                f < ROFORMER_MIN_VRAM && f.saturating_add(1_024 << 20) >= ROFORMER_MIN_VRAM
            })
        {
            self.unload();
            free_vram = engine::card_free();
        }

        plan_for_separator(
            self.loaded_model(),
            opts.pref,
            opts.device,
            roformer_ready,
            kim_ready,
            free_vram,
            opts.background,
        )
    }

    fn ensure_model(
        &mut self,
        wanted: StemModelUsed,
        device: Device,
        threads: usize,
    ) -> Result<Device, Error> {
        if let Some((m, d, _)) = &self.loaded
            && *m == wanted
            && *d == device
        {
            return Ok(*d);
        }
        // Release any previous session before loading a new one so two
        // separator models never sit in VRAM/RAM simultaneously.
        self.loaded = None;
        let id = wanted.model_id();
        let file = self.catalog.file(id, id.model_file());
        let model = Model::load(&file, device, threads)?;
        let actual = model.device;
        self.loaded = Some((wanted, actual, model));
        Ok(actual)
    }

    fn loaded_model_mut(&mut self) -> Result<&mut Model, Error> {
        self.loaded
            .as_mut()
            .map(|(_, _, m)| m)
            .ok_or_else(|| Error::Runtime("separator model is not loaded".into()))
    }

    fn separate_audio_progressive_with_plan(
        &mut self,
        mix: &StereoAudio,
        source_fingerprint: &str,
        start_frame: usize,
        plan: SeparationPlan,
        opts: SeparationOptions,
        hooks: &mut ProgressiveHooks<'_>,
    ) -> Result<ProgressiveSummary, Error> {
        let rate = mix.rate();
        let total_frames = mix.frames();
        fn reset_start(
            hooks: &mut ProgressiveHooks<'_>,
            model: StemModelUsed,
            device: Device,
            fb: Option<FallbackReason>,
            rate: u32,
            total_frames: usize,
            fallback_frame: usize,
        ) -> usize {
            (hooks.on_reset)(model, device, fb)
                .map(|secs| frame_for_secs(secs, rate, total_frames))
                .unwrap_or(fallback_frame)
        }

        let (model_used, actual_device, fallback) = match plan.model {
            StemModelUsed::RoFormer => {
                let first = self.run_streaming_pass(
                    mix,
                    start_frame,
                    StreamingPass {
                        model: StemModelUsed::RoFormer,
                        device: plan.device,
                        fallback: plan.fallback,
                        reject_cpu_fallback: plan.runtime_fallback_to_kim,
                    },
                    opts,
                    hooks,
                );
                match first {
                    Ok((dev, fb)) => (StemModelUsed::RoFormer, dev, fb),
                    Err(PassError {
                        err: Error::Stopped,
                        ..
                    }) => return Err(Error::Stopped),
                    Err(PassError { err, .. }) if plan.runtime_fallback_to_kim => {
                        log::warn!(
                            "stems: Mel-Band RoFormer failed ({err}), falling back to Kim Vocal 2"
                        );
                        let fb = Some(FallbackReason::RoFormerFailed);
                        let kim_start = reset_start(
                            hooks,
                            StemModelUsed::KimVocal2,
                            opts.device,
                            fb,
                            rate,
                            total_frames,
                            start_frame,
                        );
                        let kim_res = self.run_streaming_pass(
                            mix,
                            kim_start,
                            StreamingPass {
                                model: StemModelUsed::KimVocal2,
                                device: opts.device,
                                fallback: fb,
                                reject_cpu_fallback: false,
                            },
                            opts,
                            hooks,
                        );
                        match kim_res {
                            Ok((dev, fb)) => (StemModelUsed::KimVocal2, dev, fb),
                            Err(PassError {
                                err: Error::Stopped,
                                ..
                            }) => return Err(Error::Stopped),
                            Err(PassError {
                                err: kim_err,
                                failed_on_gpu: true,
                            }) => {
                                log::warn!(
                                    "stems: Kim Vocal 2 fallback failed on GPU ({kim_err}), retrying on CPU"
                                );
                                let cpu_start = reset_start(
                                    hooks,
                                    StemModelUsed::KimVocal2,
                                    Device::Cpu,
                                    fb,
                                    rate,
                                    total_frames,
                                    kim_start,
                                );
                                let (dev, fb) = self
                                    .run_streaming_pass(
                                        mix,
                                        cpu_start,
                                        StreamingPass {
                                            model: StemModelUsed::KimVocal2,
                                            device: Device::Cpu,
                                            fallback: fb,
                                            reject_cpu_fallback: false,
                                        },
                                        opts,
                                        hooks,
                                    )
                                    .map_err(|pe| pe.err)?;
                                (StemModelUsed::KimVocal2, dev, fb)
                            }
                            Err(PassError { err, .. }) => return Err(err),
                        }
                    }
                    Err(PassError {
                        err,
                        failed_on_gpu: true,
                    }) => {
                        // Covers both `RoFormerOnly` and `Auto` when KimVocal2 is not downloaded.
                        log::warn!(
                            "stems: Mel-Band RoFormer failed on GPU ({err}), retrying on CPU"
                        );
                        let fb = Some(FallbackReason::RoFormerFailed);
                        let cpu_start = reset_start(
                            hooks,
                            StemModelUsed::RoFormer,
                            Device::Cpu,
                            fb,
                            rate,
                            total_frames,
                            start_frame,
                        );
                        let (dev, fb) = self
                            .run_streaming_pass(
                                mix,
                                cpu_start,
                                StreamingPass {
                                    model: StemModelUsed::RoFormer,
                                    device: Device::Cpu,
                                    fallback: fb,
                                    reject_cpu_fallback: false,
                                },
                                opts,
                                hooks,
                            )
                            .map_err(|pe| pe.err)?;
                        (StemModelUsed::RoFormer, dev, fb)
                    }
                    Err(PassError { err, .. }) => return Err(err),
                }
            }
            StemModelUsed::KimVocal2 => {
                let first = self.run_streaming_pass(
                    mix,
                    start_frame,
                    StreamingPass {
                        model: StemModelUsed::KimVocal2,
                        device: plan.device,
                        fallback: plan.fallback,
                        reject_cpu_fallback: false,
                    },
                    opts,
                    hooks,
                );
                match first {
                    Ok((dev, fb)) => (StemModelUsed::KimVocal2, dev, fb),
                    Err(PassError {
                        err: Error::Stopped,
                        ..
                    }) => return Err(Error::Stopped),
                    Err(PassError {
                        err,
                        failed_on_gpu: true,
                    }) => {
                        log::warn!(
                            "stems: Kim Vocal 2 failed on GPU ({err}), retrying on CPU"
                        );
                        let cpu_start = reset_start(
                            hooks,
                            StemModelUsed::KimVocal2,
                            Device::Cpu,
                            plan.fallback,
                            rate,
                            total_frames,
                            start_frame,
                        );
                        let (dev, fb) = self
                            .run_streaming_pass(
                                mix,
                                cpu_start,
                                StreamingPass {
                                    model: StemModelUsed::KimVocal2,
                                    device: Device::Cpu,
                                    fallback: plan.fallback,
                                    reject_cpu_fallback: false,
                                },
                                opts,
                                hooks,
                            )
                            .map_err(|pe| pe.err)?;
                        (StemModelUsed::KimVocal2, dev, fb)
                    }
                    Err(PassError { err, .. }) => return Err(err),
                }
            }
        };

        let chunk_frames = model_used.streaming_chunk_frames();
        let total_chunks = total_frames.div_ceil(chunk_frames);
        Ok(ProgressiveSummary {
            sample_rate: rate,
            total_frames,
            chunk_frames,
            total_chunks,
            provenance: StemProvenance {
                model_used,
                device: actual_device,
                fallback,
                source_fingerprint: source_fingerprint.to_owned(),
                frames_48k: 0,
            },
        })
    }

    fn run_streaming_pass(
        &mut self,
        mix: &StereoAudio,
        start_frame: usize,
        pass: StreamingPass,
        opts: SeparationOptions,
        hooks: &mut ProgressiveHooks<'_>,
    ) -> Result<(Device, Option<FallbackReason>), PassError> {
        let actual_device = self
            .ensure_model(pass.model, pass.device, opts.threads)
            .map_err(|err| PassError {
                err,
                failed_on_gpu: false,
            })?;

        if pass.reject_cpu_fallback && pass.device == Device::Gpu && actual_device != Device::Gpu {
            self.loaded = None;
            return Err(PassError {
                err: Error::Runtime("DirectML unavailable for Mel-Band RoFormer".into()),
                failed_on_gpu: false,
            });
        }

        let effective_fallback = pass.fallback.or_else(|| {
            (pass.model == StemModelUsed::RoFormer
                && pass.device == Device::Gpu
                && actual_device != Device::Gpu)
                .then_some(FallbackReason::RoFormerFailed)
        });

        let sample_rate = mix.rate();
        let total_frames = mix.frames();
        let chunk_frames = pass.model.streaming_chunk_frames();
        let total_chunks = total_frames.div_ceil(chunk_frames);
        let emit_inst = mix.is_spilled();
        let mut mix_ram_once = mix.ram_slices();
        let mut completed = 0usize;

        let ProgressiveHooks {
            next_priority,
            on_chunk,
            on_reset: _,
            progress,
        } = hooks;
        let next_priority = &mut **next_priority;
        let on_chunk = &mut **on_chunk;
        let progress = &mut **progress;

        let mut emit_chunk = |chunk_idx: usize,
                              chunk_start: usize,
                              inst_opt: Option<(Vec<f32>, Vec<f32>)>,
                              voc_l: Vec<f32>,
                              voc_r: Vec<f32>| {
            completed += 1;
            let (inst_l, inst_r) = match inst_opt {
                Some((l, r)) => (Some(l), Some(r)),
                None => (None, None),
            };
            on_chunk(ProgressiveChunk {
                sample_rate,
                total_frames,
                chunk_frames,
                total_chunks,
                chunk_idx,
                completed_chunks: completed,
                start_frame: chunk_start,
                model_used: pass.model,
                device: actual_device,
                fallback: effective_fallback,
                mix_ram: mix_ram_once.take(),
                inst_l,
                inst_r,
                voc_l,
                voc_r,
            });
        };
        let mut report_progress = |f: f32| -> bool { progress(0.05 + f * 0.95) };

        let model = self.loaded_model_mut().map_err(|err| PassError {
            err,
            failed_on_gpu: false,
        })?;
        let res = match pass.model {
            StemModelUsed::RoFormer => separate::vocals_roformer_streaming_stereo(
                model,
                mix,
                false,
                emit_inst,
                start_frame,
                next_priority,
                &mut emit_chunk,
                &mut report_progress,
            ),
            StemModelUsed::KimVocal2 => separate::vocals_streaming_stereo(
                model,
                KIM_VOCAL_2,
                mix,
                emit_inst,
                start_frame,
                next_priority,
                &mut emit_chunk,
                &mut report_progress,
            ),
        };

        match res {
            Ok(()) => Ok((actual_device, effective_fallback)),
            Err(Error::Stopped) => Err(PassError {
                err: Error::Stopped,
                failed_on_gpu: false,
            }),
            Err(err) => {
                self.loaded = None;
                Err(PassError {
                    err,
                    failed_on_gpu: actual_device == Device::Gpu,
                })
            }
        }
    }

    fn run_full_separation(
        &mut self,
        mix: &Audio,
        plan: SeparationPlan,
        opts: SeparationOptions,
        progress: &mut dyn FnMut(f32) -> bool,
    ) -> Result<(Audio, StemModelUsed, Device, Option<FallbackReason>), Error> {
        match plan.model {
            StemModelUsed::RoFormer => {
                match self.run_full_roformer(mix, plan, opts, progress) {
                    Ok((vocals, device, fallback)) => {
                        Ok((vocals, StemModelUsed::RoFormer, device, fallback))
                    }
                    Err(Error::Stopped) => Err(Error::Stopped),
                    Err(e) if plan.runtime_fallback_to_kim => {
                        log::warn!(
                            "stems: Mel-Band RoFormer failed ({e}), falling back to Kim Vocal 2"
                        );
                        let (vocals, device) =
                            self.run_full_kim(mix, opts.device, opts.threads, progress)?;
                        Ok((
                            vocals,
                            StemModelUsed::KimVocal2,
                            device,
                            Some(FallbackReason::RoFormerFailed),
                        ))
                    }
                    Err(e) => Err(e),
                }
            }
            StemModelUsed::KimVocal2 => {
                let (vocals, device) =
                    self.run_full_kim(mix, plan.device, opts.threads, progress)?;
                Ok((vocals, StemModelUsed::KimVocal2, device, plan.fallback))
            }
        }
    }

    fn run_full_roformer(
        &mut self,
        mix: &Audio,
        plan: SeparationPlan,
        opts: SeparationOptions,
        progress: &mut dyn FnMut(f32) -> bool,
    ) -> Result<(Audio, Device, Option<FallbackReason>), Error> {
        let actual_device =
            self.ensure_model(StemModelUsed::RoFormer, plan.device, opts.threads)?;

        if plan.runtime_fallback_to_kim && plan.device == Device::Gpu && actual_device != Device::Gpu
        {
            self.loaded = None;
            return Err(Error::Runtime(
                "DirectML unavailable for Mel-Band RoFormer".into(),
            ));
        }

        let step = if actual_device == plan.device {
            plan.roformer_step
        } else {
            roformer_step(actual_device, None, opts.background)
        };
        let model = self.loaded_model_mut()?;
        let res = separate::vocals_roformer_ref(model, mix, step, false, progress);

        match res {
            Ok(vocals) => {
                let fallback = plan.fallback.or_else(|| {
                    (plan.device == Device::Gpu && actual_device != Device::Gpu)
                        .then_some(FallbackReason::RoFormerFailed)
                });
                Ok((vocals, actual_device, fallback))
            }
            Err(Error::Stopped) => Err(Error::Stopped),
            Err(e) if !plan.runtime_fallback_to_kim && actual_device == Device::Gpu => {
                // Covers both `RoFormerOnly` and `Auto` when KimVocal2 is not downloaded.
                self.loaded = None;
                log::warn!("stems: Mel-Band RoFormer failed on GPU ({e}), retrying on CPU");
                let cpu_dev =
                    self.ensure_model(StemModelUsed::RoFormer, Device::Cpu, opts.threads)?;
                let cpu_step = roformer_step(Device::Cpu, None, opts.background);
                let cpu_model = self.loaded_model_mut()?;
                let cpu_res = separate::vocals_roformer_ref(cpu_model, mix, cpu_step, false, progress);
                if let Err(err) = &cpu_res
                    && !matches!(err, Error::Stopped)
                {
                    self.loaded = None;
                }
                Ok((cpu_res?, cpu_dev, Some(FallbackReason::RoFormerFailed)))
            }
            Err(e) => {
                self.loaded = None;
                Err(e)
            }
        }
    }

    fn run_full_kim(
        &mut self,
        mix: &Audio,
        device: Device,
        threads: usize,
        progress: &mut dyn FnMut(f32) -> bool,
    ) -> Result<(Audio, Device), Error> {
        let actual_device = self.ensure_model(StemModelUsed::KimVocal2, device, threads)?;
        let model = self.loaded_model_mut()?;
        let res = separate::vocals_ref(model, KIM_VOCAL_2, mix, progress);
        match res {
            Ok(vocals) => Ok((vocals, actual_device)),
            Err(Error::Stopped) => Err(Error::Stopped),
            Err(e) if actual_device == Device::Gpu => {
                self.loaded = None;
                log::warn!("stems: Kim Vocal 2 failed on GPU ({e}), retrying on CPU");
                let cpu_dev = self.ensure_model(StemModelUsed::KimVocal2, Device::Cpu, threads)?;
                let cpu_model = self.loaded_model_mut()?;
                let cpu_res = separate::vocals_ref(cpu_model, KIM_VOCAL_2, mix, progress);
                if let Err(err) = &cpu_res
                    && !matches!(err, Error::Stopped)
                {
                    self.loaded = None;
                }
                Ok((cpu_res?, cpu_dev))
            }
            Err(e) => {
                self.loaded = None;
                Err(e)
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::ops::ControlFlow;

    use nikgob_import::decode::{PcmSpec, decode_file};

    use super::*;

    fn write_dummy_stems(dir: &Path, inst_bytes: usize, vocals_bytes: usize) -> (PathBuf, PathBuf) {
        let inst = dir.join("src_inst.opus");
        let vocals = dir.join("src_vocals.opus");
        fs::write(&inst, vec![0xA5u8; inst_bytes]).unwrap();
        fs::write(&vocals, vec![0x5Au8; vocals_bytes]).unwrap();
        (inst, vocals)
    }

    fn prov(model: StemModelUsed, fallback: Option<FallbackReason>, fp: &str) -> StemProvenance {
        StemProvenance {
            model_used: model,
            device: Device::Gpu,
            fallback,
            source_fingerprint: fp.to_owned(),
            frames_48k: 48_000,
        }
    }

    #[test]
    fn auto_policy_selects_roformer_with_safe_overlap_and_falls_back_explicitly() {
        // Ample VRAM foreground -> RoFormer GPU with half-chunk overlap.
        let p = plan_separation(
            StemModelPref::Auto,
            Device::Gpu,
            true,
            true,
            Some(ROFORMER_OVERLAP_VRAM),
            false,
        )
        .unwrap();
        assert_eq!(p.model, StemModelUsed::RoFormer);
        assert_eq!(p.device, Device::Gpu);
        assert_eq!(p.roformer_step, ROFORMER_CHUNK / 2);
        assert_eq!(p.fallback, None);
        assert!(p.runtime_fallback_to_kim);

        // Enough VRAM to fit RoFormer (>= 3,800 MiB, e.g. 4,000 MiB on 8 GB GPU)
        // but below overlap threshold (< 6,800 MiB) -> stays on GPU without overlap.
        let tight = plan_separation(
            StemModelPref::Auto,
            Device::Gpu,
            true,
            true,
            Some(4_000 << 20),
            false,
        )
        .unwrap();
        assert_eq!(tight.model, StemModelUsed::RoFormer);
        assert_eq!(tight.device, Device::Gpu);
        assert_eq!(tight.roformer_step, ROFORMER_CHUNK);
        assert_eq!(tight.fallback, None);

        let exact_min = plan_separation(
            StemModelPref::Auto,
            Device::Gpu,
            true,
            true,
            Some(ROFORMER_MIN_VRAM),
            false,
        )
        .unwrap();
        assert_eq!(exact_min.model, StemModelUsed::RoFormer);
        assert_eq!(exact_min.device, Device::Gpu);
        assert_eq!(exact_min.roformer_step, ROFORMER_CHUNK);
        assert_eq!(exact_min.fallback, None);

        // Background pre-separation disables overlap even with plenty of VRAM.
        let bg = plan_separation(
            StemModelPref::Auto,
            Device::Gpu,
            true,
            true,
            Some(12_000 << 20),
            true,
        )
        .unwrap();
        assert_eq!(bg.model, StemModelUsed::RoFormer);
        assert_eq!(bg.roformer_step, ROFORMER_CHUNK);

        // Low VRAM -> falls back to Kim Vocal 2 with explicit LowVram reason.
        let low = plan_separation(
            StemModelPref::Auto,
            Device::Gpu,
            true,
            true,
            Some(ROFORMER_MIN_VRAM - 1),
            false,
        )
        .unwrap();
        assert_eq!(low.model, StemModelUsed::KimVocal2);
        assert_eq!(low.device, Device::Gpu);
        assert_eq!(low.fallback, Some(FallbackReason::LowVram));
        assert!(!low.runtime_fallback_to_kim);

        // Unknown VRAM on GPU -> conservatively treated as LowVram in Auto.
        let unknown = plan_separation(StemModelPref::Auto, Device::Gpu, true, true, None, false)
            .unwrap();
        assert_eq!(unknown.model, StemModelUsed::KimVocal2);
        assert_eq!(unknown.fallback, Some(FallbackReason::LowVram));

        // RoFormer missing -> Kim Vocal 2 with ModelNotDownloaded reason.
        let missing_rf = plan_separation(
            StemModelPref::Auto,
            Device::Gpu,
            false,
            true,
            Some(12_000 << 20),
            false,
        )
        .unwrap();
        assert_eq!(missing_rf.model, StemModelUsed::KimVocal2);
        assert_eq!(missing_rf.fallback, Some(FallbackReason::ModelNotDownloaded));

        // CPU device in Auto -> Kim Vocal 2 with CpuDevice reason.
        let cpu = plan_separation(StemModelPref::Auto, Device::Cpu, true, true, None, false)
            .unwrap();
        assert_eq!(cpu.model, StemModelUsed::KimVocal2);
        assert_eq!(cpu.device, Device::Cpu);
        assert_eq!(cpu.fallback, Some(FallbackReason::CpuDevice));

        // Only RoFormer downloaded + tight VRAM -> runs RoFormer on CPU (never spills VRAM).
        let rf_only_installed = plan_separation(
            StemModelPref::Auto,
            Device::Gpu,
            true,
            false,
            Some(3_000 << 20),
            false,
        )
        .unwrap();
        assert_eq!(rf_only_installed.model, StemModelUsed::RoFormer);
        assert_eq!(rf_only_installed.device, Device::Cpu);
        assert_eq!(rf_only_installed.fallback, Some(FallbackReason::LowVram));

        // Neither model ready -> Missing error (no Mid-Side fallback!).
        assert!(matches!(
            plan_separation(StemModelPref::Auto, Device::Gpu, false, false, Some(12_000 << 20), false),
            Err(Error::Missing("Mel-Band RoFormer"))
        ));
        assert!(matches!(
            plan_separation(StemModelPref::Auto, Device::Gpu, false, false, Some(2_000 << 20), false),
            Err(Error::Missing("Kim Vocal 2"))
        ));
    }

    #[test]
    fn roformer_only_and_kim_only_policies_are_strict() {
        // RoFormerOnly never silently downgrades to Kim Vocal 2 when missing.
        assert!(matches!(
            plan_separation(StemModelPref::RoFormerOnly, Device::Gpu, false, true, Some(12_000 << 20), false),
            Err(Error::Missing("Mel-Band RoFormer"))
        ));

        // RoFormerOnly with 3,000 MiB free (>= 2,800 MiB) stays on GPU without overlap.
        let rf_3gb = plan_separation(
            StemModelPref::RoFormerOnly,
            Device::Gpu,
            true,
            true,
            Some(3_000 << 20),
            false,
        )
        .unwrap();
        assert_eq!(rf_3gb.model, StemModelUsed::RoFormer);
        assert_eq!(rf_3gb.device, Device::Gpu);
        assert_eq!(rf_3gb.roformer_step, ROFORMER_CHUNK);
        assert_eq!(rf_3gb.fallback, None);
        assert!(!rf_3gb.runtime_fallback_to_kim);

        // RoFormerOnly with unknown VRAM still attempts GPU (falls back at runtime if DirectML fails).
        let rf_unknown_vram = plan_separation(
            StemModelPref::RoFormerOnly,
            Device::Gpu,
            true,
            true,
            None,
            false,
        )
        .unwrap();
        assert_eq!(rf_unknown_vram.model, StemModelUsed::RoFormer);
        assert_eq!(rf_unknown_vram.device, Device::Gpu);
        assert_eq!(rf_unknown_vram.roformer_step, ROFORMER_CHUNK);
        assert_eq!(rf_unknown_vram.fallback, None);

        // RoFormerOnly below 2,800 MiB runs RoFormer on CPU (NEVER with 2x overlap!).
        let rf_cpu = plan_separation(
            StemModelPref::RoFormerOnly,
            Device::Gpu,
            true,
            true,
            Some(ROFORMER_ONLY_GPU_MIN_VRAM - 1),
            false,
        )
        .unwrap();
        assert_eq!(rf_cpu.model, StemModelUsed::RoFormer);
        assert_eq!(rf_cpu.device, Device::Cpu);
        assert_eq!(rf_cpu.roformer_step, ROFORMER_CHUNK);
        assert_eq!(rf_cpu.fallback, Some(FallbackReason::LowVram));
        assert!(!rf_cpu.runtime_fallback_to_kim);

        // RoFormerOnly on explicit CPU has no fallback badge and NEVER uses 2x overlap.
        let rf_explicit_cpu = plan_separation(
            StemModelPref::RoFormerOnly,
            Device::Cpu,
            true,
            true,
            None,
            false,
        )
        .unwrap();
        assert_eq!(rf_explicit_cpu.model, StemModelUsed::RoFormer);
        assert_eq!(rf_explicit_cpu.device, Device::Cpu);
        assert_eq!(rf_explicit_cpu.roformer_step, ROFORMER_CHUNK);
        assert_eq!(rf_explicit_cpu.fallback, None);

        // CPU NEVER uses ROFORMER_CHUNK / 2 overlap regardless of VRAM or background flag.
        assert_eq!(roformer_step(Device::Cpu, None, false), ROFORMER_CHUNK);
        assert_eq!(roformer_step(Device::Cpu, Some(24_000 << 20), false), ROFORMER_CHUNK);
        assert_eq!(roformer_step(Device::Cpu, Some(24_000 << 20), true), ROFORMER_CHUNK);
        assert_eq!(roformer_step(Device::Gpu, Some(ROFORMER_OVERLAP_VRAM), false), ROFORMER_CHUNK / 2);
        assert_eq!(roformer_step(Device::Gpu, Some(ROFORMER_OVERLAP_VRAM - 1), false), ROFORMER_CHUNK);
        assert_eq!(roformer_step(Device::Gpu, Some(ROFORMER_OVERLAP_VRAM), true), ROFORMER_CHUNK);
        assert_eq!(roformer_step(Device::Gpu, None, false), ROFORMER_CHUNK);

        // RoFormerOnly on tight GPU (6,000 MiB) uses GPU without overlap.
        let rf_tight = plan_separation(
            StemModelPref::RoFormerOnly,
            Device::Gpu,
            true,
            true,
            Some(6_000 << 20),
            false,
        )
        .unwrap();
        assert_eq!(rf_tight.model, StemModelUsed::RoFormer);
        assert_eq!(rf_tight.device, Device::Gpu);
        assert_eq!(rf_tight.roformer_step, ROFORMER_CHUNK);
        assert_eq!(rf_tight.fallback, None);

        // KimOnly always chooses Kim Vocal 2 and fails if Kim is missing.
        let kim = plan_separation(
            StemModelPref::KimOnly,
            Device::Gpu,
            true,
            true,
            Some(16_000 << 20),
            false,
        )
        .unwrap();
        assert_eq!(kim.model, StemModelUsed::KimVocal2);
        assert_eq!(kim.device, Device::Gpu);
        assert_eq!(kim.fallback, None);

        assert!(matches!(
            plan_separation(StemModelPref::KimOnly, Device::Gpu, true, false, Some(16_000 << 20), false),
            Err(Error::Missing("Kim Vocal 2"))
        ));

        // required_model matches policy + VRAM.
        assert_eq!(
            required_model(StemModelPref::Auto, Device::Gpu, Some(ROFORMER_MIN_VRAM)),
            ModelId::SeparatorDeep
        );
        assert_eq!(
            required_model(StemModelPref::Auto, Device::Gpu, Some(ROFORMER_MIN_VRAM - 1)),
            ModelId::Separator
        );
        assert_eq!(required_model(StemModelPref::Auto, Device::Cpu, None), ModelId::Separator);
        assert_eq!(
            required_model(StemModelPref::RoFormerOnly, Device::Cpu, None),
            ModelId::SeparatorDeep
        );
        assert_eq!(
            required_model(StemModelPref::KimOnly, Device::Gpu, Some(16_000 << 20)),
            ModelId::Separator
        );
    }

    #[test]
    fn instrumental_subtraction_is_sample_aligned_clamped_and_sanitized() {
        let mix = Audio {
            rate: separate::RATE,
            channels: vec![
                vec![0.5, 0.8, -0.8, f32::NAN, 0.25],
                vec![-0.3, 0.9, -0.9, 0.4, f32::INFINITY],
            ],
        };
        let vocals = Audio {
            rate: separate::RATE,
            channels: vec![
                vec![0.2, -0.6, 0.7, 0.1, f32::NEG_INFINITY],
                vec![-0.1, -0.5, 0.6, f32::NAN, 0.2],
            ],
        };

        let inst = compute_instrumental(&mix, &vocals).unwrap();
        assert_eq!(inst.rate, separate::RATE);
        assert_eq!(inst.channels.len(), 2);
        let expected_l = [0.3f32, 1.0, -1.0, -0.1, 0.25];
        let expected_r = [-0.2f32, 1.0, -1.0, 0.4, -0.2];
        for (i, (&el, &er)) in expected_l.iter().zip(&expected_r).enumerate() {
            assert!((inst.channels[0][i] - el).abs() < 1e-6, "L[{i}]");
            assert!((inst.channels[1][i] - er).abs() < 1e-6, "R[{i}]");
        }

        // Exact reconstruction for in-range samples: inst + vocals == mix.
        assert!(((inst.channels[0][0] + vocals.channels[0][0]) - mix.channels[0][0]).abs() < 1e-6);
        assert!(((inst.channels[1][0] + vocals.channels[1][0]) - mix.channels[1][0]).abs() < 1e-6);

        // In-place variant produces identical output.
        let mut mix_mut = mix.clone();
        subtract_instrumental_in_place(&mut mix_mut, &vocals).unwrap();
        assert_eq!(mix_mut.channels, inst.channels);

        // Mismatched shapes/rates error cleanly instead of panicking.
        let short = Audio {
            rate: separate::RATE,
            channels: vec![vec![0.0; 2], vec![0.0; 2]],
        };
        assert!(matches!(compute_instrumental(&mix, &short), Err(Error::Audio(_))));
        let wrong_rate = Audio {
            rate: 48_000,
            channels: vocals.channels.clone(),
        };
        assert!(matches!(compute_instrumental(&mix, &wrong_rate), Err(Error::Audio(_))));
    }

    #[test]
    fn opus_stem_encoding_roundtrip_keeps_exact_grid_and_cancellation_cleans_up() {
        let dir = tempfile::tempdir().unwrap();
        let cache = StemCache::new(dir.path().join("stems"));
        let rate = separate::RATE;
        let frames = rate as usize; // 1.0 s at 44.1 kHz

        // Distinct stereo instrumental + centered vocal tone.
        let mut inst_l = Vec::with_capacity(frames);
        let mut inst_r = Vec::with_capacity(frames);
        let mut voc = Vec::with_capacity(frames);
        for i in 0..frames {
            let t = i as f32 / rate as f32;
            inst_l.push((t * 440.0 * std::f32::consts::TAU).sin() * 0.35);
            inst_r.push((t * 660.0 * std::f32::consts::TAU).sin() * 0.35);
            voc.push((t * 1000.0 * std::f32::consts::TAU).sin() * 0.30);
        }
        let mix = Audio {
            rate,
            channels: vec![
                inst_l.iter().zip(&voc).map(|(a, b)| a + b).collect(),
                inst_r.iter().zip(&voc).map(|(a, b)| a + b).collect(),
            ],
        };
        let vocals = Audio {
            rate,
            channels: vec![voc.clone(), voc],
        };
        let inst = compute_instrumental(&mix, &vocals).unwrap();

        let key = StemCache::cache_key("track-1", "fp-abc");
        let cached = cache
            .store_audio(
                &key,
                &inst,
                &vocals,
                prov(StemModelUsed::RoFormer, None, "fp-abc"),
                SeparationOptions::default(),
                &mut |_| true,
            )
            .unwrap();
        assert_eq!(cached.frames_48k, 48_000);
        assert!(cached.bytes > 10_000, "bytes={}", cached.bytes);
        assert!(cached.inst_path.is_file());
        assert!(cached.vocals_path.is_file());

        // Decode both files back via nikgob-import's Symphonia+ropus pipeline.
        let decode_all = |path: &Path| -> (Vec<f32>, PcmSpec) {
            let mut pcm = Vec::new();
            let spec = decode_file(path, &mut |chunk, _| {
                pcm.extend_from_slice(chunk);
                ControlFlow::Continue(())
            })
            .unwrap();
            (pcm, spec)
        };
        let (inst_pcm, inst_spec) = decode_all(&cached.inst_path);
        let (voc_pcm, voc_spec) = decode_all(&cached.vocals_path);
        assert_eq!(inst_spec, PcmSpec { sample_rate: 48_000, channels: 2 });
        assert_eq!(voc_spec, PcmSpec { sample_rate: 48_000, channels: 2 });
        let inst_frames = inst_pcm.len() / 2;
        let voc_frames = voc_pcm.len() / 2;
        assert_eq!(inst_frames, voc_frames, "stems must share exact 48 kHz frame grid");
        assert!(inst_frames.abs_diff(48_000) <= 2, "decoded {inst_frames} frames");

        // Verify audio energy survived on both stems in the middle half-second.
        let mid_rms = |pcm: &[f32]| -> f64 {
            let s = &pcm[24_000..72_000];
            (s.iter().map(|v| f64::from(*v) * f64::from(*v)).sum::<f64>() / s.len() as f64).sqrt()
        };
        assert!((mid_rms(&inst_pcm) - 0.35 / std::f64::consts::SQRT_2).abs() < 0.03);
        assert!((mid_rms(&voc_pcm) - 0.30 / std::f64::consts::SQRT_2).abs() < 0.03);

        // Cancellation mid-encode aborts cleanly and leaves no entry or stale tmp.
        let cancel_key = StemCache::cache_key("track-2", "fp-cancel");
        let mut calls = 0usize;
        let err = cache
            .store_audio(
                &cancel_key,
                &inst,
                &vocals,
                prov(StemModelUsed::KimVocal2, Some(FallbackReason::LowVram), "fp-cancel"),
                SeparationOptions::default(),
                &mut |_| {
                    calls += 1;
                    calls < 2
                },
            )
            .unwrap_err();
        assert!(matches!(err, Error::Stopped));
        assert!(cache.lookup(&cancel_key, StemModelPref::Auto).is_none());
        assert_eq!(cache.cleanup_stale_tmp().unwrap(), 0);
    }

    #[test]
    fn key_validation_blocks_path_traversal_and_reserved_names() {
        assert!(is_valid_key("0123456789abcdef"));
        assert!(is_valid_key("track-42_v1"));
        assert!(!is_valid_key(""));
        assert!(!is_valid_key("."));
        assert!(!is_valid_key(".."));
        assert!(!is_valid_key("../escape"));
        assert!(!is_valid_key("a/b"));
        assert!(!is_valid_key(r"a\b"));
        assert!(!is_valid_key("entry.tmp"));
        assert!(!is_valid_key("CON"));
        assert!(!is_valid_key("nul"));
        assert!(!is_valid_key("COM1"));
        assert!(!is_valid_key("трек"));
        assert!(!is_valid_key(&"a".repeat(129)));

        // Deterministic, collision-free framing.
        let k1 = StemCache::cache_key("ab", "c");
        let k2 = StemCache::cache_key("a", "bc");
        assert_ne!(k1, k2);
        assert_eq!(k1, StemCache::cache_key("ab", "c"));
        assert_eq!(k1.len(), 32);
        assert!(is_valid_key(&k1));

        let dir = tempfile::tempdir().unwrap();
        let cache = StemCache::new(dir.path().join("stems"));
        let (inst, vocals) = write_dummy_stems(dir.path(), 128, 128);
        assert!(cache.lookup("../escape", StemModelPref::Auto).is_none());
        assert!(cache.pin("../escape").is_err());
        assert!(cache.remove("../escape").is_err());
        assert!(
            cache
                .store("../escape", &inst, &vocals, prov(StemModelUsed::RoFormer, None, "fp"), 10_000)
                .is_err()
        );
    }

    #[test]
    fn preference_upgrade_from_kim_to_roformer_replaces_entry_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let cache = StemCache::new(dir.path().join("stems"));
        let (inst_a, vocals_a) = write_dummy_stems(dir.path(), 500, 400);
        let key = StemCache::cache_key("song-7", "fp-1");

        // Store initial Kim Vocal 2 entry (Auto fallback due to low VRAM).
        cache
            .store(
                &key,
                &inst_a,
                &vocals_a,
                prov(StemModelUsed::KimVocal2, Some(FallbackReason::LowVram), "fp-1"),
                DEFAULT_CACHE_BUDGET_BYTES,
            )
            .unwrap();

        let hit_auto = cache.lookup(&key, StemModelPref::Auto).unwrap();
        assert_eq!(hit_auto.model_used, StemModelUsed::KimVocal2);
        assert_eq!(hit_auto.fallback, Some(FallbackReason::LowVram));
        assert!(cache.lookup(&key, StemModelPref::KimOnly).is_some());
        // Switching to RoFormerOnly yields a clean cache miss for upgrade.
        assert!(cache.lookup(&key, StemModelPref::RoFormerOnly).is_none());

        // Upgrade same key to RoFormer.
        let (inst_b, vocals_b) = write_dummy_stems(dir.path(), 700, 600);
        cache
            .store(
                &key,
                &inst_b,
                &vocals_b,
                prov(StemModelUsed::RoFormer, None, "fp-1"),
                DEFAULT_CACHE_BUDGET_BYTES,
            )
            .unwrap();

        let upgraded = cache.lookup(&key, StemModelPref::RoFormerOnly).unwrap();
        assert_eq!(upgraded.model_used, StemModelUsed::RoFormer);
        assert_eq!(upgraded.fallback, None);
        assert_eq!(upgraded.bytes, 1_300);
        assert!(cache.lookup(&key, StemModelPref::Auto).is_some());
        assert!(cache.lookup(&key, StemModelPref::KimOnly).is_none());
        assert_eq!(
            cache.stats(),
            StemCacheStats {
                entries: 1,
                total_bytes: 1_300,
                saved_entries: 0,
                saved_bytes: 0,
                evictable_entries: 1,
                evictable_bytes: 1_300,
            }
        );
    }

    #[test]
    fn lru_eviction_order_respects_lookup_touches() {
        let dir = tempfile::tempdir().unwrap();
        let cache = StemCache::new(dir.path().join("stems"));
        let (inst, vocals) = write_dummy_stems(dir.path(), 600, 400); // 1,000 bytes each

        for k in ["entry_a", "entry_b", "entry_c"] {
            cache
                .store(k, &inst, &vocals, prov(StemModelUsed::RoFormer, None, k), 10_000)
                .unwrap();
        }
        assert_eq!(
            cache.stats(),
            StemCacheStats {
                entries: 3,
                total_bytes: 3_000,
                saved_entries: 0,
                saved_bytes: 0,
                evictable_entries: 3,
                evictable_bytes: 3_000,
            }
        );

        // Touch `entry_a` so LRU order (oldest -> newest) becomes: entry_b, entry_c, entry_a.
        assert!(cache.lookup("entry_a", StemModelPref::Auto).is_some());

        let rep = cache.enforce_budget(2_000).unwrap();
        assert_eq!(rep.evicted_entries, 1);
        assert_eq!(rep.freed_bytes, 1_000);
        assert!(cache.lookup("entry_b", StemModelPref::Auto).is_none());
        assert!(cache.lookup("entry_c", StemModelPref::Auto).is_some());
        assert!(cache.lookup("entry_a", StemModelPref::Auto).is_some());

        // Touch `entry_c` then `entry_a` above left `entry_c` older than `entry_a`.
        let rep2 = cache.enforce_budget(1_000).unwrap();
        assert_eq!(rep2.evicted_entries, 1);
        assert!(cache.lookup("entry_c", StemModelPref::Auto).is_none());
        assert!(cache.lookup("entry_a", StemModelPref::Auto).is_some());
        assert_eq!(
            cache.stats(),
            StemCacheStats {
                entries: 1,
                total_bytes: 1_000,
                saved_entries: 0,
                saved_bytes: 0,
                evictable_entries: 1,
                evictable_bytes: 1_000,
            }
        );
    }

    #[test]
    fn pinned_entries_and_keep_key_are_protected_from_eviction_and_clear() {
        let dir = tempfile::tempdir().unwrap();
        let cache = StemCache::new(dir.path().join("stems"));
        let (inst, vocals) = write_dummy_stems(dir.path(), 500, 500); // 1,000 bytes each

        for k in ["oldest", "middle", "newest"] {
            cache
                .store(k, &inst, &vocals, prov(StemModelUsed::RoFormer, None, k), 10_000)
                .unwrap();
        }

        // Pin the oldest entry (twice, testing nested refcount).
        let pin1 = cache.pin("oldest").unwrap();
        let pin2 = cache.pin("oldest").unwrap();
        assert_eq!(pin1.key(), "oldest");
        assert!(cache.is_pinned("oldest"));

        // Budget of 2,000 must skip pinned `oldest` and evict `middle`.
        let rep = cache.enforce_budget(2_000).unwrap();
        assert_eq!(rep.evicted_entries, 1);
        assert!(cache.lookup("middle", StemModelPref::Auto).is_none());
        assert!(cache.lookup("oldest", StemModelPref::Auto).is_some());
        assert!(cache.lookup("newest", StemModelPref::Auto).is_some());

        // Budget below the pinned entry's own size evicts `newest`, never `oldest`.
        let rep2 = cache.enforce_budget(200).unwrap();
        assert_eq!(rep2.evicted_entries, 1);
        assert!(cache.lookup("newest", StemModelPref::Auto).is_none());
        assert!(cache.lookup("oldest", StemModelPref::Auto).is_some());

        // Dropping one of two nested pins keeps `oldest` protected during clear.
        drop(pin1);
        assert!(cache.is_pinned("oldest"));
        assert!(!cache.remove("oldest").unwrap());
        let cleared = cache.clear(None).unwrap();
        assert_eq!(cleared.evicted_entries, 0);
        assert!(cache.lookup("oldest", StemModelPref::Auto).is_some());

        // Store a second entry, unpin `oldest`, then clear keeping only `keep_me`.
        cache
            .store("keep_me", &inst, &vocals, prov(StemModelUsed::RoFormer, None, "k"), 10_000)
            .unwrap();
        drop(pin2);
        assert!(!cache.is_pinned("oldest"));
        let cleared2 = cache.clear(Some("keep_me")).unwrap();
        assert_eq!(cleared2.evicted_entries, 1);
        assert!(cache.lookup("oldest", StemModelPref::Auto).is_none());
        assert!(cache.lookup("keep_me", StemModelPref::Auto).is_some());
    }

    #[test]
    fn stale_tmp_cleanup_removes_leftovers_and_preserves_in_flight_staging() {
        let dir = tempfile::tempdir().unwrap();
        let cache = StemCache::new(dir.path().join("stems"));
        let (inst, vocals) = write_dummy_stems(dir.path(), 300, 300);

        cache
            .store("good_entry", &inst, &vocals, prov(StemModelUsed::RoFormer, None, "ok"), 10_000)
            .unwrap();

        // Simulate leftovers from a crashed process at root and inside an entry.
        let stale_dir = cache.root().join(".abandoned.99999.1.tmp");
        fs::create_dir_all(&stale_dir).unwrap();
        fs::write(stale_dir.join(INST_FILE), b"partial").unwrap();
        let stale_file = cache.root().join("orphan.part");
        fs::write(&stale_file, b"junk").unwrap();
        let stale_meta_tmp = cache.root().join("good_entry").join(".meta.99999.2.tmp");
        fs::write(&stale_meta_tmp, b"{partial").unwrap();

        // Simulate an active in-flight staging directory on this StemCache.
        let active_stage = cache.begin_stage("active_song").unwrap();
        let active_path = active_stage.path.clone();
        assert!(active_path.is_dir());

        let removed = cache.cleanup_stale_tmp().unwrap();
        assert_eq!(removed, 3);
        assert!(!stale_dir.exists());
        assert!(!stale_file.exists());
        assert!(!stale_meta_tmp.exists());
        assert!(active_path.is_dir(), "in-flight stage must not be deleted");
        assert!(cache.lookup("good_entry", StemModelPref::Auto).is_some());

        // Dropping an uncommitted StageDir removes its temp directory cleanly.
        drop(active_stage);
        assert!(!active_path.exists());
    }

    #[test]
    fn corrupted_meta_and_incomplete_entries_are_handled_gracefully() {
        let dir = tempfile::tempdir().unwrap();
        let cache = StemCache::new(dir.path().join("stems"));
        let (inst, vocals) = write_dummy_stems(dir.path(), 400, 400);

        // Non-existent root is completely safe.
        assert!(cache.lookup("anything", StemModelPref::Auto).is_none());
        assert_eq!(cache.stats(), StemCacheStats::default());
        assert_eq!(cache.enforce_budget(1_000).unwrap(), EvictionReport::default());
        assert_eq!(cache.clear(None).unwrap(), EvictionReport::default());

        cache
            .store("healthy", &inst, &vocals, prov(StemModelUsed::RoFormer, None, "h"), 10_000)
            .unwrap();

        // 1. Entry with broken JSON in meta.json: lookup returns None, stats skip it,
        // and store cleanly overwrites the corrupt directory in place.
        let bad_json = cache.root().join("bad_json");
        fs::create_dir_all(&bad_json).unwrap();
        fs::write(bad_json.join(INST_FILE), b"abc").unwrap();
        fs::write(bad_json.join(VOCALS_FILE), b"def").unwrap();
        fs::write(bad_json.join(META_FILE), b"{not valid json").unwrap();
        assert!(cache.lookup("bad_json", StemModelPref::Auto).is_none());
        assert_eq!(
            cache.stats(),
            StemCacheStats {
                entries: 1,
                total_bytes: 800,
                saved_entries: 0,
                saved_bytes: 0,
                evictable_entries: 1,
                evictable_bytes: 800,
            }
        );

        cache
            .store("bad_json", &inst, &vocals, prov(StemModelUsed::KimVocal2, None, "fixed"), 10_000)
            .unwrap();
        assert!(cache.lookup("bad_json", StemModelPref::Auto).is_some());
        assert_eq!(
            cache.stats(),
            StemCacheStats {
                entries: 2,
                total_bytes: 1_600,
                saved_entries: 0,
                saved_bytes: 0,
                evictable_entries: 2,
                evictable_bytes: 1_600,
            }
        );

        // 2. Entry with unsupported schema version.
        let bad_ver = cache.root().join("bad_ver");
        fs::create_dir_all(&bad_ver).unwrap();
        fs::write(bad_ver.join(INST_FILE), b"abc").unwrap();
        fs::write(bad_ver.join(VOCALS_FILE), b"def").unwrap();
        let wrong_meta = StemMeta {
            version: META_VERSION + 99,
            model_used: StemModelUsed::RoFormer,
            device: Device::Gpu,
            fallback: None,
            source_fingerprint: "x".into(),
            created_ms: 1,
            last_used_ms: 1,
            bytes: 6,
            frames_48k: 100,
            saved: false,
            generation: None,
        };
        fs::write(bad_ver.join(META_FILE), serde_json::to_vec(&wrong_meta).unwrap()).unwrap();

        // 3. Entry with valid meta.json but empty vocals.opus.
        let empty_voc = cache.root().join("empty_voc");
        fs::create_dir_all(&empty_voc).unwrap();
        fs::write(empty_voc.join(INST_FILE), b"abc").unwrap();
        fs::write(empty_voc.join(VOCALS_FILE), b"").unwrap();
        let ok_meta = StemMeta { version: META_VERSION, ..wrong_meta };
        fs::write(empty_voc.join(META_FILE), serde_json::to_vec(&ok_meta).unwrap()).unwrap();

        // Lookups return None and stats count only the two healthy entries.
        assert!(cache.lookup("bad_ver", StemModelPref::Auto).is_none());
        assert!(cache.lookup("empty_voc", StemModelPref::Auto).is_none());
        assert_eq!(
            cache.stats(),
            StemCacheStats {
                entries: 2,
                total_bytes: 1_600,
                saved_entries: 0,
                saved_bytes: 0,
                evictable_entries: 2,
                evictable_bytes: 1_600,
            }
        );

        // Budget enforcement sweeps both corrupt entries (`bad_ver`, `empty_voc`).
        let rep = cache.enforce_budget(10_000).unwrap();
        assert_eq!(rep.removed_corrupt, 2);
        assert!(!bad_ver.exists());
        assert!(!empty_voc.exists());
        assert_eq!(
            cache.stats(),
            StemCacheStats {
                entries: 2,
                total_bytes: 1_600,
                saved_entries: 0,
                saved_bytes: 0,
                evictable_entries: 2,
                evictable_bytes: 1_600,
            }
        );
    }

    #[test]
    fn fingerprint_file_detects_small_and_large_content_changes() {
        let dir = tempfile::tempdir().unwrap();
        let small = dir.path().join("small.bin");
        fs::write(&small, b"hello world").unwrap();
        let f1 = fingerprint_file(&small).unwrap();
        assert_eq!(f1.len(), 32);
        fs::write(&small, b"hello worl!").unwrap();
        let f2 = fingerprint_file(&small).unwrap();
        assert_ne!(f1, f2);

        // File larger than 2 * FINGERPRINT_WINDOW: head/tail modifications change hash.
        let large = dir.path().join("large.bin");
        let mut data = vec![0x11u8; FINGERPRINT_WINDOW * 3];
        fs::write(&large, &data).unwrap();
        let l1 = fingerprint_file(&large).unwrap();
        *data.last_mut().unwrap() = 0x22;
        fs::write(&large, &data).unwrap();
        let l2 = fingerprint_file(&large).unwrap();
        assert_ne!(l1, l2);
    }

    #[test]
    fn saved_flag_persists_protects_from_budget_and_loads_legacy_meta() {
        let dir = tempfile::tempdir().unwrap();
        let cache = StemCache::new(dir.path().join("stems"));
        let (inst, vocals) = write_dummy_stems(dir.path(), 500, 500); // 1,000 bytes each

        for k in ["saved_oldest", "unsaved_mid", "unsaved_new"] {
            cache
                .store(k, &inst, &vocals, prov(StemModelUsed::KimVocal2, None, k), 10_000)
                .unwrap();
        }
        assert!(!cache.is_saved("saved_oldest"));
        assert!(!cache.lookup("saved_oldest", StemModelPref::Auto).unwrap().saved);

        // Pin persistently in meta.json.
        assert!(cache.set_saved("saved_oldest", true).unwrap());
        assert!(cache.is_saved("saved_oldest"));
        assert!(cache.lookup("saved_oldest", StemModelPref::Auto).unwrap().saved);
        assert!(!cache.set_saved("does_not_exist", true).unwrap());
        assert!(cache.set_saved("../escape", true).is_err());

        // Touch `unsaved_mid` and `unsaved_new` so `saved_oldest` is definitely oldest.
        assert!(cache.lookup("unsaved_mid", StemModelPref::Auto).is_some());
        assert!(cache.lookup("unsaved_new", StemModelPref::Auto).is_some());

        // `saved_oldest` (1,000 B) is excluded from the LRU quota: evictable
        // bytes are 2,000 B, so a 2,000 B LRU budget evicts nothing!
        assert_eq!(
            cache.stats(),
            StemCacheStats {
                entries: 3,
                total_bytes: 3_000,
                saved_entries: 1,
                saved_bytes: 1_000,
                evictable_entries: 2,
                evictable_bytes: 2_000,
            }
        );
        let rep0 = cache.enforce_budget(2_000).unwrap();
        assert_eq!(rep0.evicted_entries, 0);

        // Budget of 1,000 B evicts `unsaved_mid` while keeping `saved_oldest` and `unsaved_new`.
        let rep1 = cache.enforce_budget(1_000).unwrap();
        assert_eq!(rep1.evicted_entries, 1);
        assert!(cache.lookup("unsaved_mid", StemModelPref::Auto).is_none());
        assert!(cache.is_saved("saved_oldest"));
        assert!(cache.lookup("unsaved_new", StemModelPref::Auto).is_some());

        // Even a tiny budget (100 bytes) evicts `unsaved_new`, never `saved_oldest`.
        let rep2 = cache.enforce_budget(100).unwrap();
        assert_eq!(rep2.evicted_entries, 1);
        assert!(cache.lookup("unsaved_new", StemModelPref::Auto).is_none());
        assert!(cache.is_saved("saved_oldest"));

        // Upgrading a saved entry in place (Kim Vocal 2 -> RoFormer) preserves `saved = true`.
        let upgraded = cache
            .store(
                "saved_oldest",
                &inst,
                &vocals,
                prov(StemModelUsed::RoFormer, None, "saved_oldest"),
                10_000,
            )
            .unwrap();
        assert!(upgraded.saved);
        assert!(cache.is_saved("saved_oldest"));

        // Explicit `clear(None)` removes saved entries too (e.g. Settings "Clear cache"),
        // while `clear(Some(key))` keeps the active track.
        let kept = cache.clear(Some("saved_oldest")).unwrap();
        assert_eq!(kept.evicted_entries, 0);
        assert!(cache.is_saved("saved_oldest"));
        let cleared = cache.clear(None).unwrap();
        assert_eq!(cleared.evicted_entries, 1);
        assert!(!cache.is_saved("saved_oldest"));

        // Unsaving allows normal LRU budget eviction.
        cache
            .store("toggle_me", &inst, &vocals, prov(StemModelUsed::RoFormer, None, "t"), 10_000)
            .unwrap();
        assert!(cache.set_saved("toggle_me", true).unwrap());
        assert!(cache.set_saved("toggle_me", false).unwrap());
        assert!(!cache.is_saved("toggle_me"));
        let evicted = cache.enforce_budget(100).unwrap();
        assert_eq!(evicted.evicted_entries, 1);
        assert!(cache.lookup("toggle_me", StemModelPref::Auto).is_none());

        // Legacy meta.json without `saved` field deserializes cleanly as `saved: false`.
        let legacy_dir = cache.root().join("legacy_entry");
        fs::create_dir_all(&legacy_dir).unwrap();
        fs::write(legacy_dir.join(INST_FILE), vec![1u8; 300]).unwrap();
        fs::write(legacy_dir.join(VOCALS_FILE), vec![2u8; 300]).unwrap();
        fs::write(
            legacy_dir.join(META_FILE),
            r#"{
                "version": 1,
                "model_used": "ro_former",
                "device": "Gpu",
                "source_fingerprint": "oldfp",
                "created_ms": 10,
                "last_used_ms": 20,
                "bytes": 600,
                "frames_48k": 48000
            }"#,
        )
        .unwrap();
        let legacy = cache.lookup("legacy_entry", StemModelPref::Auto).unwrap();
        assert!(!legacy.saved);
        assert!(!cache.is_saved("legacy_entry"));
        assert_eq!(legacy.model_used, StemModelUsed::RoFormer);
    }

    #[test]
    fn warm_separator_reuses_gpu_roformer_even_when_occupied_vram_looks_low() {
        // When RoFormer is ALREADY warm on GPU, `card_free()` reports much less
        // free VRAM (~1.8 GiB) because the model itself occupies ~3 GiB.
        // Planning must still reuse `(RoFormer, Gpu)` in Auto and RoFormerOnly.
        for pref in [StemModelPref::Auto, StemModelPref::RoFormerOnly] {
            let p = plan_for_separator(
                Some((StemModelUsed::RoFormer, Device::Gpu)),
                pref,
                Device::Gpu,
                true,
                true,
                Some(1_800 << 20),
                false,
            )
            .unwrap();
            assert_eq!(p.model, StemModelUsed::RoFormer);
            assert_eq!(p.device, Device::Gpu);
            assert_eq!(p.fallback, None);
            assert_eq!(p.roformer_step, ROFORMER_CHUNK);
            assert_eq!(p.runtime_fallback_to_kim, pref == StemModelPref::Auto);
        }

        // Switching pref to KimOnly or device to Cpu does NOT keep GPU RoFormer.
        let kim = plan_for_separator(
            Some((StemModelUsed::RoFormer, Device::Gpu)),
            StemModelPref::KimOnly,
            Device::Gpu,
            true,
            true,
            Some(1_800 << 20),
            false,
        )
        .unwrap();
        assert_eq!(kim.model, StemModelUsed::KimVocal2);

        let cpu = plan_for_separator(
            Some((StemModelUsed::RoFormer, Device::Gpu)),
            StemModelPref::Auto,
            Device::Cpu,
            true,
            true,
            None,
            false,
        )
        .unwrap();
        assert_eq!(cpu.model, StemModelUsed::KimVocal2);
        assert_eq!(cpu.device, Device::Cpu);

        // Fresh StemSeparator lifecycle + frame_for_secs edge cases.
        let dir = tempfile::tempdir().unwrap();
        let mut sep = StemSeparator::new(Catalog::new(dir.path()));
        assert_eq!(sep.loaded_model(), None);
        sep.unload();
        assert_eq!(sep.loaded_model(), None);

        assert_eq!(StemModelUsed::RoFormer.streaming_chunk_frames(), ROFORMER_STREAM_STEP);
        assert_eq!(StemModelUsed::KimVocal2.streaming_chunk_frames(), KIM_VOCAL_2_STEP);
        assert_eq!(frame_for_secs(-5.0, separate::RATE, 1_000_000), 0);
        assert_eq!(frame_for_secs(f64::NAN, separate::RATE, 1_000_000), 0);
        assert_eq!(frame_for_secs(10.0, separate::RATE, 1_000_000), 441_000);
        assert_eq!(frame_for_secs(999.0, separate::RATE, 1_000_000), 999_999);
        assert_eq!(frame_for_secs(10.0, separate::RATE, 0), 0);
    }

    #[test]
    fn upgrade_succeeds_while_old_stem_file_is_held_open_and_meta_touches_are_throttled() {
        let dir = tempfile::tempdir().unwrap();
        let cache = StemCache::new(dir.path().join("stems"));
        let (inst_a, vocals_a) = write_dummy_stems(dir.path(), 500, 400);
        let (inst_b, vocals_b) = write_dummy_stems(dir.path(), 700, 600);
        let key = "open_handle_upgrade";

        let (first, pin_first) = cache
            .store_pinned(
                key,
                &inst_a,
                &vocals_a,
                prov(StemModelUsed::KimVocal2, None, "fp"),
                10_000,
            )
            .unwrap();
        assert!(cache.is_pinned(key));
        let meta_path = cache.root().join(key).join(META_FILE);
        let meta_before = fs::read_to_string(&meta_path).unwrap();

        // Repeated lookups within the 1-hour throttle window must NOT rewrite meta.json on disk.
        let (hit, _pin_hit) = cache.lookup_pinned(key, StemModelPref::Auto).unwrap();
        assert_eq!(hit.inst_path, first.inst_path);
        assert_eq!(fs::read_to_string(&meta_path).unwrap(), meta_before);

        // Hold an open OS handle to the old stem file (which previously caused
        // Windows `os error 5` on directory rename) and upgrade in place.
        let _open_handle = File::open(&first.inst_path).unwrap();
        let (upgraded, _pin_up) = cache
            .store_pinned(
                key,
                &inst_b,
                &vocals_b,
                prov(StemModelUsed::RoFormer, None, "fp"),
                10_000,
            )
            .unwrap();
        assert_eq!(upgraded.model_used, StemModelUsed::RoFormer);
        assert_ne!(
            upgraded.inst_path, first.inst_path,
            "upgraded entry must live in a new generation directory"
        );
        assert!(upgraded.inst_path.is_file());
        assert!(
            first.inst_path.is_file(),
            "old generation stays intact while key is pinned"
        );

        // Once unpinned and handle closed, cleanup_stale_tmp removes old generation.
        drop(_open_handle);
        drop(pin_first);
        drop(_pin_hit);
        drop(_pin_up);
        assert!(!cache.is_pinned(key));
        let cleaned = cache.cleanup_stale_tmp().unwrap();
        assert!(cleaned >= 1);
        assert!(!first.inst_path.exists());
        assert!(upgraded.inst_path.is_file());
    }

    #[test]
    fn store_progressive_pinned_streams_chunks_to_valid_opus_files() {
        let dir = tempfile::tempdir().unwrap();
        let cache = StemCache::new(dir.path().join("stems"));
        let rate = separate::RATE;
        let chunk_frames = 11_025usize; // 0.25 s x 4 chunks = 1.0 s
        let total_chunks = 4usize;

        let key = StemCache::cache_key("prog-stream", "fp-prog");
        let (cached, pin) = cache
            .store_progressive_pinned(
                &key,
                rate,
                total_chunks,
                prov(StemModelUsed::RoFormer, None, "fp-prog"),
                SeparationOptions::default(),
                &mut |idx, want_inst, out_l, out_r| {
                    let start = idx * chunk_frames;
                    for j in 0..chunk_frames {
                        let t = (start + j) as f32 / rate as f32;
                        if want_inst {
                            out_l.push((t * 440.0 * std::f32::consts::TAU).sin() * 0.3);
                            out_r.push((t * 660.0 * std::f32::consts::TAU).sin() * 0.3);
                        } else {
                            let v = (t * 880.0 * std::f32::consts::TAU).sin() * 0.25;
                            out_l.push(v);
                            out_r.push(v);
                        }
                    }
                    Ok(true)
                },
                &mut |_| true,
            )
            .unwrap();
        assert_eq!(pin.key(), key);
        assert!(cache.is_pinned(&key));
        assert_eq!(cached.frames_48k, 48_000);
        assert!(cached.inst_path.is_file());
        assert!(cached.vocals_path.is_file());
    }
}
