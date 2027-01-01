//! A song's audio for the models: decoded with the importer's decoder,
//! downmixed and resampled incrementally per packet (rubato's FFT resampler),
//! rejecting files longer than [`MAX_SECONDS`] or exceeding [`MAX_DECODE_BYTES`].

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use nikgob_import::decode::PcmSpec;
use rubato::audioadapter_buffers::direct::{SequentialSliceOfSlices, SequentialSliceOfVecs};
use rubato::{Fft, FixedSync, Indexing, Resampler};

use crate::Error;

/// Longer files (mixes, disc images) are not aligned.
pub const MAX_SECONDS: u32 = 20 * 60;
/// Maximum karaoke track length supported via streaming disk-spilled decode (2 hours).
pub const KARAOKE_MAX_SECONDS: u32 = 2 * 60 * 60;
/// Frame threshold above which [`decode_stereo_streaming`] spills decoded
/// stereo PCM to a temporary file (~6 min at 44.1 kHz ≈ 121 MiB).
pub const KARAOKE_RAM_LIMIT_FRAMES: usize = 6 * 60 * 44_100;
/// Hard ceiling on decoded planar `f32` output bytes kept in memory.
pub const MAX_DECODE_BYTES: usize = 512 * 1024 * 1024;
/// Default sample-rate ceiling for [`decode`] when no target rate is given.
const DEFAULT_MAX_RATE: u32 = 48_000;
const CHUNK: usize = 4096;

static SPILL_SEQ: AtomicU64 = AtomicU64::new(1);

#[inline]
fn sanitize(s: f32) -> f32 {
    if s.is_finite() { s } else { 0.0 }
}

/// Planar audio at one rate.
#[derive(Clone, Debug, Default)]
pub struct Audio {
    pub rate: u32,
    /// One `Vec` a channel.
    pub channels: Vec<Vec<f32>>,
}

impl Audio {
    pub fn secs(&self) -> f32 {
        self.channels.first().map_or(0.0, |c| c.len() as f32 / self.rate.max(1) as f32)
    }

    pub fn frames(&self) -> usize {
        self.channels.first().map_or(0, Vec::len)
    }

    /// The channels averaged into one.
    pub fn mono(&self) -> Vec<f32> {
        let n = self.channels.len().max(1) as f32;
        (0..self.frames()).map(|i| self.channels.iter().map(|c| c[i]).sum::<f32>() / n).collect()
    }

    /// Consumes the audio and returns mono samples without cloning when already mono.
    pub fn into_mono(mut self) -> Vec<f32> {
        if self.channels.len() == 1 {
            self.channels.pop().unwrap_or_default()
        } else {
            self.mono()
        }
    }

    /// Two channels (mono is doubled, more are averaged in pairs).
    pub fn stereo(self) -> Self {
        match self.channels.len() {
            2 => self,
            1 => Self { rate: self.rate, channels: vec![self.channels[0].clone(), self.channels[0].clone()] },
            _ => {
                let m = self.mono();
                Self { rate: self.rate, channels: vec![m.clone(), m] }
            }
        }
    }

    /// Resampled to `rate` (the same audio when it already is).
    pub fn resampled(self, rate: u32) -> Result<Self, Error> {
        if rate == self.rate || self.frames() == 0 {
            return Ok(Self { rate, ..self });
        }
        let ch = self.channels.len();
        let mut rs = Fft::<f32>::new(self.rate as usize, rate as usize, CHUNK, ch, FixedSync::Input)
            .map_err(|e| Error::Audio(e.to_string()))?;
        let total = self.frames();
        let expected = (total as u64 * u64::from(rate)).div_ceil(u64::from(self.rate)) as usize;
        let delay = rs.output_delay();
        let mut out: Vec<Vec<f32>> = vec![Vec::with_capacity(expected + CHUNK); ch];
        let mut outbuf: Vec<Vec<f32>> = vec![vec![0.0; rs.output_frames_max()]; ch];
        let mut pos = 0;
        let mut padded: Vec<Vec<f32>> = vec![Vec::new(); ch];
        let mut guard = 0;
        while out[0].len() < expected + delay && guard < total / CHUNK + 64 {
            guard += 1;
            let need = rs.input_frames_next();
            let avail = total.saturating_sub(pos);
            let (src, partial): (Vec<&[f32]>, Option<usize>) = if avail >= need {
                (self.channels.iter().map(|c| &c[pos..pos + need]).collect(), None)
            } else {
                for (p, c) in padded.iter_mut().zip(&self.channels) {
                    p.clear();
                    p.extend_from_slice(&c[pos.min(total)..]);
                    p.resize(need, 0.0);
                }
                (padded.iter().map(Vec::as_slice).collect(), Some(avail))
            };
            let frames = rs.output_frames_next();
            let input = SequentialSliceOfSlices::new(&src, ch, need).map_err(|e| Error::Audio(e.to_string()))?;
            let mut output =
                SequentialSliceOfVecs::new_mut(&mut outbuf, ch, frames).map_err(|e| Error::Audio(e.to_string()))?;
            let idx = partial.map(|p| Indexing { input_offset: 0, output_offset: 0, partial_len: Some(p), active_channels_mask: None });
            let (used, produced) =
                rs.process_into_buffer(&input, &mut output, idx.as_ref()).map_err(|e| Error::Audio(e.to_string()))?;
            pos += used;
            for (o, b) in out.iter_mut().zip(&outbuf) {
                o.extend_from_slice(&b[..produced]);
            }
        }
        for o in &mut out {
            o.drain(..delay.min(o.len()));
            o.truncate(expected);
        }
        Ok(Self { rate, channels: out })
    }
}

/// Streaming packet downmixer and incremental FFT resampler.
///
/// Mixes each decoded packet down to `out_channels` (1 for mono or >2-ch input,
/// 2 for stereo input when `max_channels >= 2`) and resamples incrementally so
/// high-rate multichannel files never buffer full-rate planar audio in RAM.
struct StreamCollector {
    target_rate: Option<u32>,
    max_rate: Option<u32>,
    max_channels: usize,
    max_seconds: u32,
    max_bytes: usize,
    in_rate: u32,
    out_rate: u32,
    in_channels: usize,
    out_channels: usize,
    max_in_frames: u64,
    in_frames: u64,
    rs: Option<Fft<f32>>,
    inbuf: Vec<Vec<f32>>,
    in_pos: usize,
    outbuf: Vec<Vec<f32>>,
    delay_left: usize,
    out: Vec<Vec<f32>>,
    error: Option<Error>,
}

impl StreamCollector {
    fn new(
        target_rate: Option<u32>,
        max_rate: Option<u32>,
        max_channels: usize,
        max_seconds: u32,
        max_bytes: usize,
    ) -> Self {
        Self {
            target_rate,
            max_rate,
            max_channels: max_channels.max(1),
            max_seconds,
            max_bytes,
            in_rate: 0,
            out_rate: 0,
            in_channels: 0,
            out_channels: 0,
            max_in_frames: 0,
            in_frames: 0,
            rs: None,
            inbuf: Vec::new(),
            in_pos: 0,
            outbuf: Vec::new(),
            delay_left: 0,
            out: Vec::new(),
            error: None,
        }
    }

    fn init(&mut self, spec: PcmSpec) -> Result<(), Error> {
        if spec.sample_rate == 0 || spec.channels == 0 {
            return Err(Error::Audio("invalid audio format".into()));
        }
        self.in_rate = spec.sample_rate;
        self.in_channels = spec.channels;
        self.out_channels = if self.max_channels >= 2 && spec.channels == 2 { 2 } else { 1 };
        self.out_rate = match self.target_rate {
            Some(r) if r > 0 => r,
            _ => match self.max_rate {
                Some(cap) if cap > 0 && spec.sample_rate > cap => cap,
                _ => spec.sample_rate,
            },
        };
        self.max_in_frames = u64::from(self.max_seconds) * u64::from(self.in_rate);
        self.out = vec![Vec::new(); self.out_channels];
        if self.out_rate != self.in_rate {
            let rs = Fft::<f32>::new(
                self.in_rate as usize,
                self.out_rate as usize,
                CHUNK,
                self.out_channels,
                FixedSync::Input,
            )
            .map_err(|e| Error::Audio(e.to_string()))?;
            self.delay_left = rs.output_delay();
            self.outbuf = vec![vec![0.0; rs.output_frames_max()]; self.out_channels];
            self.inbuf = vec![Vec::with_capacity(CHUNK * 2); self.out_channels];
            self.rs = Some(rs);
        }
        Ok(())
    }

    fn check_bytes(&self) -> Result<(), Error> {
        let bytes: usize = self.out.iter().map(|c| c.len().saturating_mul(std::mem::size_of::<f32>())).sum();
        if bytes > self.max_bytes {
            return Err(Error::Audio(format!(
                "decoded audio exceeds memory budget ({} bytes)",
                self.max_bytes
            )));
        }
        Ok(())
    }

    fn push(&mut self, chunk: &[f32], spec: PcmSpec) -> ControlFlow<()> {
        if chunk.is_empty() {
            return ControlFlow::Continue(());
        }
        if self.in_rate == 0
            && let Err(e) = self.init(spec)
        {
            self.error = Some(e);
            return ControlFlow::Break(());
        }
        if spec.sample_rate != self.in_rate || spec.channels != self.in_channels {
            self.error = Some(Error::Audio("audio format changed mid-stream".into()));
            return ControlFlow::Break(());
        }
        let frames = (chunk.len() / self.in_channels) as u64;
        if frames == 0 {
            return ControlFlow::Continue(());
        }
        if self.in_frames.saturating_add(frames) > self.max_in_frames {
            self.error = Some(Error::Audio(format!(
                "audio exceeds maximum alignment length ({} s)",
                self.max_seconds
            )));
            return ControlFlow::Break(());
        }
        self.in_frames += frames;

        let src_ch = self.in_channels;
        let dst = if self.rs.is_some() { &mut self.inbuf } else { &mut self.out };
        if self.out_channels == 2 && src_ch == 2 {
            dst[0].reserve(frames as usize);
            dst[1].reserve(frames as usize);
            for frame in chunk.chunks_exact(2) {
                dst[0].push(sanitize(frame[0]));
                dst[1].push(sanitize(frame[1]));
            }
        } else {
            let inv = 1.0 / src_ch as f32;
            dst[0].reserve(frames as usize);
            for frame in chunk.chunks_exact(src_ch) {
                let sum: f32 = frame.iter().map(|&s| sanitize(s)).sum();
                dst[0].push(sum * inv);
            }
        }

        if let Err(e) = self.drain_resampler().and_then(|()| self.check_bytes()) {
            self.error = Some(e);
            return ControlFlow::Break(());
        }
        ControlFlow::Continue(())
    }

    fn drain_resampler(&mut self) -> Result<(), Error> {
        let Some(rs) = &mut self.rs else { return Ok(()) };
        let ch = self.out_channels;
        loop {
            let need = rs.input_frames_next();
            let avail = self.inbuf[0].len() - self.in_pos;
            if avail < need {
                break;
            }
            let out_frames = rs.output_frames_next();
            let src: Vec<&[f32]> = self.inbuf.iter().map(|c| &c[self.in_pos..self.in_pos + need]).collect();
            let input = SequentialSliceOfSlices::new(&src, ch, need).map_err(|e| Error::Audio(e.to_string()))?;
            let mut output = SequentialSliceOfVecs::new_mut(&mut self.outbuf, ch, out_frames).map_err(|e| Error::Audio(e.to_string()))?;
            let (used, produced) = rs.process_into_buffer(&input, &mut output, None).map_err(|e| Error::Audio(e.to_string()))?;
            self.in_pos += used;
            let skip = self.delay_left.min(produced);
            self.delay_left -= skip;
            let take = produced - skip;
            if take > 0 {
                for (o, b) in self.out.iter_mut().zip(&self.outbuf) {
                    o.extend(b[skip..skip + take].iter().map(|&s| sanitize(s)));
                }
            }
        }
        if self.in_pos > 0 && self.in_pos >= self.inbuf[0].len() / 2 {
            for c in &mut self.inbuf {
                c.drain(..self.in_pos);
            }
            self.in_pos = 0;
        }
        Ok(())
    }

    fn finish(mut self) -> Result<Audio, Error> {
        if let Some(e) = self.error {
            return Err(e);
        }
        if self.in_frames == 0 || self.in_rate == 0 {
            return Err(Error::Audio("no audio".into()));
        }
        self.drain_resampler()?;
        if let Some(mut rs) = self.rs.take() {
            let ch = self.out_channels;
            let expected = usize::try_from(
                (u128::from(self.in_frames) * u128::from(self.out_rate))
                    .div_ceil(u128::from(self.in_rate)),
            )
            .map_err(|_| Error::Audio("decoded audio exceeds addressable length".into()))?;
            let mut remaining = self.inbuf[0].len() - self.in_pos;
            let mut partial = Some(remaining);
            let mut padded: Vec<Vec<f32>> = vec![Vec::new(); ch];
            let mut guard = 0usize;
            while self.out[0].len() < expected && guard < 64 {
                guard += 1;
                let need = rs.input_frames_next();
                let out_frames = rs.output_frames_next();
                for (p, c) in padded.iter_mut().zip(&self.inbuf) {
                    p.clear();
                    if remaining > 0 {
                        let take = remaining.min(need);
                        p.extend_from_slice(&c[self.in_pos..self.in_pos + take]);
                    }
                    p.resize(need, 0.0);
                }
                let src: Vec<&[f32]> = padded.iter().map(Vec::as_slice).collect();
                let input = SequentialSliceOfSlices::new(&src, ch, need).map_err(|e| Error::Audio(e.to_string()))?;
                let mut output = SequentialSliceOfVecs::new_mut(&mut self.outbuf, ch, out_frames).map_err(|e| Error::Audio(e.to_string()))?;
                let idx = Indexing {
                    input_offset: 0,
                    output_offset: 0,
                    partial_len: partial,
                    active_channels_mask: None,
                };
                let (_, produced) = rs.process_into_buffer(&input, &mut output, Some(&idx)).map_err(|e| Error::Audio(e.to_string()))?;
                remaining = 0;
                partial = Some(0);
                let skip = self.delay_left.min(produced);
                self.delay_left -= skip;
                let cur_len = self.out[0].len();
                let take = (produced - skip).min(expected.saturating_sub(cur_len));
                if take > 0 {
                    for (o, b) in self.out.iter_mut().zip(&self.outbuf) {
                        o.extend(b[skip..skip + take].iter().map(|&s| sanitize(s)));
                    }
                }
            }
            for o in &mut self.out {
                o.truncate(expected);
            }
        }
        self.check_bytes()?;
        if self.out.first().is_none_or(Vec::is_empty) {
            return Err(Error::Audio("no audio".into()));
        }
        Ok(Audio { rate: self.out_rate, channels: self.out })
    }
}

fn decode_with(
    path: &Path,
    target_rate: Option<u32>,
    max_rate: Option<u32>,
    max_channels: usize,
    max_seconds: u32,
    max_bytes: usize,
) -> Result<Audio, Error> {
    let mut collector = StreamCollector::new(target_rate, max_rate, max_channels, max_seconds, max_bytes);
    let mut sink = |chunk: &[f32], spec: PcmSpec| collector.push(chunk, spec);
    nikgob_import::decode::decode_file(path, &mut sink).map_err(|e| match e {
        nikgob_import::ImportError::Io { .. } => Error::Unavailable(e.to_string()),
        e => Error::Audio(e.to_string()),
    })?;
    collector.finish()
}

/// Decodes a file (at most [`MAX_SECONDS`]), streaming downmix for multichannel
/// inputs (>2 channels) and capping ultra-high sample rates incrementally so
/// peak memory stays bounded.
pub fn decode(path: &Path) -> Result<Audio, Error> {
    decode_with(path, None, Some(DEFAULT_MAX_RATE), 2, MAX_SECONDS, MAX_DECODE_BYTES)
}

/// Decodes a file directly to `target_rate` and at most `max_channels` channels
/// (1 = mono, 2 = stereo for stereo input or mono otherwise), downmixing and
/// resampling incrementally per packet. Rejects files longer than [`MAX_SECONDS`].
pub fn decode_for(path: &Path, target_rate: u32, max_channels: usize) -> Result<Audio, Error> {
    decode_with(path, Some(target_rate), None, max_channels, MAX_SECONDS, MAX_DECODE_BYTES)
}

/// Mirror-reflects a signed sample index into `[0, len)` in O(1) without allocation.
#[inline]
pub fn reflect_index(idx: isize, len: usize) -> usize {
    if len <= 1 {
        return 0;
    }
    let last = (len - 1) as i128;
    let period = 2 * last;
    let m = (idx as i128).rem_euclid(period);
    if m > last {
        (period - m) as usize
    } else {
        m as usize
    }
}

enum StereoBacking {
    Ram {
        left: Arc<[f32]>,
        right: Arc<[f32]>,
    },
    Disk {
        file: Mutex<Option<File>>,
        path: PathBuf,
    },
}

impl Drop for StereoBacking {
    fn drop(&mut self) {
        if let Self::Disk { file, path } = self {
            // Close handle before unlinking so Windows non-NTFS / AV-scanned
            // shares never fail `DeleteFileW` with `ERROR_SHARING_VIOLATION`.
            *file.lock().unwrap_or_else(|e| e.into_inner()) = None;
            let _ = fs::remove_file(path);
        }
    }
}

/// Stereo `f32` audio either resident in RAM (normal songs, zero disk I/O) or
/// backed by a temporary interleaved spill file (long mixes, O(1) RAM) that is
/// removed automatically on [`Drop`].
pub struct StereoAudio {
    rate: u32,
    frames: usize,
    backing: StereoBacking,
}

impl StereoAudio {
    /// Wraps an in-memory [`Audio`] buffer as a RAM-backed [`StereoAudio`]
    /// without extra copies when already stereo.
    #[must_use]
    pub fn from_audio(audio: Audio) -> Self {
        let rate = audio.rate;
        let mut stereo = audio.stereo();
        let right = stereo.channels.pop().unwrap_or_default();
        let left = stereo.channels.pop().unwrap_or_default();
        let frames = left.len().min(right.len());
        let left: Arc<[f32]> = Arc::from(left);
        let right: Arc<[f32]> = Arc::from(right);
        Self {
            rate,
            frames,
            backing: StereoBacking::Ram { left, right },
        }
    }

    #[must_use]
    pub fn rate(&self) -> u32 {
        self.rate
    }

    #[must_use]
    pub fn frames(&self) -> usize {
        self.frames
    }

    #[must_use]
    pub fn secs(&self) -> f32 {
        self.frames as f32 / self.rate.max(1) as f32
    }

    #[must_use]
    pub fn is_spilled(&self) -> bool {
        matches!(self.backing, StereoBacking::Disk { .. })
    }

    /// Returns shared `Arc<[f32]>` slices when RAM-backed (`None` when spilled
    /// to disk).
    #[must_use]
    pub fn ram_slices(&self) -> Option<(Arc<[f32]>, Arc<[f32]>)> {
        match &self.backing {
            StereoBacking::Ram { left, right } => Some((Arc::clone(left), Arc::clone(right))),
            StereoBacking::Disk { .. } => None,
        }
    }

    /// Reads stereo frames `[start .. start + len]` into `out_l[..len]` and
    /// `out_r[..len]`, zero-filling any frames past [`Self::frames`].
    pub fn read_range(
        &self,
        start: usize,
        len: usize,
        out_l: &mut [f32],
        out_r: &mut [f32],
    ) -> Result<(), Error> {
        debug_assert!(out_l.len() >= len && out_r.len() >= len);
        if len == 0 {
            return Ok(());
        }
        let avail = self.frames.saturating_sub(start).min(len);
        if avail > 0 {
            match &self.backing {
                StereoBacking::Ram { left, right } => {
                    out_l[..avail].copy_from_slice(&left[start..start + avail]);
                    out_r[..avail].copy_from_slice(&right[start..start + avail]);
                }
                StereoBacking::Disk { file, .. } => {
                    let mut guard = file.lock().unwrap_or_else(|e| e.into_inner());
                    let Some(f) = guard.as_mut() else {
                        return Err(Error::Audio("stereo spill file closed".into()));
                    };
                    f.seek(SeekFrom::Start(start as u64 * 8))?;
                    let mut raw = [0u8; 8 * 1024];
                    let mut done = 0usize;
                    while done < avail {
                        let batch = (avail - done).min(1024);
                        let bytes = &mut raw[..batch * 8];
                        f.read_exact(bytes)?;
                        for (j, chunk) in bytes.chunks_exact(8).enumerate() {
                            out_l[done + j] = f32::from_le_bytes(chunk[0..4].try_into().unwrap());
                            out_r[done + j] = f32::from_le_bytes(chunk[4..8].try_into().unwrap());
                        }
                        done += batch;
                    }
                }
            }
        }
        if avail < len {
            out_l[avail..len].fill(0.0);
            out_r[avail..len].fill(0.0);
        }
        Ok(())
    }

    /// Reads `len` stereo frames starting at signed offset `start_signed`,
    /// mirror-reflecting indices outside `[0, self.frames)` into `out_l`/`out_r`.
    pub fn read_reflected(
        &self,
        start_signed: isize,
        len: usize,
        out_l: &mut [f32],
        out_r: &mut [f32],
    ) -> Result<(), Error> {
        debug_assert!(out_l.len() >= len && out_r.len() >= len);
        if len == 0 {
            return Ok(());
        }
        if self.frames == 0 {
            out_l[..len].fill(0.0);
            out_r[..len].fill(0.0);
            return Ok(());
        }
        match &self.backing {
            StereoBacking::Ram { left, right } => {
                if start_signed >= 0 && (start_signed as usize) + len <= self.frames {
                    let s = start_signed as usize;
                    out_l[..len].copy_from_slice(&left[s..s + len]);
                    out_r[..len].copy_from_slice(&right[s..s + len]);
                } else {
                    for i in 0..len {
                        let idx = reflect_index(start_signed + i as isize, self.frames);
                        out_l[i] = left[idx];
                        out_r[i] = right[idx];
                    }
                }
                Ok(())
            }
            StereoBacking::Disk { .. } => {
                let end_signed = start_signed + len as isize;
                if start_signed >= 0 && (end_signed as usize) <= self.frames {
                    return self.read_range(start_signed as usize, len, out_l, out_r);
                }
                // Compute the minimal contiguous source span needed to satisfy
                // every reflected index in `[start_signed .. end_signed)` in one
                // sequential read.
                let mut min_idx = usize::MAX;
                let mut max_idx = 0usize;
                for i in 0..len {
                    let idx = reflect_index(start_signed + i as isize, self.frames);
                    min_idx = min_idx.min(idx);
                    max_idx = max_idx.max(idx);
                }
                let span_len = max_idx - min_idx + 1;
                let mut tmp_l = vec![0.0f32; span_len];
                let mut tmp_r = vec![0.0f32; span_len];
                self.read_range(min_idx, span_len, &mut tmp_l, &mut tmp_r)?;
                for i in 0..len {
                    let idx = reflect_index(start_signed + i as isize, self.frames) - min_idx;
                    out_l[i] = tmp_l[idx];
                    out_r[i] = tmp_r[idx];
                }
                Ok(())
            }
        }
    }
}

struct SpillWriter {
    file: Option<File>,
    path: PathBuf,
    raw: Vec<u8>,
}

impl SpillWriter {
    fn create(spill_dir: &Path) -> Result<Self, Error> {
        fs::create_dir_all(spill_dir)?;
        let seq = SPILL_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = spill_dir.join(format!("mix_spill_{}_{}.pcm", std::process::id(), seq));
        let file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(&path)?;
        Ok(Self {
            file: Some(file),
            path,
            raw: Vec::with_capacity(8 * 4096),
        })
    }

    fn write_frames(&mut self, left: &[f32], right: &[f32]) -> Result<(), Error> {
        let Some(file) = self.file.as_mut() else {
            return Err(Error::Audio("spill writer closed".into()));
        };
        let n = left.len().min(right.len());
        let mut pos = 0usize;
        while pos < n {
            let batch = (n - pos).min(4096);
            self.raw.clear();
            for i in pos..pos + batch {
                self.raw.extend_from_slice(&left[i].to_le_bytes());
                self.raw.extend_from_slice(&right[i].to_le_bytes());
            }
            file.write_all(&self.raw)?;
            pos += batch;
        }
        Ok(())
    }

    fn into_backing(mut self, rate: u32, frames: usize) -> Result<StereoAudio, Error> {
        let mut file = self
            .file
            .take()
            .ok_or_else(|| Error::Audio("spill writer closed".into()))?;
        file.flush()?;
        let path = std::mem::take(&mut self.path);
        Ok(StereoAudio {
            rate,
            frames,
            backing: StereoBacking::Disk {
                file: Mutex::new(Some(file)),
                path,
            },
        })
    }
}

impl Drop for SpillWriter {
    fn drop(&mut self) {
        self.file = None;
        if !self.path.as_os_str().is_empty() {
            let _ = fs::remove_file(&self.path);
        }
    }
}

struct StereoStreamCollector<'a> {
    target_rate: u32,
    max_seconds: u32,
    ram_limit_frames: usize,
    spill_dir: &'a Path,
    in_rate: u32,
    in_channels: usize,
    max_in_frames: u64,
    in_frames: u64,
    rs: Option<Fft<f32>>,
    inbuf: [Vec<f32>; 2],
    in_pos: usize,
    outbuf: Vec<Vec<f32>>,
    delay_left: usize,
    left: Vec<f32>,
    right: Vec<f32>,
    spill: Option<SpillWriter>,
    total_frames: usize,
    error: Option<Error>,
}

impl<'a> StereoStreamCollector<'a> {
    fn new(
        target_rate: u32,
        max_seconds: u32,
        ram_limit_frames: usize,
        spill_dir: &'a Path,
    ) -> Self {
        Self {
            target_rate: target_rate.max(1),
            max_seconds,
            ram_limit_frames,
            spill_dir,
            in_rate: 0,
            in_channels: 0,
            max_in_frames: 0,
            in_frames: 0,
            rs: None,
            inbuf: [Vec::new(), Vec::new()],
            in_pos: 0,
            outbuf: Vec::new(),
            delay_left: 0,
            left: Vec::new(),
            right: Vec::new(),
            spill: None,
            total_frames: 0,
            error: None,
        }
    }

    fn init(&mut self, spec: PcmSpec) -> Result<(), Error> {
        if spec.sample_rate == 0 || spec.channels == 0 {
            return Err(Error::Audio("invalid audio format".into()));
        }
        self.in_rate = spec.sample_rate;
        self.in_channels = spec.channels;
        self.max_in_frames = u64::from(self.max_seconds) * u64::from(self.in_rate);
        if self.target_rate != self.in_rate {
            let rs = Fft::<f32>::new(
                self.in_rate as usize,
                self.target_rate as usize,
                CHUNK,
                2,
                FixedSync::Input,
            )
            .map_err(|e| Error::Audio(e.to_string()))?;
            self.delay_left = rs.output_delay();
            self.outbuf = vec![vec![0.0; rs.output_frames_max()]; 2];
            self.inbuf = [Vec::with_capacity(CHUNK * 2), Vec::with_capacity(CHUNK * 2)];
            self.rs = Some(rs);
        }
        Ok(())
    }

    fn emit_stereo(&mut self, l: &[f32], r: &[f32]) -> Result<(), Error> {
        let n = l.len().min(r.len());
        if n == 0 {
            return Ok(());
        }
        if self.spill.is_none() && self.total_frames.saturating_add(n) > self.ram_limit_frames {
            let mut w = SpillWriter::create(self.spill_dir)?;
            if !self.left.is_empty() {
                w.write_frames(&self.left, &self.right)?;
                self.left = Vec::new();
                self.right = Vec::new();
            }
            self.spill = Some(w);
        }
        if let Some(w) = self.spill.as_mut() {
            w.write_frames(&l[..n], &r[..n])?;
        } else {
            self.left.extend_from_slice(&l[..n]);
            self.right.extend_from_slice(&r[..n]);
        }
        self.total_frames = self.total_frames.saturating_add(n);
        Ok(())
    }

    fn push(&mut self, chunk: &[f32], spec: PcmSpec) -> ControlFlow<()> {
        if chunk.is_empty() {
            return ControlFlow::Continue(());
        }
        if self.in_rate == 0
            && let Err(e) = self.init(spec)
        {
            self.error = Some(e);
            return ControlFlow::Break(());
        }
        if spec.sample_rate != self.in_rate || spec.channels != self.in_channels {
            self.error = Some(Error::Audio("audio format changed mid-stream".into()));
            return ControlFlow::Break(());
        }
        let frames = (chunk.len() / self.in_channels) as u64;
        if frames == 0 {
            return ControlFlow::Continue(());
        }
        if self.in_frames.saturating_add(frames) > self.max_in_frames {
            self.error = Some(Error::Audio(format!(
                "audio exceeds maximum karaoke length ({} s)",
                self.max_seconds
            )));
            return ControlFlow::Break(());
        }
        self.in_frames += frames;

        let src_ch = self.in_channels;
        if self.rs.is_some() {
            self.inbuf[0].reserve(frames as usize);
            self.inbuf[1].reserve(frames as usize);
            if src_ch == 2 {
                for frame in chunk.chunks_exact(2) {
                    self.inbuf[0].push(sanitize(frame[0]));
                    self.inbuf[1].push(sanitize(frame[1]));
                }
            } else if src_ch == 1 {
                for &s in chunk {
                    let v = sanitize(s);
                    self.inbuf[0].push(v);
                    self.inbuf[1].push(v);
                }
            } else {
                let inv = 1.0 / src_ch as f32;
                for frame in chunk.chunks_exact(src_ch) {
                    let sum: f32 = frame.iter().map(|&s| sanitize(s)).sum();
                    let m = sum * inv;
                    self.inbuf[0].push(m);
                    self.inbuf[1].push(m);
                }
            }
            if let Err(e) = self.drain_resampler() {
                self.error = Some(e);
                return ControlFlow::Break(());
            }
        } else {
            let mut tmp_l = Vec::with_capacity(frames as usize);
            let mut tmp_r = Vec::with_capacity(frames as usize);
            if src_ch == 2 {
                for frame in chunk.chunks_exact(2) {
                    tmp_l.push(sanitize(frame[0]));
                    tmp_r.push(sanitize(frame[1]));
                }
            } else if src_ch == 1 {
                for &s in chunk {
                    let v = sanitize(s);
                    tmp_l.push(v);
                    tmp_r.push(v);
                }
            } else {
                let inv = 1.0 / src_ch as f32;
                for frame in chunk.chunks_exact(src_ch) {
                    let sum: f32 = frame.iter().map(|&s| sanitize(s)).sum();
                    let m = sum * inv;
                    tmp_l.push(m);
                    tmp_r.push(m);
                }
            }
            if let Err(e) = self.emit_stereo(&tmp_l, &tmp_r) {
                self.error = Some(e);
                return ControlFlow::Break(());
            }
        }
        ControlFlow::Continue(())
    }

    fn drain_resampler(&mut self) -> Result<(), Error> {
        loop {
            let (need, out_frames) = {
                let Some(rs) = &self.rs else { return Ok(()) };
                let need = rs.input_frames_next();
                if self.inbuf[0].len() - self.in_pos < need {
                    break;
                }
                (need, rs.output_frames_next())
            };
            let (used, produced) = {
                let rs = self.rs.as_mut().unwrap();
                let src: [&[f32]; 2] = [
                    &self.inbuf[0][self.in_pos..self.in_pos + need],
                    &self.inbuf[1][self.in_pos..self.in_pos + need],
                ];
                let input = SequentialSliceOfSlices::new(&src, 2, need)
                    .map_err(|e| Error::Audio(e.to_string()))?;
                let mut output = SequentialSliceOfVecs::new_mut(&mut self.outbuf, 2, out_frames)
                    .map_err(|e| Error::Audio(e.to_string()))?;
                rs.process_into_buffer(&input, &mut output, None)
                    .map_err(|e| Error::Audio(e.to_string()))?
            };
            self.in_pos += used;
            let skip = self.delay_left.min(produced);
            self.delay_left -= skip;
            let take = produced - skip;
            if take > 0 {
                let l: Vec<f32> = self.outbuf[0][skip..skip + take]
                    .iter()
                    .map(|&s| sanitize(s))
                    .collect();
                let r: Vec<f32> = self.outbuf[1][skip..skip + take]
                    .iter()
                    .map(|&s| sanitize(s))
                    .collect();
                self.emit_stereo(&l, &r)?;
            }
        }
        if self.in_pos > 0 && self.in_pos >= self.inbuf[0].len() / 2 {
            self.inbuf[0].drain(..self.in_pos);
            self.inbuf[1].drain(..self.in_pos);
            self.in_pos = 0;
        }
        Ok(())
    }

    fn finish(mut self) -> Result<StereoAudio, Error> {
        if let Some(e) = self.error {
            return Err(e);
        }
        if self.in_frames == 0 || self.in_rate == 0 {
            return Err(Error::Audio("no audio".into()));
        }
        self.drain_resampler()?;
        if let Some(mut rs) = self.rs.take() {
            let expected = usize::try_from(
                (u128::from(self.in_frames) * u128::from(self.target_rate))
                    .div_ceil(u128::from(self.in_rate)),
            )
            .map_err(|_| Error::Audio("decoded audio exceeds addressable length".into()))?;
            let mut remaining = self.inbuf[0].len() - self.in_pos;
            let mut partial = Some(remaining);
            let mut padded = [Vec::new(), Vec::new()];
            let mut guard = 0usize;
            while self.total_frames < expected && guard < 64 {
                guard += 1;
                let need = rs.input_frames_next();
                let out_frames = rs.output_frames_next();
                for ch in 0..2 {
                    padded[ch].clear();
                    if remaining > 0 {
                        let take = remaining.min(need);
                        padded[ch].extend_from_slice(&self.inbuf[ch][self.in_pos..self.in_pos + take]);
                    }
                    padded[ch].resize(need, 0.0);
                }
                let src: [&[f32]; 2] = [padded[0].as_slice(), padded[1].as_slice()];
                let input = SequentialSliceOfSlices::new(&src, 2, need)
                    .map_err(|e| Error::Audio(e.to_string()))?;
                let mut output = SequentialSliceOfVecs::new_mut(&mut self.outbuf, 2, out_frames)
                    .map_err(|e| Error::Audio(e.to_string()))?;
                let idx = Indexing {
                    input_offset: 0,
                    output_offset: 0,
                    partial_len: partial,
                    active_channels_mask: None,
                };
                let (_, produced) = rs
                    .process_into_buffer(&input, &mut output, Some(&idx))
                    .map_err(|e| Error::Audio(e.to_string()))?;
                remaining = 0;
                partial = Some(0);
                let skip = self.delay_left.min(produced);
                self.delay_left -= skip;
                let take = (produced - skip).min(expected.saturating_sub(self.total_frames));
                if take > 0 {
                    let l: Vec<f32> = self.outbuf[0][skip..skip + take]
                        .iter()
                        .map(|&s| sanitize(s))
                        .collect();
                    let r: Vec<f32> = self.outbuf[1][skip..skip + take]
                        .iter()
                        .map(|&s| sanitize(s))
                        .collect();
                    self.emit_stereo(&l, &r)?;
                }
            }
        }
        if self.total_frames == 0 {
            return Err(Error::Audio("no audio".into()));
        }
        if let Some(w) = self.spill.take() {
            w.into_backing(self.target_rate, self.total_frames)
        } else {
            self.left.shrink_to_fit();
            self.right.shrink_to_fit();
            Ok(StereoAudio {
                rate: self.target_rate,
                frames: self.total_frames,
                backing: StereoBacking::Ram {
                    left: Arc::from(self.left),
                    right: Arc::from(self.right),
                },
            })
        }
    }
}

/// Decodes a file directly to stereo `f32` at `target_rate`, keeping normal
/// tracks (up to `ram_limit_frames`) in RAM with zero disk I/O and streaming
/// longer tracks into a temporary spill file inside `spill_dir` with O(1) RAM.
pub fn decode_stereo_streaming(
    path: &Path,
    target_rate: u32,
    max_seconds: u32,
    ram_limit_frames: usize,
    spill_dir: &Path,
) -> Result<StereoAudio, Error> {
    let mut collector =
        StereoStreamCollector::new(target_rate, max_seconds, ram_limit_frames, spill_dir);
    let mut sink = |chunk: &[f32], spec: PcmSpec| collector.push(chunk, spec);
    nikgob_import::decode::decode_file(path, &mut sink).map_err(|e| match e {
        nikgob_import::ImportError::Io { .. } => Error::Unavailable(e.to_string()),
        e => Error::Audio(e.to_string()),
    })?;
    collector.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resampling_keeps_length_and_pitch() {
        let rate = 44_100;
        let tone: Vec<f32> = (0..rate * 2).map(|i| (i as f32 / rate as f32 * 440.0 * std::f32::consts::TAU).sin()).collect();
        let a = Audio { rate: rate as u32, channels: vec![tone.clone(), tone] };
        let b = a.resampled(16_000).unwrap();
        assert_eq!(b.rate, 16_000);
        assert_eq!(b.frames(), 32_000);
        // Zero crossings of a 440 Hz tone over two seconds: about 1760.
        let m = b.mono();
        let crossings = m.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
        assert!((crossings as i32 - 880).abs() <= 3, "{crossings}");
        // No delay: the tone starts at once.
        assert!(m[..200].iter().any(|s| s.abs() > 0.3));
    }

    #[test]
    fn channel_shapes() {
        let a = Audio { rate: 10, channels: vec![vec![1.0, 3.0]] };
        assert_eq!(a.clone().stereo().channels.len(), 2);
        let b = Audio { rate: 10, channels: vec![vec![1.0, 3.0], vec![3.0, 5.0]] };
        assert_eq!(b.mono(), [2.0, 4.0]);
        assert!((b.secs() - 0.2).abs() < 1e-6);
    }

    #[test]
    fn streaming_multichannel_hires_downmixes_and_resamples_with_bounded_memory() {
        let in_rate = 192_000u32;
        let out_rate = 16_000u32;
        let channels = 6usize;
        let secs = 4usize;
        let total_frames = in_rate as usize * secs;
        let packet_frames = 2048usize;

        let mut collector = StreamCollector::new(Some(out_rate), None, 1, MAX_SECONDS, MAX_DECODE_BYTES);
        let spec = PcmSpec { sample_rate: in_rate, channels };
        let mut chunk = vec![0.0f32; packet_frames * channels];
        let mut peak_inbuf = 0usize;
        let mut produced = 0usize;
        while produced < total_frames {
            let n = (total_frames - produced).min(packet_frames);
            chunk.clear();
            for i in produced..produced + n {
                let s = (i as f32 / in_rate as f32 * 440.0 * std::f32::consts::TAU).sin();
                // Put the tone across all 6 channels with different weights averaging to `s`.
                chunk.extend_from_slice(&[s * 0.5, s * 1.5, s, s, s * 0.8, s * 1.2]);
            }
            assert!(collector.push(&chunk, spec).is_continue());
            peak_inbuf = peak_inbuf.max(collector.inbuf[0].len());
            produced += n;
        }
        // Staging buffer stays bounded to a couple of FFT chunks, never the full track.
        assert!(peak_inbuf <= CHUNK * 4, "staging buffer grew unbounded: {peak_inbuf}");

        let audio = collector.finish().unwrap();
        assert_eq!(audio.rate, out_rate);
        assert_eq!(audio.channels.len(), 1);
        assert_eq!(audio.frames(), out_rate as usize * secs);
        let m = audio.into_mono();
        let crossings = m.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
        assert!((crossings as i32 - 440 * secs as i32).abs() <= 4, "{crossings}");
        assert!(m[..200].iter().any(|s| s.abs() > 0.3), "unexpected start delay");
    }

    #[test]
    fn decode_for_streams_multichannel_wav_and_rejects_over_limit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("six_ch.wav");
        let rate = 96_000u32;
        let channels = 6u16;
        let frames = rate as usize * 2;
        let spec = hound::WavSpec {
            channels,
            sample_rate: rate,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut w = hound::WavWriter::create(&path, spec).unwrap();
        for i in 0..frames {
            let s = (i as f32 / rate as f32 * 440.0 * std::f32::consts::TAU).sin() * 0.5;
            for _ in 0..channels {
                w.write_sample(s).unwrap();
            }
        }
        w.finalize().unwrap();

        let mono_16k = decode_for(&path, 16_000, 1).unwrap();
        assert_eq!(mono_16k.rate, 16_000);
        assert_eq!(mono_16k.channels.len(), 1);
        assert_eq!(mono_16k.frames(), 32_000);

        // Default decode downmixes 6ch to mono and caps >48 kHz incrementally.
        let capped = decode(&path).unwrap();
        assert_eq!(capped.rate, DEFAULT_MAX_RATE);
        assert_eq!(capped.channels.len(), 1);
        assert_eq!(capped.frames(), DEFAULT_MAX_RATE as usize * 2);

        // Longer than max_seconds returns an explicit error instead of silently truncating.
        let err = decode_with(&path, Some(16_000), None, 1, 1, MAX_DECODE_BYTES).unwrap_err();
        assert!(matches!(err, Error::Audio(ref m) if m.contains("maximum alignment length")), "{err}");

        // Exceeding memory budget returns an explicit error.
        let err = decode_with(&path, Some(16_000), None, 1, MAX_SECONDS, 1024).unwrap_err();
        assert!(matches!(err, Error::Audio(ref m) if m.contains("memory budget")), "{err}");
    }

    #[test]
    fn decode_stereo_streaming_matches_between_ram_and_disk_spill_and_cleans_up() {
        let dir = tempfile::tempdir().unwrap();
        let spill_dir = dir.path().join("spill");
        let wav_path = dir.path().join("stereo_48k.wav");
        let rate = 48_000u32;
        let frames = 24_000usize;
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: rate,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut w = hound::WavWriter::create(&wav_path, spec).unwrap();
        for i in 0..frames {
            let t = i as f32 / rate as f32;
            w.write_sample((t * 440.0 * std::f32::consts::TAU).sin() * 0.4)
                .unwrap();
            w.write_sample((t * 660.0 * std::f32::consts::TAU).cos() * 0.3)
                .unwrap();
        }
        w.finalize().unwrap();

        let ram = decode_stereo_streaming(&wav_path, 44_100, 60, 1_000_000, &spill_dir).unwrap();
        assert!(!ram.is_spilled());
        assert!(ram.ram_slices().is_some());
        assert!(!spill_dir.exists(), "RAM path must not create spill files");

        {
            let spilled =
                decode_stereo_streaming(&wav_path, 44_100, 60, 1_024, &spill_dir).unwrap();
            assert!(spilled.is_spilled());
            assert!(spilled.ram_slices().is_none());
            assert_eq!(spilled.frames(), ram.frames());

            let len = 4_096usize;
            let (mut rl, mut rr) = (vec![0.0; len], vec![0.0; len]);
            let (mut dl, mut dr) = (vec![0.0; len], vec![0.0; len]);
            ram.read_reflected(-512, len, &mut rl, &mut rr).unwrap();
            spilled.read_reflected(-512, len, &mut dl, &mut dr).unwrap();
            assert_eq!(rl, dl);
            assert_eq!(rr, dr);

            let tail_start = ram.frames() as isize - 1_000;
            ram.read_reflected(tail_start, len, &mut rl, &mut rr).unwrap();
            spilled
                .read_reflected(tail_start, len, &mut dl, &mut dr)
                .unwrap();
            assert_eq!(rl, dl);
            assert_eq!(rr, dr);
        }

        let leftovers: Vec<_> = fs::read_dir(&spill_dir)
            .unwrap()
            .filter_map(Result::ok)
            .collect();
        assert!(
            leftovers.is_empty(),
            "spill file must be removed on drop: {leftovers:?}"
        );
    }

    #[test]
    fn reflect_index_is_o1_and_matches_mirror_folding() {
        fn ref_slow(mut idx: isize, len: usize) -> usize {
            if len <= 1 {
                return 0;
            }
            let last = (len - 1) as isize;
            while idx < 0 || idx > last {
                if idx < 0 {
                    idx = -idx;
                }
                if idx > last {
                    idx = 2 * last - idx;
                }
            }
            idx as usize
        }

        for len in [0usize, 1, 2, 3, 10] {
            for idx in -40isize..=40 {
                let got = reflect_index(idx, len);
                assert_eq!(got, ref_slow(idx, len), "len={len} idx={idx}");
                if len > 0 {
                    assert!(got < len);
                }
            }
            for &extreme in &[
                -1_000_000isize,
                -374_850,
                374_850,
                1_000_000,
                isize::MIN,
                isize::MAX,
            ] {
                let got = reflect_index(extreme, len);
                if len == 0 {
                    assert_eq!(got, 0);
                } else {
                    assert!(got < len, "len={len} extreme={extreme} got={got}");
                }
            }
        }
        assert_eq!(reflect_index(374_850, 2), 0);
        assert_eq!(reflect_index(374_851, 2), 1);
        assert_eq!(reflect_index(-374_851, 2), 1);
    }
}
