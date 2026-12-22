//! A song's audio for the models: decoded with the importer's decoder,
//! downmixed and resampled incrementally per packet (rubato's FFT resampler),
//! rejecting files longer than [`MAX_SECONDS`] or exceeding [`MAX_DECODE_BYTES`].

use std::ops::ControlFlow;
use std::path::Path;

use nikgob_import::decode::PcmSpec;
use rubato::audioadapter_buffers::direct::{SequentialSliceOfSlices, SequentialSliceOfVecs};
use rubato::{Fft, FixedSync, Indexing, Resampler};

use crate::Error;

/// Longer files (mixes, disc images) are not aligned.
pub const MAX_SECONDS: u32 = 20 * 60;
/// Hard ceiling on decoded planar `f32` output bytes kept in memory.
pub const MAX_DECODE_BYTES: usize = 512 * 1024 * 1024;
/// Default sample-rate ceiling for [`decode`] when no target rate is given.
const DEFAULT_MAX_RATE: u32 = 48_000;
const CHUNK: usize = 4096;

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
}
