//! The voice out of the mix: an MDX-Net vocal model (UVR's Kim Vocal 2)
//! on the short-time spectrum of 44.1 kHz stereo, chunk by chunk, as UVR
//! runs it (the model takes the real and imaginary parts of both channels
//! up to `dim_f` bins and gives the voice's back).

use std::sync::Arc;

use realfft::{RealFftPlanner, num_complex::Complex32};

use crate::Error;
use crate::audio::{Audio, StereoAudio};
use crate::engine::Model;

/// The rate the model works at.
pub const RATE: u32 = 44_100;

#[derive(Clone, Copy, Debug)]
pub struct MdxSpec {
    pub n_fft: usize,
    pub hop: usize,
    /// Frequency bins the model sees.
    pub dim_f: usize,
    /// Frames of one chunk.
    pub dim_t: usize,
}

impl MdxSpec {
    /// Non-overlapping output stride in frames produced by one MDX-Net chunk
    /// (`hop * (dim_t - 1) - n_fft`).
    pub const fn chunk_step(self) -> usize {
        self.hop * (self.dim_t - 1) - self.n_fft
    }
}

/// Kim Vocal 2.
pub const KIM_VOCAL_2: MdxSpec = MdxSpec { n_fft: 7680, hop: 1024, dim_f: 3072, dim_t: 256 };

/// Exact non-overlapping output stride in frames for one [`KIM_VOCAL_2`] chunk
/// (253,440 frames ≈ 5.75 s at 44.1 kHz).
pub const KIM_VOCAL_2_STEP: usize = KIM_VOCAL_2.chunk_step();

/// Reusable per-chunk working buffers shared across all chunks of one
/// separation pass so STFT/iSTFT and ONNX I/O allocate once per track instead
/// of ~40 MiB per chunk.
struct ChunkScratch {
    input: Vec<f32>,
    output: Vec<f32>,
    wav_l: Vec<f32>,
    wav_r: Vec<f32>,
    stft_out: Vec<Complex32>,
    fft_in: Vec<f32>,
    fft_out: Vec<Complex32>,
    istft_s: Vec<Complex32>,
    istft_sig: Vec<f32>,
    istft_norm: Vec<f32>,
    ifft_out: Vec<f32>,
    wav_out: Vec<f32>,
}

impl ChunkScratch {
    fn new(
        spec: MdxSpec,
        chunk_len: usize,
        fwd: &Arc<dyn realfft::RealToComplex<f32>>,
        inv: &Arc<dyn realfft::ComplexToReal<f32>>,
    ) -> Self {
        let bins = spec.n_fft / 2 + 1;
        let plane = spec.dim_f * spec.dim_t;
        let total = chunk_len + spec.n_fft;
        Self {
            input: vec![0.0f32; 4 * plane],
            output: Vec::with_capacity(4 * plane),
            wav_l: vec![0.0f32; chunk_len],
            wav_r: vec![0.0f32; chunk_len],
            stft_out: vec![Complex32::new(0.0, 0.0); spec.dim_t * bins],
            fft_in: fwd.make_input_vec(),
            fft_out: fwd.make_output_vec(),
            istft_s: vec![Complex32::new(0.0, 0.0); spec.dim_t * bins],
            istft_sig: vec![0.0f32; total],
            istft_norm: vec![0.0f32; total],
            ifft_out: inv.make_output_vec(),
            wav_out: vec![0.0f32; chunk_len],
        }
    }
}

/// The voice of `mix` (44.1 kHz; mono is doubled). `progress` gets the done
/// share after each chunk and stops the work when it returns false.
pub fn vocals(model: &mut Model, spec: MdxSpec, mix: Audio, progress: &mut dyn FnMut(f32) -> bool) -> Result<Audio, Error> {
    vocals_ref(model, spec, &mix, progress)
}

/// [`vocals`] borrowing `mix` without cloning or allocating a full-track
/// padded copy.
pub(crate) fn vocals_ref(
    model: &mut Model,
    spec: MdxSpec,
    mix: &Audio,
    progress: &mut dyn FnMut(f32) -> bool,
) -> Result<Audio, Error> {
    let stereo = StereoMix::new(mix)?;
    let src = stereo.channels();
    let n = src[0].len();
    let rate = mix.rate;
    if n == 0 {
        return Ok(Audio { rate, channels: vec![Vec::new(), Vec::new()] });
    }
    let chunk = spec.hop * (spec.dim_t - 1);
    let trim = spec.n_fft / 2;
    let step = chunk - 2 * trim;
    let pad = step - n % step;
    let mut planner = RealFftPlanner::<f32>::new();
    let fwd = planner.plan_fft_forward(spec.n_fft);
    let inv = planner.plan_fft_inverse(spec.n_fft);
    let window = hann(spec.n_fft);
    let bins = spec.n_fft / 2 + 1;
    let mut scratch = ChunkScratch::new(spec, chunk, &fwd, &inv);
    let shape = [1usize, 4, spec.dim_f, spec.dim_t];

    let mut out: Vec<Vec<f32>> = vec![vec![0.0; n]; 2];
    let chunks = (n + pad) / step;
    for k in 0..chunks {
        let at = k * step;
        if at >= n {
            break;
        }
        let valid = (n - at).min(step);
        for (c, ch) in src.iter().enumerate() {
            scratch.wav_l.fill(0.0);
            let dst_start = trim.saturating_sub(at);
            let src_start = at.saturating_sub(trim);
            if src_start < n {
                let copy_len = (chunk - dst_start).min(n - src_start);
                scratch.wav_l[dst_start..dst_start + copy_len]
                    .copy_from_slice(&ch[src_start..src_start + copy_len]);
            }
            stft_into(&scratch.wav_l, spec, &window, &fwd, &mut scratch.stft_out, &mut scratch.fft_in, &mut scratch.fft_out);
            for t in 0..spec.dim_t {
                for f in 0..spec.dim_f {
                    let z = scratch.stft_out[t * bins + f];
                    scratch.input[((2 * c) * spec.dim_f + f) * spec.dim_t + t] = z.re;
                    scratch.input[((2 * c + 1) * spec.dim_f + f) * spec.dim_t + t] = z.im;
                }
            }
        }
        model.run_f32_slice_into(&shape, &scratch.input, &mut scratch.output)?;
        if scratch.output.len() != 4 * spec.dim_f * spec.dim_t {
            return Err(Error::Model(format!("separation gave {} values", scratch.output.len())));
        }
        for c in 0..2 {
            scratch.istft_s.fill(Complex32::new(0.0, 0.0));
            for t in 0..spec.dim_t {
                for f in 0..spec.dim_f {
                    scratch.istft_s[t * bins + f] = Complex32::new(
                        scratch.output[((2 * c) * spec.dim_f + f) * spec.dim_t + t],
                        scratch.output[((2 * c + 1) * spec.dim_f + f) * spec.dim_t + t],
                    );
                }
            }
            istft_into(
                &mut scratch.istft_s,
                spec,
                &window,
                &inv,
                chunk,
                &mut scratch.istft_sig,
                &mut scratch.istft_norm,
                &mut scratch.ifft_out,
                &mut scratch.wav_out,
            );
            out[c][at..at + valid].copy_from_slice(&scratch.wav_out[trim..trim + valid]);
        }
        if !progress((k + 1) as f32 / chunks as f32) {
            return Err(Error::Stopped);
        }
    }
    Ok(Audio { rate, channels: out })
}

#[inline]
fn sanitize_sample(s: f32) -> f32 {
    if s.is_finite() { s } else { 0.0 }
}

#[inline]
fn subtract_sample(mix: f32, vocal: f32) -> f32 {
    (sanitize_sample(mix) - sanitize_sample(vocal)).clamp(-1.0, 1.0)
}

/// Borrowed or downmixed stereo view over an [`Audio`] buffer without cloning
/// already-stereo or mono tracks.
enum StereoMix<'a> {
    Borrowed([&'a [f32]; 2]),
    Mono(Vec<f32>),
}

impl<'a> StereoMix<'a> {
    fn new(mix: &'a Audio) -> Result<Self, Error> {
        match mix.channels.len() {
            0 => Ok(Self::Borrowed([&[], &[]])),
            1 => Ok(Self::Borrowed([mix.channels[0].as_slice(), mix.channels[0].as_slice()])),
            2 => {
                let (l, r) = (mix.channels[0].as_slice(), mix.channels[1].as_slice());
                if l.len() != r.len() {
                    return Err(Error::Audio(format!(
                        "unequal stereo channel lengths ({} vs {})",
                        l.len(),
                        r.len()
                    )));
                }
                Ok(Self::Borrowed([l, r]))
            }
            _ => Ok(Self::Mono(mix.mono())),
        }
    }

    fn channels(&self) -> [&[f32]; 2] {
        match self {
            Self::Borrowed(ch) => *ch,
            Self::Mono(m) => [m.as_slice(), m.as_slice()],
        }
    }
}

/// Priority-preemptible circular chunk scheduler.
///
/// Starts at `start_chunk = (start_frame / step_frames).min(total_chunks - 1)`,
/// advances `start_chunk..total_chunks`, wraps `0..start_chunk`, and jumps
/// immediately to any uncomputed priority chunk returned by the caller.
struct ChunkScheduler {
    done: Vec<bool>,
    remaining: usize,
    cursor: usize,
}

impl ChunkScheduler {
    fn new(total_chunks: usize, start_frame: usize, step_frames: usize) -> Self {
        let cursor = if total_chunks == 0 {
            0
        } else {
            (start_frame / step_frames.max(1)).min(total_chunks - 1)
        };
        Self {
            done: vec![false; total_chunks],
            remaining: total_chunks,
            cursor,
        }
    }

    fn next(&mut self, priority: Option<usize>) -> Option<usize> {
        if self.remaining == 0 {
            return None;
        }
        let total = self.done.len();
        if let Some(p) = priority
            && p < total
        {
            if !self.done[p] {
                self.done[p] = true;
                self.remaining -= 1;
                self.cursor = (p + 1) % total;
                return Some(p);
            }
            // Already computed: follow playback forward from after `p`.
            self.cursor = (p + 1) % total;
        }
        for offset in 0..total {
            let idx = (self.cursor + offset) % total;
            if !self.done[idx] {
                self.done[idx] = true;
                self.remaining -= 1;
                self.cursor = (idx + 1) % total;
                return Some(idx);
            }
        }
        None
    }
}

/// Callback invoked as each completed 44.1 kHz stereo chunk finishes:
/// `(chunk_idx, start_frame, inst_l, inst_r, voc_l, voc_r)`.
pub type ChunkCallback<'a> =
    &'a mut dyn FnMut(usize, usize, Vec<f32>, Vec<f32>, Vec<f32>, Vec<f32>);

/// Zero-duplication chunk callback for [`vocals_streaming_stereo`] and
/// [`vocals_roformer_streaming_stereo`]: receives `(chunk_idx, start_frame,
/// inst_opt, voc_l, voc_r)`. `inst_opt` is `None` for RAM-backed mixes (where
/// playback and encoding derive `mix - voc` on the fly) and `Some((inst_l,
/// inst_r))` for disk-spilled long tracks.
pub type StreamingChunkCallback<'a> =
    &'a mut dyn FnMut(usize, usize, Option<(Vec<f32>, Vec<f32>)>, Vec<f32>, Vec<f32>);

/// Zero-duplication streaming MDX-Net vocal separation over a RAM-backed or
/// disk-spilled [`StereoAudio`] without retaining full-track `inst_out` or
/// `voc_out` copies in memory.
pub fn vocals_streaming_stereo(
    model: &mut Model,
    spec: MdxSpec,
    mix: &StereoAudio,
    emit_inst: bool,
    start_frame: usize,
    next_priority: &mut dyn FnMut() -> Option<usize>,
    on_chunk: StreamingChunkCallback<'_>,
    progress: &mut dyn FnMut(f32) -> bool,
) -> Result<(), Error> {
    let shape = [1usize, 4, spec.dim_f, spec.dim_t];
    vocals_streaming_stereo_with(
        &mut |input, out| model.run_f32_slice_into(&shape, input, out),
        spec,
        mix,
        emit_inst,
        start_frame,
        next_priority,
        on_chunk,
        progress,
    )
}

#[allow(clippy::too_many_arguments)]
fn vocals_streaming_stereo_with(
    run: &mut dyn FnMut(&[f32], &mut Vec<f32>) -> Result<(), Error>,
    spec: MdxSpec,
    mix: &StereoAudio,
    emit_inst: bool,
    start_frame: usize,
    next_priority: &mut dyn FnMut() -> Option<usize>,
    on_chunk: StreamingChunkCallback<'_>,
    progress: &mut dyn FnMut(f32) -> bool,
) -> Result<(), Error> {
    let n = mix.frames();
    if n == 0 {
        return Ok(());
    }
    let trim = spec.n_fft / 2;
    let chunk = spec.hop.saturating_mul(spec.dim_t.saturating_sub(1));
    if chunk <= 2 * trim || spec.n_fft == 0 {
        return Err(Error::Model("invalid MDX-Net chunk geometry".into()));
    }
    let step = chunk - 2 * trim;
    let bins = spec.n_fft / 2 + 1;
    if spec.dim_f > bins {
        return Err(Error::Model("MDX-Net dim_f exceeds FFT bins".into()));
    }

    let total_chunks = n.div_ceil(step);
    let mut scheduler = ChunkScheduler::new(total_chunks, start_frame, step);
    let mut planner = RealFftPlanner::<f32>::new();
    let fwd = planner.plan_fft_forward(spec.n_fft);
    let inv = planner.plan_fft_inverse(spec.n_fft);
    let window = hann(spec.n_fft);
    let mut scratch = ChunkScratch::new(spec, chunk, &fwd, &inv);
    let mut completed = 0usize;

    while let Some(k) = scheduler.next(next_priority()) {
        let at = k * step;
        let valid = (n - at).min(step);

        scratch.wav_l.fill(0.0);
        scratch.wav_r.fill(0.0);
        let dst_start = trim.saturating_sub(at);
        let src_start = at.saturating_sub(trim);
        if src_start < n {
            let copy_len = (chunk - dst_start).min(n - src_start);
            mix.read_range(
                src_start,
                copy_len,
                &mut scratch.wav_l[dst_start..dst_start + copy_len],
                &mut scratch.wav_r[dst_start..dst_start + copy_len],
            )?;
        }

        for c in 0..2 {
            let wav = if c == 0 {
                &scratch.wav_l
            } else {
                &scratch.wav_r
            };
            stft_into(
                wav,
                spec,
                &window,
                &fwd,
                &mut scratch.stft_out,
                &mut scratch.fft_in,
                &mut scratch.fft_out,
            );
            for t in 0..spec.dim_t {
                for f in 0..spec.dim_f {
                    let z = scratch.stft_out[t * bins + f];
                    scratch.input[((2 * c) * spec.dim_f + f) * spec.dim_t + t] = z.re;
                    scratch.input[((2 * c + 1) * spec.dim_f + f) * spec.dim_t + t] = z.im;
                }
            }
        }

        run(&scratch.input, &mut scratch.output)?;
        if scratch.output.len() != 4 * spec.dim_f * spec.dim_t {
            return Err(Error::Model(format!("separation gave {} values", scratch.output.len())));
        }
        if scratch.output.iter().any(|v| !v.is_finite()) {
            return Err(Error::Model("separation gave values that are not numbers".into()));
        }

        let mut voc_ch: [Vec<f32>; 2] = [Vec::new(), Vec::new()];
        let mut inst_ch: [Vec<f32>; 2] = [Vec::new(), Vec::new()];
        for c in 0..2 {
            scratch.istft_s.fill(Complex32::new(0.0, 0.0));
            for t in 0..spec.dim_t {
                for f in 0..spec.dim_f {
                    scratch.istft_s[t * bins + f] = Complex32::new(
                        scratch.output[((2 * c) * spec.dim_f + f) * spec.dim_t + t],
                        scratch.output[((2 * c + 1) * spec.dim_f + f) * spec.dim_t + t],
                    );
                }
            }
            istft_into(
                &mut scratch.istft_s,
                spec,
                &window,
                &inv,
                chunk,
                &mut scratch.istft_sig,
                &mut scratch.istft_norm,
                &mut scratch.ifft_out,
                &mut scratch.wav_out,
            );
            let mut voc = Vec::with_capacity(valid);
            if emit_inst {
                let mix_slice = if c == 0 {
                    &scratch.wav_l[trim..trim + valid]
                } else {
                    &scratch.wav_r[trim..trim + valid]
                };
                let mut inst = Vec::with_capacity(valid);
                for (&m, &v) in mix_slice.iter().zip(&scratch.wav_out[trim..trim + valid]) {
                    let v = sanitize_sample(v);
                    voc.push(v);
                    inst.push(subtract_sample(m, v));
                }
                inst_ch[c] = inst;
            } else {
                for &v in &scratch.wav_out[trim..trim + valid] {
                    voc.push(sanitize_sample(v));
                }
            }
            voc_ch[c] = voc;
        }

        let [voc_l, voc_r] = voc_ch;
        let inst_opt = if emit_inst {
            let [inst_l, inst_r] = inst_ch;
            Some((inst_l, inst_r))
        } else {
            None
        };
        on_chunk(k, at, inst_opt, voc_l, voc_r);

        completed += 1;
        if !progress(completed as f32 / total_chunks as f32) {
            return Err(Error::Stopped);
        }
    }

    Ok(())
}

/// Streaming chunk-by-chunk MDX-Net vocal separation (e.g. [`KIM_VOCAL_2`]).
///
/// Extracts exact non-overlapping chunks of stride `spec.chunk_step()`
/// (~253,440 frames = 5.75 s for Kim Vocal 2), starting at the chunk containing
/// `start_frame`, advancing to the end of the track, then wrapping `0..start_chunk`.
/// `next_priority` is checked before every chunk so seeks jump straight to an
/// uncomputed chunk.
///
/// As soon as each chunk finishes, `on_chunk(chunk_idx, start_frame, inst_l,
/// inst_r, voc_l, voc_r)` receives sample-aligned 44.1 kHz stereo samples with
/// `inst = (mix - voc).clamp(-1.0, 1.0)`. `progress` is checked after every
/// chunk and stops immediately (`Err(Error::Stopped)`) when returning `false`.
///
/// Returns the complete assembled `(instrumental, vocals)` stereo [`Audio`] pair.
pub fn vocals_streaming(
    model: &mut Model,
    spec: MdxSpec,
    mix: &Audio,
    start_frame: usize,
    next_priority: &mut dyn FnMut() -> Option<usize>,
    on_chunk: ChunkCallback<'_>,
    progress: &mut dyn FnMut(f32) -> bool,
) -> Result<(Audio, Audio), Error> {
    let shape = [1usize, 4, spec.dim_f, spec.dim_t];
    vocals_streaming_with(
        &mut |x, out| model.run_f32_slice_into(&shape, x, out),
        spec,
        mix,
        start_frame,
        next_priority,
        on_chunk,
        progress,
    )
}

fn vocals_streaming_with(
    run: &mut dyn FnMut(&[f32], &mut Vec<f32>) -> Result<(), Error>,
    spec: MdxSpec,
    mix: &Audio,
    start_frame: usize,
    next_priority: &mut dyn FnMut() -> Option<usize>,
    on_chunk: ChunkCallback<'_>,
    progress: &mut dyn FnMut(f32) -> bool,
) -> Result<(Audio, Audio), Error> {
    let stereo = StereoMix::new(mix)?;
    let src = stereo.channels();
    let n = src[0].len();
    let rate = mix.rate;
    if n == 0 {
        let empty = Audio { rate, channels: vec![Vec::new(), Vec::new()] };
        return Ok((empty.clone(), empty));
    }
    let audio_mix = StereoAudio::from_audio(Audio {
        rate,
        channels: vec![src[0].to_vec(), src[1].to_vec()],
    });
    let mut inst_out = vec![vec![0.0f32; n]; 2];
    let mut voc_out = vec![vec![0.0f32; n]; 2];
    vocals_streaming_stereo_with(
        run,
        spec,
        &audio_mix,
        true,
        start_frame,
        next_priority,
        &mut |idx, at, inst_opt, voc_l, voc_r| {
            let (inst_l, inst_r) = inst_opt.expect("emit_inst=true");
            let valid = voc_l.len();
            inst_out[0][at..at + valid].copy_from_slice(&inst_l);
            inst_out[1][at..at + valid].copy_from_slice(&inst_r);
            voc_out[0][at..at + valid].copy_from_slice(&voc_l);
            voc_out[1][at..at + valid].copy_from_slice(&voc_r);
            on_chunk(idx, at, inst_l, inst_r, voc_l, voc_r);
        },
        progress,
    )?;
    Ok((
        Audio { rate, channels: inst_out },
        Audio { rate, channels: voc_out },
    ))
}

/// Mel-Band RoFormer (Kim's vocal model, deep mode): the model gives a
/// complex mask over the short-time spectrum of an 8 s stereo chunk
/// (n_fft 2048, hop 441: 1025 bins × 801 frames, the planes L.re, L.im,
/// R.re, R.im), the voice is the mix's spectrum times it.
pub const ROFORMER: MdxSpec = MdxSpec { n_fft: 2048, hop: 441, dim_f: 1025, dim_t: 801 };
/// Samples of one chunk (8 s).
pub const ROFORMER_CHUNK: usize = 352_800;
/// Symmetric STFT/attention context halo on each side of a streaming RoFormer
/// chunk (0.5 s = 50 STFT hops at 44.1 kHz). Trimming both halos eliminates
/// boundary seams while staying completely stateless and order-independent.
pub const ROFORMER_HALO: usize = 22_050;
/// Exact non-overlapping streaming output stride for Mel-Band RoFormer
/// (`ROFORMER_CHUNK - 2 * ROFORMER_HALO = 308,700` frames = 7.0 s = 700 hops).
pub const ROFORMER_STREAM_STEP: usize = ROFORMER_CHUNK - 2 * ROFORMER_HALO;

/// The voice of `mix` (44.1 kHz; mono is doubled) by Mel-Band RoFormer, as
/// its training code runs it (`demix`): chunks every `step` samples (half
/// a chunk: each moment heard twice; a whole chunk: once, half the work),
/// faded in and out over a tenth of a chunk where they overlap and added
/// up, weighed by the fades. `progress` as for [`vocals`].
pub fn vocals_roformer(model: &mut Model, mix: Audio, step: usize, masks: bool, progress: &mut dyn FnMut(f32) -> bool) -> Result<Audio, Error> {
    vocals_roformer_ref(model, &mix, step, masks, progress)
}

/// [`vocals_roformer`] borrowing `mix` so callers do not have to clone the
/// full stereo track before attempting deep separation.
pub(crate) fn vocals_roformer_ref(model: &mut Model, mix: &Audio, step: usize, masks: bool, progress: &mut dyn FnMut(f32) -> bool) -> Result<Audio, Error> {
    let shape = [1usize, 4, ROFORMER.dim_f, ROFORMER.dim_t];
    roformer_with_ref(
        &mut |x, out| model.run_f32_slice_into(&shape, x, out),
        mix,
        step,
        masks,
        progress,
    )
}

/// Zero-duplication streaming Mel-Band RoFormer separation using stateless
/// symmetric context halos (`[ROFORMER_HALO .. ROFORMER_HALO + ROFORMER_STREAM_STEP]`)
/// so every chunk is seam-free and bit-for-bit identical regardless of
/// `ChunkScheduler` execution order or seek preemption.
#[allow(clippy::too_many_arguments)]
pub fn vocals_roformer_streaming_stereo(
    model: &mut Model,
    mix: &StereoAudio,
    masks: bool,
    emit_inst: bool,
    start_frame: usize,
    next_priority: &mut dyn FnMut() -> Option<usize>,
    on_chunk: StreamingChunkCallback<'_>,
    progress: &mut dyn FnMut(f32) -> bool,
) -> Result<(), Error> {
    let shape = [1usize, 4, ROFORMER.dim_f, ROFORMER.dim_t];
    roformer_streaming_stereo_with(
        &mut |x, out| model.run_f32_slice_into(&shape, x, out),
        mix,
        masks,
        emit_inst,
        start_frame,
        next_priority,
        on_chunk,
        progress,
    )
}

#[allow(clippy::too_many_arguments)]
fn roformer_streaming_stereo_with(
    run: &mut dyn FnMut(&[f32], &mut Vec<f32>) -> Result<(), Error>,
    mix: &StereoAudio,
    masks: bool,
    emit_inst: bool,
    start_frame: usize,
    next_priority: &mut dyn FnMut() -> Option<usize>,
    on_chunk: StreamingChunkCallback<'_>,
    progress: &mut dyn FnMut(f32) -> bool,
) -> Result<(), Error> {
    let n = mix.frames();
    if n == 0 {
        return Ok(());
    }

    let spec = ROFORMER;
    let chunk = ROFORMER_CHUNK;
    let halo = ROFORMER_HALO;
    let step = ROFORMER_STREAM_STEP;
    let total_chunks = n.div_ceil(step);
    let mut scheduler = ChunkScheduler::new(total_chunks, start_frame, step);

    let mut planner = RealFftPlanner::<f32>::new();
    let fwd = planner.plan_fft_forward(spec.n_fft);
    let inv = planner.plan_fft_inverse(spec.n_fft);
    let window = hann(spec.n_fft);
    let bins = spec.n_fft / 2 + 1;
    let plane = spec.dim_f * spec.dim_t;
    let mut scratch = ChunkScratch::new(spec, chunk, &fwd, &inv);
    let mut completed = 0usize;

    while let Some(k) = scheduler.next(next_priority()) {
        let at = k * step;
        let valid = (n - at).min(step);

        // Read symmetric 8.0 s window `[at - HALO .. at - HALO + ROFORMER_CHUNK]`
        // with mirror reflection at track boundaries so both chunk edges sit
        // 500 ms inside STFT + attention context independently of chunk order.
        let win_start = at as isize - halo as isize;
        mix.read_reflected(win_start, chunk, &mut scratch.wav_l, &mut scratch.wav_r)?;

        for c in 0..2 {
            let wav = if c == 0 {
                &scratch.wav_l
            } else {
                &scratch.wav_r
            };
            stft_into(
                wav,
                spec,
                &window,
                &fwd,
                &mut scratch.stft_out,
                &mut scratch.fft_in,
                &mut scratch.fft_out,
            );
            for t in 0..spec.dim_t {
                for f in 0..spec.dim_f {
                    let z = scratch.stft_out[t * bins + f];
                    scratch.input[(2 * c) * plane + f * spec.dim_t + t] = z.re;
                    scratch.input[(2 * c + 1) * plane + f * spec.dim_t + t] = z.im;
                }
            }
        }

        run(&scratch.input, &mut scratch.output)?;
        if scratch.output.iter().any(|v| !v.is_finite()) {
            return Err(Error::Model("separation gave values that are not numbers".into()));
        }
        if scratch.output.len() != 4 * plane {
            return Err(Error::Model(format!("separation gave {} values", scratch.output.len())));
        }

        let mut voc_ch: [Vec<f32>; 2] = [Vec::new(), Vec::new()];
        let mut inst_ch: [Vec<f32>; 2] = [Vec::new(), Vec::new()];
        for c in 0..2 {
            scratch.istft_s.fill(Complex32::new(0.0, 0.0));
            for t in 0..spec.dim_t {
                // Leave the DC bin out of the voice (`zero_dc`), matching `roformer_with_ref`.
                for f in 1..spec.dim_f {
                    let re = (2 * c) * plane + f * spec.dim_t + t;
                    let im = re + plane;
                    let (m, q) = (scratch.output[re], scratch.output[im]);
                    scratch.istft_s[t * bins + f] = if masks {
                        let (a, b) = (scratch.input[re], scratch.input[im]);
                        Complex32::new(a * m - b * q, a * q + b * m)
                    } else {
                        Complex32::new(m, q)
                    };
                }
            }
            istft_into(
                &mut scratch.istft_s,
                spec,
                &window,
                &inv,
                chunk,
                &mut scratch.istft_sig,
                &mut scratch.istft_norm,
                &mut scratch.ifft_out,
                &mut scratch.wav_out,
            );
            let mut voc = Vec::with_capacity(valid);
            if emit_inst {
                let mix_slice = if c == 0 {
                    &scratch.wav_l[halo..halo + valid]
                } else {
                    &scratch.wav_r[halo..halo + valid]
                };
                let mut inst = Vec::with_capacity(valid);
                for (&m, &v) in mix_slice.iter().zip(&scratch.wav_out[halo..halo + valid]) {
                    let v = sanitize_sample(v);
                    voc.push(v);
                    inst.push(subtract_sample(m, v));
                }
                inst_ch[c] = inst;
            } else {
                for &v in &scratch.wav_out[halo..halo + valid] {
                    voc.push(sanitize_sample(v));
                }
            }
            voc_ch[c] = voc;
        }

        let [voc_l, voc_r] = voc_ch;
        let inst_opt = if emit_inst {
            let [inst_l, inst_r] = inst_ch;
            Some((inst_l, inst_r))
        } else {
            None
        };
        on_chunk(k, at, inst_opt, voc_l, voc_r);

        completed += 1;
        if !progress(completed as f32 / total_chunks as f32) {
            return Err(Error::Stopped);
        }
    }

    Ok(())
}

/// Streaming chunk-by-chunk Mel-Band RoFormer vocal separation.
///
/// Uses stateless symmetric context halos (`ROFORMER_HALO = 22,050`, stride
/// `ROFORMER_STREAM_STEP = 308,700` = 7.0 s at 44.1 kHz) so every chunk is
/// seam-free and immediately playable regardless of seek order.
pub fn vocals_roformer_streaming(
    model: &mut Model,
    mix: &Audio,
    masks: bool,
    start_frame: usize,
    next_priority: &mut dyn FnMut() -> Option<usize>,
    on_chunk: ChunkCallback<'_>,
    progress: &mut dyn FnMut(f32) -> bool,
) -> Result<(Audio, Audio), Error> {
    let shape = [1usize, 4, ROFORMER.dim_f, ROFORMER.dim_t];
    roformer_streaming_with(
        &mut |x, out| model.run_f32_slice_into(&shape, x, out),
        mix,
        masks,
        start_frame,
        next_priority,
        on_chunk,
        progress,
    )
}

fn roformer_streaming_with(
    run: &mut dyn FnMut(&[f32], &mut Vec<f32>) -> Result<(), Error>,
    mix: &Audio,
    masks: bool,
    start_frame: usize,
    next_priority: &mut dyn FnMut() -> Option<usize>,
    on_chunk: ChunkCallback<'_>,
    progress: &mut dyn FnMut(f32) -> bool,
) -> Result<(Audio, Audio), Error> {
    let stereo = StereoMix::new(mix)?;
    let src = stereo.channels();
    let n = src[0].len();
    let rate = mix.rate;
    if n == 0 {
        let empty = Audio { rate, channels: vec![Vec::new(), Vec::new()] };
        return Ok((empty.clone(), empty));
    }
    let audio_mix = StereoAudio::from_audio(Audio {
        rate,
        channels: vec![src[0].to_vec(), src[1].to_vec()],
    });
    let mut inst_out = vec![vec![0.0f32; n]; 2];
    let mut voc_out = vec![vec![0.0f32; n]; 2];
    roformer_streaming_stereo_with(
        run,
        &audio_mix,
        masks,
        true,
        start_frame,
        next_priority,
        &mut |idx, at, inst_opt, voc_l, voc_r| {
            let (inst_l, inst_r) = inst_opt.expect("emit_inst=true");
            let valid = voc_l.len();
            inst_out[0][at..at + valid].copy_from_slice(&inst_l);
            inst_out[1][at..at + valid].copy_from_slice(&inst_r);
            voc_out[0][at..at + valid].copy_from_slice(&voc_l);
            voc_out[1][at..at + valid].copy_from_slice(&voc_r);
            on_chunk(idx, at, inst_l, inst_r, voc_l, voc_r);
        },
        progress,
    )?;
    Ok((
        Audio { rate, channels: inst_out },
        Audio { rate, channels: voc_out },
    ))
}

/// [`vocals_roformer`] with the model as a function from a chunk's
/// spectrum to its mask (`masks`), or to the voice's spectrum.
#[cfg(test)]
fn roformer_with(
    run: &mut dyn FnMut(&[f32], &mut Vec<f32>) -> Result<(), Error>,
    mix: Audio,
    step: usize,
    masks: bool,
    progress: &mut dyn FnMut(f32) -> bool,
) -> Result<Audio, Error> {
    roformer_with_ref(run, &mix, step, masks, progress)
}

fn roformer_with_ref(
    run: &mut dyn FnMut(&[f32], &mut Vec<f32>) -> Result<(), Error>,
    mix: &Audio,
    step: usize,
    masks: bool,
    progress: &mut dyn FnMut(f32) -> bool,
) -> Result<Audio, Error> {
    let spec = ROFORMER;
    let chunk = ROFORMER_CHUNK;
    let step = step.clamp(1, chunk);
    let border = chunk - step;
    // Fades only where chunks overlap: chunks one after another meet
    // whole (faded, both would weigh nothing where they meet).
    let fade = (chunk / 10).min(border);
    let rate = mix.rate;
    let n = mix.frames();
    // Overlapping chunks: the song is reflected at both ends so its first
    // and last moments are heard as often as the rest.
    let padded = border > 0 && n > 2 * border;
    let owned_src: Vec<Vec<f32>> = if !padded && (mix.channels.len() == 2 || mix.channels.len() == 1) {
        Vec::new()
    } else {
        match mix.channels.len() {
            2 => mix.channels.iter().map(|c| if padded { reflect_pad(c, border) } else { c.clone() }).collect(),
            1 => {
                let p = if padded { reflect_pad(&mix.channels[0], border) } else { mix.channels[0].clone() };
                vec![p.clone(), p]
            }
            _ => {
                let m = mix.mono();
                let p = if padded { reflect_pad(&m, border) } else { m };
                vec![p.clone(), p]
            }
        }
    };
    let src: [&[f32]; 2] = if owned_src.is_empty() {
        match mix.channels.len() {
            2 => [mix.channels[0].as_slice(), mix.channels[1].as_slice()],
            _ => [mix.channels[0].as_slice(), mix.channels[0].as_slice()],
        }
    } else {
        [owned_src[0].as_slice(), owned_src[1].as_slice()]
    };
    let len = src[0].len();
    let mut ramp = vec![1.0f32; chunk];
    for i in 0..fade {
        let f = i as f32 / (fade - 1).max(1) as f32;
        ramp[i] = f;
        ramp[chunk - 1 - i] = f;
    }
    let mut planner = RealFftPlanner::<f32>::new();
    let fwd = planner.plan_fft_forward(spec.n_fft);
    let inv = planner.plan_fft_inverse(spec.n_fft);
    let window = hann(spec.n_fft);
    let bins = spec.n_fft / 2 + 1;
    let plane = spec.dim_f * spec.dim_t;
    let mut scratch = ChunkScratch::new(spec, chunk, &fwd, &inv);
    let mut w_buf = vec![1.0f32; chunk];
    let mut out: Vec<Vec<f32>> = vec![vec![0.0; len]; 2];
    let mut weight = vec![0.0f32; len];
    let chunks = if len <= chunk { 1 } else { (len - chunk).div_ceil(step) + 1 };
    let mut at = 0;
    let mut k = 0;
    while at < len {
        let part = (len - at).min(chunk);
        for (c, ch) in src.iter().enumerate() {
            scratch.wav_l[..part].copy_from_slice(&ch[at..at + part]);
            if part < chunk {
                if part > chunk / 2 + 1 {
                    for i in 0..(chunk - part) {
                        scratch.wav_l[part + i] = scratch.wav_l[part.saturating_sub(2 + i).min(part - 1)];
                    }
                } else {
                    scratch.wav_l[part..chunk].fill(0.0);
                }
            }
            stft_into(
                &scratch.wav_l,
                spec,
                &window,
                &fwd,
                &mut scratch.stft_out,
                &mut scratch.fft_in,
                &mut scratch.fft_out,
            );
            for t in 0..spec.dim_t {
                for f in 0..spec.dim_f {
                    let z = scratch.stft_out[t * bins + f];
                    scratch.input[(2 * c) * plane + f * spec.dim_t + t] = z.re;
                    scratch.input[(2 * c + 1) * plane + f * spec.dim_t + t] = z.im;
                }
            }
        }
        run(&scratch.input, &mut scratch.output)?;
        if scratch.output.iter().any(|v| !v.is_finite()) {
            return Err(Error::Model("separation gave values that are not numbers".into()));
        }
        if scratch.output.len() != 4 * plane {
            return Err(Error::Model(format!("separation gave {} values", scratch.output.len())));
        }
        w_buf.copy_from_slice(&ramp);
        if at == 0 {
            w_buf[..fade].fill(1.0);
        }
        if at + chunk >= len {
            w_buf[chunk - fade..].fill(1.0);
        }
        for c in 0..2 {
            scratch.istft_s.fill(Complex32::new(0.0, 0.0));
            for t in 0..spec.dim_t {
                // The DC bin is left out of the voice (`zero_dc`).
                for f in 1..spec.dim_f {
                    let re = (2 * c) * plane + f * spec.dim_t + t;
                    let im = re + plane;
                    let (m, q) = (scratch.output[re], scratch.output[im]);
                    scratch.istft_s[t * bins + f] = if masks {
                        let (a, b) = (scratch.input[re], scratch.input[im]);
                        Complex32::new(a * m - b * q, a * q + b * m)
                    } else {
                        Complex32::new(m, q)
                    };
                }
            }
            istft_into(
                &mut scratch.istft_s,
                spec,
                &window,
                &inv,
                chunk,
                &mut scratch.istft_sig,
                &mut scratch.istft_norm,
                &mut scratch.ifft_out,
                &mut scratch.wav_out,
            );
            for i in 0..part {
                out[c][at + i] += scratch.wav_out[i] * w_buf[i];
            }
        }
        for i in 0..part {
            weight[at + i] += w_buf[i];
        }
        k += 1;
        if !progress(k as f32 / chunks as f32) {
            return Err(Error::Stopped);
        }
        if at + chunk >= len {
            break;
        }
        at += step;
    }
    for c in &mut out {
        for (v, w) in c.iter_mut().zip(&weight) {
            *v = if *w > 1e-8 { *v / w } else { 0.0 };
        }
        if padded {
            c.drain(..border);
            c.truncate(n);
        }
    }
    Ok(Audio { rate, channels: out })
}

/// `x` with `pad` samples reflected onto both ends (as `torch`'s reflect
/// padding, never repeating the edge sample).
fn reflect_pad(x: &[f32], pad: usize) -> Vec<f32> {
    let n = x.len() as isize;
    let at = |i: isize| -> f32 {
        let mut i = i;
        if i < 0 {
            i = -i;
        }
        if i >= n {
            i = 2 * (n - 1) - i;
        }
        x[i.clamp(0, n - 1) as usize]
    };
    (-(pad as isize)..n + pad as isize).map(at).collect()
}

/// `x` reflected on at its end up to `len` samples.
#[cfg(test)]
fn reflect_pad_end(x: &[f32], len: usize) -> Vec<f32> {
    let n = x.len();
    let mut out = x.to_vec();
    // Called with less to add than `x` has (over half a chunk long).
    out.extend((0..len.saturating_sub(n)).map(|i| x[n.saturating_sub(2 + i).min(n - 1)]));
    out
}

fn hann(n: usize) -> Vec<f32> {
    (0..n).map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / n as f32).cos()).collect()
}

/// Centred STFT (reflect padding, as `torch.stft(center=True)`): `dim_t`
/// frames of `n_fft / 2 + 1` bins, frame-major, writing into reusable buffers.
fn stft_into(
    wav: &[f32],
    spec: MdxSpec,
    window: &[f32],
    fft: &Arc<dyn realfft::RealToComplex<f32>>,
    out: &mut [Complex32],
    frame: &mut [f32],
    spectrum: &mut [Complex32],
) {
    let half = spec.n_fft / 2;
    let len = wav.len() as isize;
    let at = |i: isize| -> f32 {
        // Reflect without repeating the edge sample.
        let mut i = i;
        if i < 0 {
            i = -i;
        }
        if i >= len {
            i = 2 * (len - 1) - i;
        }
        wav[i.clamp(0, len - 1) as usize]
    };
    let bins = half + 1;
    for t in 0..spec.dim_t {
        let start = (t * spec.hop) as isize - half as isize;
        for (i, x) in frame.iter_mut().enumerate() {
            *x = at(start + i as isize) * window[i];
        }
        let _ = fft.process(frame, spectrum);
        out[t * bins..(t + 1) * bins].copy_from_slice(spectrum);
    }
}

#[cfg(test)]
fn stft(wav: &[f32], spec: MdxSpec, window: &[f32], fft: &Arc<dyn realfft::RealToComplex<f32>>) -> Vec<Complex32> {
    let bins = spec.n_fft / 2 + 1;
    let mut out = vec![Complex32::new(0.0, 0.0); spec.dim_t * bins];
    let mut frame = fft.make_input_vec();
    let mut spectrum = fft.make_output_vec();
    stft_into(wav, spec, window, fft, &mut out, &mut frame, &mut spectrum);
    out
}

/// Overlap-add back to `len` samples (the inverse of [`stft_into`]) using
/// caller-owned scratch buffers.
#[allow(clippy::too_many_arguments)]
fn istft_into(
    s: &mut [Complex32],
    spec: MdxSpec,
    window: &[f32],
    ifft: &Arc<dyn realfft::ComplexToReal<f32>>,
    len: usize,
    sig: &mut [f32],
    norm: &mut [f32],
    frame: &mut [f32],
    out: &mut [f32],
) {
    let bins = spec.n_fft / 2 + 1;
    let half = spec.n_fft / 2;
    let total = len + spec.n_fft;
    sig[..total].fill(0.0);
    norm[..total].fill(0.0);
    let scale = 1.0 / spec.n_fft as f32;
    for t in 0..spec.dim_t {
        let bin = &mut s[t * bins..(t + 1) * bins];
        // A real signal's spectrum has real DC and Nyquist bins.
        bin[0].im = 0.0;
        bin[bins - 1].im = 0.0;
        let _ = ifft.process(bin, frame);
        let at = t * spec.hop;
        for i in 0..spec.n_fft {
            sig[at + i] += frame[i] * scale * window[i];
            norm[at + i] += window[i] * window[i];
        }
    }
    for i in 0..len {
        out[i] = sig[i + half] / norm[i + half].max(1e-8);
    }
}

#[cfg(test)]
fn istft(s: &mut [Complex32], spec: MdxSpec, window: &[f32], ifft: &Arc<dyn realfft::ComplexToReal<f32>>, len: usize) -> Vec<f32> {
    let total = len + spec.n_fft;
    let mut sig = vec![0.0f32; total];
    let mut norm = vec![0.0f32; total];
    let mut frame = ifft.make_output_vec();
    let mut out = vec![0.0f32; len];
    istft_into(s, spec, window, ifft, len, &mut sig, &mut norm, &mut frame, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stft_and_back_is_the_identity() {
        let spec = MdxSpec { n_fft: 64, hop: 16, dim_f: 32, dim_t: 17 };
        let len = spec.hop * (spec.dim_t - 1);
        let wav: Vec<f32> = (0..len).map(|i| (i as f32 * 0.37).sin() + 0.3 * (i as f32 * 0.05).cos()).collect();
        let mut planner = RealFftPlanner::<f32>::new();
        let (fwd, inv) = (planner.plan_fft_forward(64), planner.plan_fft_inverse(64));
        let w = hann(64);
        let mut s = stft(&wav, spec, &w, &fwd);
        let back = istft(&mut s, spec, &w, &inv, len);
        let err = wav.iter().zip(&back).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
        assert!(err < 1e-4, "{err}");
    }

    /// A mask that keeps everything gives the mix back, chunk seams and
    /// both ends included, whatever the step.
    #[test]
    fn a_whole_mask_gives_the_mix_back() {
        let n = ROFORMER_CHUNK * 2 + 12_345;
        let wav: Vec<f32> = (0..n).map(|i| (i as f32 * 0.31).sin() * 0.4 + (i as f32 * 0.21).sin() * 0.2).collect();
        let plane = ROFORMER.dim_f * ROFORMER.dim_t;
        for step in [ROFORMER_CHUNK / 2, ROFORMER_CHUNK] {
            let mix = Audio { rate: RATE, channels: vec![wav.clone(), wav.iter().map(|v| -v).collect()] };
            let mut calls = 0;
            let mut run = |x: &[f32], out: &mut Vec<f32>| {
                assert_eq!(x.len(), 4 * plane);
                calls += 1;
                out.clear();
                out.extend(std::iter::repeat_n(1.0f32, plane));
                out.extend(std::iter::repeat_n(0.0f32, plane));
                out.extend(std::iter::repeat_n(1.0f32, plane));
                out.extend(std::iter::repeat_n(0.0f32, plane));
                Ok(())
            };
            let out = roformer_with(&mut run, mix, step, true, &mut |_| true).unwrap();
            assert_eq!(out.channels[0].len(), n);
            let err = out.channels[0].iter().zip(&wav).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
            // The DC bin left out costs a little where a frame does not hold whole cycles.
            assert!(err < 5e-3, "step {step}: {err}");
            assert!((out.channels[1][1000] + wav[1000]).abs() < 5e-3);
            assert!(calls >= n / step, "step {step}: {calls} chunks");
        }
    }

    #[test]
    fn reflecting_never_repeats_the_edge() {
        assert_eq!(reflect_pad(&[1.0, 2.0, 3.0, 4.0], 2), [3.0, 2.0, 1.0, 2.0, 3.0, 4.0, 3.0, 2.0]);
        assert_eq!(reflect_pad_end(&[1.0, 2.0, 3.0, 4.0], 6), [1.0, 2.0, 3.0, 4.0, 3.0, 2.0]);
    }

    #[test]
    fn spectrum_mode_moves_input_without_cloning_and_preserves_signal() {
        let n = ROFORMER_CHUNK + 4_096;
        let wav: Vec<f32> = (0..n).map(|i| (i as f32 * 0.27).sin() * 0.35).collect();
        let mix = Audio { rate: RATE, channels: vec![wav.clone(), wav.clone()] };
        // Identity spectrum pass (`masks = false`): copies `x` directly.
        let out = roformer_with_ref(
            &mut |x, out| {
                out.clear();
                out.extend_from_slice(x);
                Ok(())
            },
            &mix,
            ROFORMER_CHUNK,
            false,
            &mut |_| true,
        )
        .unwrap();
        assert_eq!(out.channels[0].len(), n);
        let err = out.channels[0].iter().zip(&wav).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
        assert!(err < 5e-3, "spectrum identity error: {err}");
    }

    #[test]
    fn chunk_scheduler_starts_mid_track_wraps_and_preempts_dynamically() {
        // Mid-track start in chunk 2 of 4 -> visits 2, 3, 0, 1.
        let mut sched = ChunkScheduler::new(4, 2 * 100 + 37, 100);
        let order: Vec<usize> = std::iter::from_fn(|| sched.next(None)).collect();
        assert_eq!(order, [2, 3, 0, 1]);

        // Dynamic seek preemption: start at chunk 2 of 6, then jump to 5,
        // continue forward (0, 1), ignore already-done (5) and out-of-range (99),
        // then finish remaining (3, 4).
        let mut sched = ChunkScheduler::new(6, 200, 100);
        let prios = [None, Some(5), None, Some(5), Some(99), None, None];
        let mut visited = Vec::new();
        for p in prios {
            if let Some(idx) = sched.next(p) {
                visited.push(idx);
            }
        }
        assert_eq!(visited, [2, 5, 0, 1, 3, 4]);

        // Start past end clamps cleanly to last chunk; empty schedule yields None.
        let mut clamped = ChunkScheduler::new(3, usize::MAX, 100);
        assert_eq!(clamped.next(None), Some(2));
        let mut empty = ChunkScheduler::new(0, 50, 100);
        assert_eq!(empty.next(Some(0)), None);
    }

    #[test]
    fn vocals_streaming_mid_track_order_preemption_continuity_and_cancel() {
        assert_eq!(KIM_VOCAL_2_STEP, 253_440);
        let spec = MdxSpec { n_fft: 64, hop: 16, dim_f: 33, dim_t: 12 };
        let step = spec.chunk_step();
        assert_eq!(step, 112);

        let n = step * 3 + 50; // 4 chunks: 112, 112, 112, 50
        let left: Vec<f32> = (0..n).map(|i| (i as f32 * 0.19).sin() * 0.5).collect();
        let right: Vec<f32> = (0..n).map(|i| (i as f32 * 0.11).cos() * 0.4).collect();
        let mix = Audio { rate: RATE, channels: vec![left.clone(), right.clone()] };

        // 1. Mid-track start inside chunk 2 -> visits 2, 3, 0, 1.
        let mut seen = Vec::new();
        let mut run = |x: &[f32], out: &mut Vec<f32>| {
            out.clear();
            out.extend(x.iter().map(|&v| v * 0.4));
            Ok(())
        };
        let (inst, voc) = vocals_streaming_with(
            &mut run,
            spec,
            &mix,
            step * 2 + 15,
            &mut || None,
            &mut |idx, start, il, ir, vl, vr| {
                assert_eq!(il.len(), ir.len());
                assert_eq!(il.len(), vl.len());
                assert_eq!(il.len(), vr.len());
                for j in 0..il.len() {
                    let expected_il = (left[start + j] - vl[j]).clamp(-1.0, 1.0);
                    let expected_ir = (right[start + j] - vr[j]).clamp(-1.0, 1.0);
                    assert!((il[j] - expected_il).abs() < 1e-6);
                    assert!((ir[j] - expected_ir).abs() < 1e-6);
                }
                seen.push((idx, start, il.len()));
            },
            &mut |_| true,
        )
        .unwrap();

        assert_eq!(seen, [(2, step * 2, step), (3, step * 3, 50), (0, 0, step), (1, step, step)]);
        assert_eq!(voc.frames(), n);
        assert_eq!(inst.frames(), n);
        let voc_err_l = voc.channels[0].iter().zip(&left).map(|(v, m)| (v - 0.4 * m).abs()).fold(0.0f32, f32::max);
        let inst_err_r = inst.channels[1].iter().zip(&right).map(|(v, m)| (v - 0.6 * m).abs()).fold(0.0f32, f32::max);
        assert!(voc_err_l < 1e-3, "voc_err_l={voc_err_l}");
        assert!(inst_err_r < 1e-3, "inst_err_r={inst_err_r}");

        // 2. Dynamic priority preemption produces bit-for-bit identical stems.
        let mut prio_calls = 0usize;
        let mut preempted_order = Vec::new();
        let (inst_p, voc_p) = vocals_streaming_with(
            &mut run,
            spec,
            &mix,
            step * 2,
            &mut || {
                prio_calls += 1;
                if prio_calls == 2 { Some(0) } else { None }
            },
            &mut |idx, _, _, _, _, _| preempted_order.push(idx),
            &mut |_| true,
        )
        .unwrap();
        assert_eq!(preempted_order, [2, 0, 1, 3]);
        assert_eq!(voc_p.channels, voc.channels);
        assert_eq!(inst_p.channels, inst.channels);

        // 3. Cancellation after first chunk stops immediately.
        let mut cancel_chunks = 0usize;
        let err = vocals_streaming_with(
            &mut run,
            spec,
            &mix,
            step,
            &mut || None,
            &mut |_, _, _, _, _, _| cancel_chunks += 1,
            &mut |_| false,
        )
        .unwrap_err();
        assert!(matches!(err, Error::Stopped));
        assert_eq!(cancel_chunks, 1);

        // 4. Exact multiple of `step` emits exactly `n / step` chunks (no empty tail chunk).
        let exact_mix = Audio {
            rate: RATE,
            channels: vec![left[..step * 2].to_vec(), right[..step * 2].to_vec()],
        };
        let mut exact_ids = Vec::new();
        let (ei, ev) = vocals_streaming_with(
            &mut run,
            spec,
            &exact_mix,
            0,
            &mut || None,
            &mut |idx, start, il, _, _, _| exact_ids.push((idx, start, il.len())),
            &mut |_| true,
        )
        .unwrap();
        assert_eq!(exact_ids, [(0, 0, step), (1, step, step)]);
        assert_eq!((ei.frames(), ev.frames()), (step * 2, step * 2));
    }

    #[test]
    fn roformer_streaming_mid_track_order_preemption_continuity_and_cancel() {
        assert_eq!(ROFORMER_HALO, 22_050);
        assert_eq!(ROFORMER_STREAM_STEP, 308_700);
        let n = ROFORMER_STREAM_STEP * 3 + 12_345; // 4 chunks
        let wav: Vec<f32> = (0..n)
            .map(|i| (i as f32 * 0.29).sin() * 0.4 + (i as f32 * 0.17).cos() * 0.2)
            .collect();
        let mix = Audio {
            rate: RATE,
            channels: vec![wav.clone(), wav.iter().map(|v| -v).collect()],
        };

        // Direct-spectrum pass (`masks = false`): vocals = 0.5 * mix.
        let mut half_spec = |x: &[f32], out: &mut Vec<f32>| {
            out.clear();
            out.extend(x.iter().map(|&v| v * 0.5));
            Ok(())
        };

        // Mid-track start in chunk 2 -> visits 2, 3, 0, 1.
        let mut seen = Vec::new();
        let (inst, voc) = roformer_streaming_with(
            &mut half_spec,
            &mix,
            false,
            ROFORMER_STREAM_STEP * 2 + 5_000,
            &mut || None,
            &mut |idx, start, il, ir, vl, vr| {
                assert_eq!(il.len(), ir.len());
                assert_eq!(il.len(), vl.len());
                assert_eq!(il.len(), vr.len());
                seen.push((idx, start, il.len()));
            },
            &mut |_| true,
        )
        .unwrap();

        assert_eq!(
            seen,
            [
                (2, ROFORMER_STREAM_STEP * 2, ROFORMER_STREAM_STEP),
                (3, ROFORMER_STREAM_STEP * 3, 12_345),
                (0, 0, ROFORMER_STREAM_STEP),
                (1, ROFORMER_STREAM_STEP, ROFORMER_STREAM_STEP),
            ]
        );
        assert_eq!((inst.frames(), voc.frames()), (n, n));

        // Stateless symmetric halo: running chunks sequentially from 0 produces
        // bit-for-bit identical output to mid-track out-of-order execution.
        let (inst_seq, voc_seq) = roformer_streaming_with(
            &mut half_spec,
            &mix,
            false,
            0,
            &mut || None,
            &mut |_, _, _, _, _, _| {},
            &mut |_| true,
        )
        .unwrap();
        assert_eq!(voc.channels, voc_seq.channels);
        assert_eq!(inst.channels, inst_seq.channels);

        // Verify clean waveform continuity across the entire track AND right
        // across every chunk seam.
        let voc_err = voc.channels[0]
            .iter()
            .zip(&wav)
            .map(|(v, m)| (v - 0.5 * m).abs())
            .fold(0.0f32, f32::max);
        let inst_err = inst.channels[0]
            .iter()
            .zip(&wav)
            .map(|(v, m)| (v - 0.5 * m).abs())
            .fold(0.0f32, f32::max);
        assert!(voc_err < 5e-3, "roformer streaming voc err: {voc_err}");
        assert!(inst_err < 5e-3, "roformer streaming inst err: {inst_err}");
        for seam in [ROFORMER_STREAM_STEP, ROFORMER_STREAM_STEP * 2, ROFORMER_STREAM_STEP * 3] {
            let seam_err = voc.channels[0][seam - 256..seam + 256]
                .iter()
                .zip(&wav[seam - 256..seam + 256])
                .map(|(v, m)| (v - 0.5 * m).abs())
                .fold(0.0f32, f32::max);
            assert!(seam_err < 2e-3, "seam discontinuity at {seam}: {seam_err}");
        }

        // Zero-duplication stereo mode (`emit_inst = false`) skips allocating
        // instrumental chunks while emitting identical vocal samples.
        let stereo_mix = StereoAudio::from_audio(mix.clone());
        let mut voc_only_chunks = 0usize;
        roformer_streaming_stereo_with(
            &mut half_spec,
            &stereo_mix,
            false,
            false,
            ROFORMER_STREAM_STEP,
            &mut || None,
            &mut |_, start, inst_opt, vl, _| {
                assert!(inst_opt.is_none());
                assert_eq!(&vl[..], &voc.channels[0][start..start + vl.len()]);
                voc_only_chunks += 1;
            },
            &mut |_| true,
        )
        .unwrap();
        assert_eq!(voc_only_chunks, 4);

        // Preemption + instant cancellation after 2nd chunk: starts at 2, jumps to 0, stops.
        let mut prio_polls = 0usize;
        let mut progress_calls = 0usize;
        let mut order = Vec::new();
        let err = roformer_streaming_with(
            &mut half_spec,
            &mix,
            false,
            ROFORMER_STREAM_STEP * 2,
            &mut || {
                prio_polls += 1;
                if prio_polls == 2 { Some(0) } else { None }
            },
            &mut |idx, _, _, _, _, _| order.push(idx),
            &mut |_| {
                progress_calls += 1;
                progress_calls < 2
            },
        )
        .unwrap_err();
        assert!(matches!(err, Error::Stopped));
        assert_eq!(order, [2, 0]);
    }
}
