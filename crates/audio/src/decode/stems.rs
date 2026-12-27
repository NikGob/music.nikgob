//! Synchronized dual-stem frame source (`inst` + `vocals`).
//!
//! Reads an instrumental stem and a vocal stem in exact sample lockstep:
//! * Both stems must share sample rate and channel count (48 kHz stereo Opus
//!   from the karaoke stem cache, or any matching pair of local audio files).
//! * Independent staging buffers absorb differing container/packet sizes so
//!   every [`StemPair::read_pair`] appends the exact same number of frames to
//!   both outputs.
//! * If one stem ends a few frames earlier than the other (e.g. minor framing
//!   difference at EOF), the shorter stem is zero-padded with silence until
//!   both stems reach EOF.

use std::path::Path;

use super::{FrameSource, ReadStatus, open_file};
use crate::types::DecodeError;

pub(crate) struct StemPair {
    inst: Box<dyn FrameSource>,
    vocals: Box<dyn FrameSource>,
    rate: u32,
    channels: usize,
    total: Option<u64>,
    inst_buf: Vec<f32>,
    inst_pos: usize,
    voc_buf: Vec<f32>,
    voc_pos: usize,
    inst_eof: bool,
    voc_eof: bool,
}

impl StemPair {
    /// Opens two stem audio files (`inst` and `vocals`) for lockstep playback.
    pub(crate) fn open(inst_path: &Path, vocals_path: &Path) -> Result<Self, DecodeError> {
        let inst = open_file(inst_path)?;
        let vocals = open_file(vocals_path)?;
        Self::from_sources(Box::new(inst), Box::new(vocals))
    }

    /// Combines two already-opened [`FrameSource`]s into a lockstep stem pair.
    pub(crate) fn from_sources(
        inst: Box<dyn FrameSource>,
        vocals: Box<dyn FrameSource>,
    ) -> Result<Self, DecodeError> {
        let rate = inst.sample_rate();
        let voc_rate = vocals.sample_rate();
        if rate == 0 || voc_rate == 0 {
            return Err(DecodeError::Unsupported(
                "stem source with zero sample rate".into(),
            ));
        }
        if rate != voc_rate {
            return Err(DecodeError::Unsupported(format!(
                "stem sample rate mismatch: {rate} Hz vs {voc_rate} Hz"
            )));
        }
        let channels = inst.channels();
        let voc_channels = vocals.channels();
        if channels == 0 || voc_channels == 0 {
            return Err(DecodeError::Unsupported(
                "stem source with zero channels".into(),
            ));
        }
        if channels != voc_channels {
            return Err(DecodeError::Unsupported(format!(
                "stem channel mismatch: {channels} vs {voc_channels}"
            )));
        }
        let total = match (inst.total_frames(), vocals.total_frames()) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        Ok(Self {
            inst,
            vocals,
            rate,
            channels,
            total,
            inst_buf: Vec::new(),
            inst_pos: 0,
            voc_buf: Vec::new(),
            voc_pos: 0,
            inst_eof: false,
            voc_eof: false,
        })
    }

    pub(crate) fn sample_rate(&self) -> u32 {
        self.rate
    }

    pub(crate) fn channels(&self) -> usize {
        self.channels
    }

    pub(crate) fn total_frames(&self) -> Option<u64> {
        self.total
    }

    /// Reads the next synchronized chunk of frames, appending the exact same
    /// number of interleaved frames to `inst_out` and `voc_out`.
    pub(crate) fn read_pair(
        &mut self,
        inst_out: &mut Vec<f32>,
        voc_out: &mut Vec<f32>,
    ) -> Result<ReadStatus, DecodeError> {
        if !fill_lane(
            &mut *self.inst,
            &mut self.inst_buf,
            &mut self.inst_pos,
            &mut self.inst_eof,
        )? {
            return Ok(ReadStatus::Pending);
        }
        if !fill_lane(
            &mut *self.vocals,
            &mut self.voc_buf,
            &mut self.voc_pos,
            &mut self.voc_eof,
        )? {
            return Ok(ReadStatus::Pending);
        }

        let ch = self.channels;
        let inst_avail = (self.inst_buf.len() - self.inst_pos) / ch;
        let voc_avail = (self.voc_buf.len() - self.voc_pos) / ch;
        match (inst_avail, voc_avail) {
            (0, 0) => Ok(ReadStatus::Eof),
            (a, 0) => {
                // Vocals ended earlier: pad with silence to keep alignment.
                let samples = a * ch;
                inst_out.extend_from_slice(&self.inst_buf[self.inst_pos..self.inst_pos + samples]);
                voc_out.extend(std::iter::repeat_n(0.0f32, samples));
                self.inst_pos += samples;
                compact(&mut self.inst_buf, &mut self.inst_pos);
                Ok(ReadStatus::Data)
            }
            (0, b) => {
                // Instrumental ended earlier: pad with silence to keep alignment.
                let samples = b * ch;
                inst_out.extend(std::iter::repeat_n(0.0f32, samples));
                voc_out.extend_from_slice(&self.voc_buf[self.voc_pos..self.voc_pos + samples]);
                self.voc_pos += samples;
                compact(&mut self.voc_buf, &mut self.voc_pos);
                Ok(ReadStatus::Data)
            }
            (a, b) => {
                let samples = a.min(b) * ch;
                inst_out.extend_from_slice(&self.inst_buf[self.inst_pos..self.inst_pos + samples]);
                voc_out.extend_from_slice(&self.voc_buf[self.voc_pos..self.voc_pos + samples]);
                self.inst_pos += samples;
                self.voc_pos += samples;
                compact(&mut self.inst_buf, &mut self.inst_pos);
                compact(&mut self.voc_buf, &mut self.voc_pos);
                Ok(ReadStatus::Data)
            }
        }
    }

    /// Seeks both stems to `frame` on the playable timeline and drops any
    /// staged frames.
    pub(crate) fn seek(&mut self, frame: u64) -> Result<(), DecodeError> {
        self.inst.seek(frame)?;
        self.vocals.seek(frame)?;
        self.inst_buf.clear();
        self.inst_pos = 0;
        self.voc_buf.clear();
        self.voc_pos = 0;
        self.inst_eof = false;
        self.voc_eof = false;
        Ok(())
    }
}

fn fill_lane(
    src: &mut dyn FrameSource,
    buf: &mut Vec<f32>,
    pos: &mut usize,
    eof: &mut bool,
) -> Result<bool, DecodeError> {
    while *pos == buf.len() && !*eof {
        buf.clear();
        *pos = 0;
        let before = buf.len();
        match src.read(buf)? {
            ReadStatus::Data => {
                for s in &mut buf[before..] {
                    if !s.is_finite() {
                        *s = 0.0;
                    }
                }
                if buf.len() == before {
                    return Ok(false);
                }
            }
            ReadStatus::Pending => return Ok(false),
            ReadStatus::Eof => *eof = true,
        }
    }
    Ok(true)
}

fn compact(buf: &mut Vec<f32>, pos: &mut usize) {
    if *pos == buf.len() {
        buf.clear();
        *pos = 0;
    } else if *pos >= buf.len() / 2 {
        buf.drain(..*pos);
        *pos = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MemSource {
        rate: u32,
        channels: usize,
        chunk_frames: usize,
        samples: Vec<f32>,
        frame_pos: usize,
    }

    impl MemSource {
        fn new(rate: u32, channels: usize, chunk_frames: usize, samples: Vec<f32>) -> Self {
            Self {
                rate,
                channels,
                chunk_frames,
                samples,
                frame_pos: 0,
            }
        }

        fn total(&self) -> usize {
            self.samples.len() / self.channels
        }
    }

    impl FrameSource for MemSource {
        fn sample_rate(&self) -> u32 {
            self.rate
        }

        fn channels(&self) -> usize {
            self.channels
        }

        fn total_frames(&self) -> Option<u64> {
            Some(self.total() as u64)
        }

        fn read(&mut self, out: &mut Vec<f32>) -> Result<ReadStatus, DecodeError> {
            let total = self.total();
            if self.frame_pos >= total {
                return Ok(ReadStatus::Eof);
            }
            let n = (total - self.frame_pos).min(self.chunk_frames);
            let start = self.frame_pos * self.channels;
            let end = (self.frame_pos + n) * self.channels;
            out.extend_from_slice(&self.samples[start..end]);
            self.frame_pos += n;
            Ok(ReadStatus::Data)
        }

        fn seek(&mut self, frame: u64) -> Result<(), DecodeError> {
            self.frame_pos = usize::try_from(frame).unwrap_or(usize::MAX).min(self.total());
            Ok(())
        }
    }

    fn drain_pair(pair: &mut StemPair) -> (Vec<f32>, Vec<f32>) {
        let mut inst = Vec::new();
        let mut voc = Vec::new();
        for _ in 0..10_000 {
            match pair.read_pair(&mut inst, &mut voc).unwrap() {
                ReadStatus::Data => {
                    assert_eq!(inst.len(), voc.len(), "lockstep length mismatch");
                }
                ReadStatus::Pending => panic!("unexpected pending"),
                ReadStatus::Eof => return (inst, voc),
            }
        }
        panic!("stem pair did not reach EOF");
    }

    #[test]
    fn mismatched_chunk_sizes_stay_in_exact_lockstep() {
        let frames = 1000;
        let inst_data: Vec<f32> = (0..frames)
            .flat_map(|i| [i as f32 * 0.001, -(i as f32) * 0.001])
            .collect();
        let voc_data: Vec<f32> = (0..frames)
            .flat_map(|i| [0.5 + i as f32 * 0.0001, -0.5 - i as f32 * 0.0001])
            .collect();
        let mut pair = StemPair::from_sources(
            Box::new(MemSource::new(48_000, 2, 37, inst_data.clone())),
            Box::new(MemSource::new(48_000, 2, 113, voc_data.clone())),
        )
        .unwrap();
        assert_eq!(pair.sample_rate(), 48_000);
        assert_eq!(pair.channels(), 2);
        assert_eq!(pair.total_frames(), Some(frames as u64));

        let (got_inst, got_voc) = drain_pair(&mut pair);
        assert_eq!(got_inst, inst_data);
        assert_eq!(got_voc, voc_data);
    }

    #[test]
    fn shorter_stem_is_zero_padded_at_eof_in_either_direction() {
        // Vocals 2 frames shorter than instrumental.
        let inst_data: Vec<f32> = (0..100).flat_map(|i| [i as f32, -(i as f32)]).collect();
        let voc_data: Vec<f32> = (0..98).flat_map(|i| [1.0 + i as f32, 2.0]).collect();
        let mut pair = StemPair::from_sources(
            Box::new(MemSource::new(48_000, 2, 31, inst_data.clone())),
            Box::new(MemSource::new(48_000, 2, 29, voc_data.clone())),
        )
        .unwrap();
        assert_eq!(pair.total_frames(), Some(100));
        let (got_inst, got_voc) = drain_pair(&mut pair);
        assert_eq!(got_inst, inst_data);
        assert_eq!(got_voc.len(), inst_data.len());
        assert_eq!(&got_voc[..98 * 2], &voc_data[..]);
        assert_eq!(&got_voc[98 * 2..], &[0.0, 0.0, 0.0, 0.0]);

        // Instrumental 1 frame shorter than vocals.
        let inst_short: Vec<f32> = (0..99).flat_map(|i| [i as f32, 0.5]).collect();
        let voc_long: Vec<f32> = (0..100).flat_map(|i| [1.0, i as f32]).collect();
        let mut pair = StemPair::from_sources(
            Box::new(MemSource::new(48_000, 2, 17, inst_short.clone())),
            Box::new(MemSource::new(48_000, 2, 41, voc_long.clone())),
        )
        .unwrap();
        assert_eq!(pair.total_frames(), Some(100));
        let (got_inst, got_voc) = drain_pair(&mut pair);
        assert_eq!(got_voc, voc_long);
        assert_eq!(&got_inst[..99 * 2], &inst_short[..]);
        assert_eq!(&got_inst[99 * 2..], &[0.0, 0.0]);
    }

    #[test]
    fn seek_resets_staging_buffers_and_handles_past_shorter_stem_end() {
        let inst_data: Vec<f32> = (0..200).flat_map(|i| [i as f32, 0.25]).collect();
        let voc_data: Vec<f32> = (0..198).flat_map(|i| [-(i as f32), -0.25]).collect();
        let mut pair = StemPair::from_sources(
            Box::new(MemSource::new(48_000, 2, 23, inst_data.clone())),
            Box::new(MemSource::new(48_000, 2, 59, voc_data.clone())),
        )
        .unwrap();
        let (mut a, mut b) = (Vec::new(), Vec::new());
        assert_eq!(pair.read_pair(&mut a, &mut b).unwrap(), ReadStatus::Data);

        // Seek into the middle: both stems land on frame 120.
        pair.seek(120).unwrap();
        let (got_inst, got_voc) = drain_pair(&mut pair);
        assert_eq!(got_inst, &inst_data[120 * 2..]);
        assert_eq!(&got_voc[..78 * 2], &voc_data[120 * 2..]);
        assert_eq!(&got_voc[78 * 2..], &[0.0, 0.0, 0.0, 0.0]);

        // Seek to frame 199 (past vocals' EOF, inside inst's last frame).
        pair.seek(199).unwrap();
        let (got_inst, got_voc) = drain_pair(&mut pair);
        assert_eq!(got_inst, &inst_data[199 * 2..]);
        assert_eq!(got_voc, vec![0.0, 0.0]);
    }

    #[test]
    fn rejects_mismatched_rates_or_channels_and_sanitizes_non_finite() {
        let bad_rate = StemPair::from_sources(
            Box::new(MemSource::new(44_100, 2, 16, vec![0.0; 32])),
            Box::new(MemSource::new(48_000, 2, 16, vec![0.0; 32])),
        );
        assert!(matches!(bad_rate, Err(DecodeError::Unsupported(_))));

        let bad_ch = StemPair::from_sources(
            Box::new(MemSource::new(48_000, 1, 16, vec![0.0; 16])),
            Box::new(MemSource::new(48_000, 2, 16, vec![0.0; 32])),
        );
        assert!(matches!(bad_ch, Err(DecodeError::Unsupported(_))));

        let mut pair = StemPair::from_sources(
            Box::new(MemSource::new(
                48_000,
                2,
                16,
                vec![0.25, f32::NAN, f32::INFINITY, -0.5],
            )),
            Box::new(MemSource::new(
                48_000,
                2,
                16,
                vec![f32::NEG_INFINITY, 0.5, 0.75, f32::NAN],
            )),
        )
        .unwrap();
        let (got_inst, got_voc) = drain_pair(&mut pair);
        assert_eq!(got_inst, [0.25, 0.0, 0.0, -0.5]);
        assert_eq!(got_voc, [0.0, 0.5, 0.75, 0.0]);
    }

    fn write_opus_file(path: &Path, samples: &[f32]) {
        use ogg::writing::{PacketWriteEndInfo, PacketWriter};
        use ropus::{Application, Bitrate, Channels, Encoder};

        const FRAME: usize = 960;
        let mut enc = Encoder::builder(48_000, Channels::Stereo, Application::Audio)
            .bitrate(Bitrate::try_bits(160_000).unwrap())
            .build()
            .unwrap();
        let pre_skip = enc.lookahead();
        let total = samples.len() / 2;

        let mut file = std::fs::File::create(path).unwrap();
        let mut w = PacketWriter::new(&mut file);
        let serial = 0x57E0_1234;
        let mut head = b"OpusHead".to_vec();
        head.push(1);
        head.push(2);
        head.extend_from_slice(&(pre_skip as u16).to_le_bytes());
        head.extend_from_slice(&48_000u32.to_le_bytes());
        head.extend_from_slice(&0i16.to_le_bytes());
        head.push(0);
        w.write_packet(head, serial, PacketWriteEndInfo::EndPage, 0)
            .unwrap();
        let mut tags = b"OpusTags".to_vec();
        let vendor = b"nikgob-stems-test";
        tags.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
        tags.extend_from_slice(vendor);
        tags.extend_from_slice(&0u32.to_le_bytes());
        w.write_packet(tags, serial, PacketWriteEndInfo::EndPage, 0)
            .unwrap();

        let blocks = total.div_ceil(FRAME);
        let total_blocks = blocks + usize::from(blocks * FRAME < total + pre_skip as usize);
        let mut packet = vec![0u8; 4000];
        for b in 0..total_blocks {
            let mut pcm = vec![0.0f32; FRAME * 2];
            let from = b * FRAME;
            if from < total {
                let to = (from + FRAME).min(total);
                pcm[..(to - from) * 2].copy_from_slice(&samples[from * 2..to * 2]);
            }
            let n = enc.encode_float(&pcm, &mut packet).unwrap();
            let last = b + 1 == total_blocks;
            let granule = ((b + 1) * FRAME).min(total + pre_skip as usize) as u64;
            let info = if last {
                PacketWriteEndInfo::EndStream
            } else if b % 25 == 24 {
                PacketWriteEndInfo::EndPage
            } else {
                PacketWriteEndInfo::NormalPacket
            };
            w.write_packet(packet[..n].to_vec(), serial, info, granule)
                .unwrap();
        }
    }

    #[test]
    fn opus_stem_pair_decodes_and_seeks_in_lockstep() {
        let dir = tempfile::tempdir().unwrap();
        let inst_path = dir.path().join("inst.opus");
        let voc_path = dir.path().join("vocals.opus");

        let frames = 48_000; // 1.0 s at 48 kHz
        let tone = |freq: f64, len: usize| -> Vec<f32> {
            (0..len)
                .flat_map(|i| {
                    let s =
                        (0.35 * (std::f64::consts::TAU * freq * i as f64 / 48_000.0).sin()) as f32;
                    [s, s]
                })
                .collect()
        };
        // Make vocals 2 frames shorter to also verify Opus end-trim alignment.
        write_opus_file(&inst_path, &tone(220.0, frames));
        write_opus_file(&voc_path, &tone(880.0, frames - 2));

        let mut pair = StemPair::open(&inst_path, &voc_path).unwrap();
        assert_eq!(pair.sample_rate(), 48_000);
        assert_eq!(pair.channels(), 2);
        assert_eq!(pair.total_frames(), Some(frames as u64));

        let (full_inst, full_voc) = drain_pair(&mut pair);
        assert_eq!(full_inst.len(), frames * 2);
        assert_eq!(full_voc.len(), frames * 2);
        // The last 2 vocal frames were zero-padded.
        assert_eq!(&full_voc[(frames - 2) * 2..], &[0.0; 4]);

        // Seeking mid-track (0.5 s) lands on the exact frame and converges to
        // linear decoding (matching `tests/it/engine.rs`: allow Opus's cold-reset
        // predictor to finish settling after the 80 ms pre-roll, then verify
        // zero-sample lag over the converged 166 ms tail).
        let seek_frame = 24_000usize;
        pair.seek(seek_frame as u64).unwrap();
        let (seek_inst, seek_voc) = drain_pair(&mut pair);
        let tail_frames = frames - seek_frame;
        assert_eq!(seek_inst.len(), tail_frames * 2);
        assert_eq!(seek_voc.len(), tail_frames * 2);
        assert_eq!(&seek_voc[(tail_frames - 2) * 2..], &[0.0; 4]);

        let settle = 16_000usize * 2;
        let end = (tail_frames - 2) * 2;
        let max_diff = |a: &[f32], b: &[f32]| -> f32 {
            a.iter()
                .zip(b)
                .map(|(x, y)| (x - y).abs())
                .fold(0.0f32, f32::max)
        };
        let ref_inst = &full_inst[seek_frame * 2..];
        let ref_voc = &full_voc[seek_frame * 2..];
        let max_inst_err = max_diff(&seek_inst[settle..end], &ref_inst[settle..end]);
        let max_voc_err = max_diff(&seek_voc[settle..end], &ref_voc[settle..end]);
        assert!(max_inst_err < 2e-3, "inst seek drift: {max_inst_err}");
        assert!(max_voc_err < 2e-3, "vocals seek drift: {max_voc_err}");
        assert!(
            max_diff(&seek_inst[..settle], &ref_inst[..settle]) < 0.06,
            "excessive initial inst convergence error"
        );
        assert!(
            max_diff(&seek_voc[..settle], &ref_voc[..settle]) < 0.06,
            "excessive initial vocals convergence error"
        );
    }
}
