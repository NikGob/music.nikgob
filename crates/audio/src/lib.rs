//! The audio engine of music.nikgob: decoding, gapless playback, crossfade,
//! volume/normalization, visualizer tap, on top of `fastframe-audio`'s cpal
//! output.
//!
//! # Decoding and the Opus decision
//!
//! Everything except Opus is decoded by **Symphonia 0.6** (FLAC, MP3, AAC/M4A,
//! Vorbis, WAV/PCM, ALAC, AIFF, MKV). Symphonia has an Ogg *demuxer* that
//! understands Opus (granule positions, end trimming, seeking) but no Opus
//! *decoder*. For the decoder I evaluated:
//!
//! * `symphonia-adapter-libopus` / `opusic-sys` / `audiopus_sys` /
//!   `opus-static-sys`: all drive libopus through **CMake**, which is not
//!   installed here (and the project wants no system tools), so they do not
//!   build.
//! * `opus-decoder` 0.1: pure Rust but a brand-new decode-only crate.
//! * **`ropus` 0.12 (chosen)**: a pure-Rust port of libopus that is
//!   bit-exact against the C reference (fixed-point build), `decode_float`
//!   and an *encoder* included, builds with plain `rustc`. Decoding a
//!   libopus-encoded Ogg file differs from ffmpeg/libopus' float output by
//!   about -86 dBFS RMS (max 7 LSB of 16 bit), i.e. 16-bit precision, which
//!   is the nominal precision of Opus anyway. It decodes ~200x real time.
//!   The encoder also lets the test-suite generate Opus fixtures in-process.
//!
//! Opus details handled here: pre-skip (from `OpusHead`; Symphonia reports
//! packet times on the granule timeline *including* pre-skip, so the source
//! subtracts it), end trimming (Symphonia derives `trim_end` from the last
//! page's granule position; the Opus wrapper applies it), the `OpusHead`
//! output gain, and seeking by granule with an 80 ms pre-roll (decoding
//! restarts 80 ms before the target with a fresh decoder, the extra audio is
//! discarded, so the target sample is bit-identical to linear decoding).
//! Multichannel (mapping family > 0) Opus is not supported.
//!
//! Opus in WebM/Matroska (YouTube) is demuxed by Symphonia and decoded by
//! the same `ropus` path; see `decode::symphonia_src` for its timeline and
//! seeking details.
//!
//! # Streams
//!
//! [`ItemSource::Stream`] plays encoded bytes from a [`ByteSource`] (a
//! streaming service's download) exactly like a file. Its opener runs on a
//! short-lived opener thread, so slow network setup never blocks the
//! decoder: a `play` of a stream silences the output until it is open, a
//! `set_next` of one opens in the background and the current item waits at
//! its end if the stream is still not open.
//!
//! # Threads
//!
//! * **Audio callback** ([`render`]): lock-free, allocation-free. Drains an
//!   `rtrb` SPSC ring of interleaved `f32` at the device rate/channel count
//!   and applies the smoothed volume, a soft limiter, de-click ramps and the
//!   visualizer tap. Where things happen in the stream (item boundaries,
//!   flushes) travels on a second SPSC queue of marks and is applied at the
//!   exact sample, so `TrackChanged` and position are sample-accurate.
//! * **Decoder thread** (`pipeline`): opens items (streams on an opener thread), decodes, resamples with
//!   rubato's FFT resampler, maps channels, applies the normalization gain,
//!   mixes crossfades, and keeps about 1 s of audio in the ring. The next
//!   item is opened and its resampler built ahead of time, so the hand-over
//!   at the end of an item is just "keep producing".
//! * **Control thread** ([`Player`]): owns the `fastframe_audio::Output`,
//!   calls `pause()`/`resume()`/`maintain()`, and turns reports into
//!   [`Event`]s.
//!
//! Latency: the ring adds no latency beyond what is buffered (about 1 s
//! ahead, but seeks, replaces and device changes flush it at once, so they are
//! audible within a callback plus the 8 ms de-click ramp). Volume changes are
//! heard within one callback; normalization changes after the buffered
//! second. [`Player::position`] is derived from fastframe's played clock
//! (device latency already subtracted) and the position anchor published by
//! the callback, so it is smooth and independent of event timing.
//!
//! Dropouts: a callback block that finds the ring short while an item plays
//! bumps an atomic counter ([`Player::underruns`]); the control thread logs
//! new ones as a warning at most every 10 s. The decoder thread warns (also
//! rate-limited) when one production step held it up for 150 ms or more,
//! with how much audio was buffered at the time, which tells a network or
//! disk stall from a CPU that cannot keep up.
//!
//! # Speed, tone, reverb, equalizer
//!
//! Each item may carry an [`ItemFx`]:
//!
//! * **Speed** is a change of the resampler's ratio (`source rate * speed`
//!   to the device rate), so the pitch follows the tempo, as it does on the
//!   sped-up and slowed versions people know. rubato's synchronous FFT
//!   resampler filters with a Blackman-Harris-squared windowed sinc as long
//!   as its block (at least 1024 taps here, e.g. 1911 for 44.1 kHz at 1.3
//!   to a 48 kHz device), cut off just below the lower of the two Nyquist
//!   frequencies: playing faster removes what would fold back above the
//!   device's Nyquist (stopband beyond 100 dB), playing slower keeps the
//!   whole spectrum of the source (its 22.05 kHz land at 18.7 kHz for 0.85)
//!   and removes the images above it. The speed is an exact ratio of small
//!   integers, so lengths never drift. Positions and lengths the engine
//!   reports stay on the item's own timeline whatever the speed.
//! * **Keeping the timbre** (optional, `formant`): the spectral envelope is
//!   put back where it was recorded, the pitch still follows the speed.
//! * **Tone and reverb** (`fx`): two shelves, a preamp and a feedback
//!   delay network, per item on the decoder thread, before the crossfade.
//!
//! The **equalizer** (`eq`) is global and runs in the callback.
//!
//! # Not covered

//!
//! AAC/M4A gapless (no iTunSMPB parsing), chained Ogg streams, Opus
//! multichannel, live looping. See the crate tests for what is verified.
#![forbid(unsafe_code)]

mod analyzer;
mod backend;
mod biquad;
mod cancel;
mod channels;
mod decode;
mod devices;
mod eq;
mod formant;
mod fx;
mod glide;
mod offline;
mod openers;
mod pipeline;
mod player;
mod render;
mod resample;
mod shared;
mod tap;
mod types;

#[cfg(feature = "perf-bench")]
#[doc(hidden)]
pub mod bench_hooks;

pub use analyzer::Analyzer;
pub use decode::ProgressiveStems;
pub use devices::{OutputDevice, output_devices, resolve_device};
pub use eq::{EQ_BANDS, EQ_FREQS, EQ_MAX_DB, eq_preamp_db, eq_response_db};
pub use fastframe_audio::{Buffer, BufferSize, Device, OutputOptions, output_device_names};
pub use offline::{OfflineDevice, OfflineOptions};
pub use pipeline::open_wanted;
pub use player::{Player, PlayerOptions, WakeFn};
pub use tap::{SNAPSHOT_LEN, VisualizerTap};
pub use types::{
    ByteSource, DecodeError, Event, Interrupter, ItemFx, ItemSource, PcmError, PcmRead, PcmSource,
    PlayItem, Reverb, SpawnError, StemPaths, StreamOpener,
};

/// Sample-accurate seekable PCM file decoder for progressive streaming transcode
/// (e.g. serving `.opus` / `.flac` / `.mp3` as standard `audio/wav` to TVs).
pub struct PcmDecoder {
    inner: decode::SymphoniaSource,
    scratch: Vec<f32>,
    downmix: Vec<f32>,
}

impl PcmDecoder {
    /// Opens an audio file (Opus, FLAC, MP3, AAC/M4A, Vorbis, WAV, AIFF, ...).
    pub fn open(path: &std::path::Path) -> Result<Self, DecodeError> {
        let inner = decode::open_file(path)?;
        Ok(Self {
            inner,
            scratch: Vec::with_capacity(8192),
            downmix: Vec::new(),
        })
    }

    pub fn sample_rate(&self) -> u32 {
        decode::FrameSource::sample_rate(&self.inner)
    }

    pub fn channels(&self) -> u16 {
        decode::FrameSource::channels(&self.inner).clamp(1, 2) as u16
    }

    pub fn source_channels(&self) -> usize {
        decode::FrameSource::channels(&self.inner)
    }

    pub fn total_frames(&self) -> Option<u64> {
        decode::FrameSource::total_frames(&self.inner)
    }

    /// Seeks to sample-accurate `frame` on the playable timeline.
    pub fn seek(&mut self, frame: u64) -> Result<(), DecodeError> {
        decode::FrameSource::seek(&mut self.inner, frame)
    }

    /// Reads the next chunk of decoded frames as interleaved 16-bit little-endian
    /// PCM (mono or stereo, ITU-downmixing >2 channels to stereo), appending bytes to
    /// `out`. Returns `Ok(true)` if any bytes were produced, `Ok(false)` at EOF.
    pub fn read_i16_le(&mut self, out: &mut Vec<u8>) -> Result<bool, DecodeError> {
        let src_ch = self.source_channels().max(1);
        let dst_ch = usize::from(self.channels());
        loop {
            self.scratch.clear();
            match decode::FrameSource::read(&mut self.inner, &mut self.scratch)? {
                decode::ReadStatus::Data => {
                    let frames = self.scratch.len() / src_ch;
                    if frames == 0 {
                        continue;
                    }
                    let aligned = &self.scratch[..frames * src_ch];
                    out.reserve(frames * dst_ch * 2);
                    if src_ch == dst_ch {
                        for &s in aligned {
                            let v = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
                            out.extend_from_slice(&v.to_le_bytes());
                        }
                    } else {
                        self.downmix.clear();
                        channels::convert(aligned, src_ch, dst_ch, &mut self.downmix);
                        for &s in &self.downmix {
                            let v = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
                            out.extend_from_slice(&v.to_le_bytes());
                        }
                    }
                    return Ok(true);
                }
                decode::ReadStatus::Pending => continue,
                decode::ReadStatus::Eof => return Ok(false),
            }
        }
    }
}

#[cfg(test)]
mod pcm_decoder_tests {
    use super::PcmDecoder;

    #[test]
    fn read_i16_le_downmixes_surround_center_channel_to_stereo() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("surround_5_1.wav");
        let spec = hound::WavSpec {
            channels: 6,
            sample_rate: 48_000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut w = hound::WavWriter::create(&path, spec).unwrap();
        for _ in 0..256 {
            // L, R, C, LFE, Ls, Rs: signal strictly in Center channel.
            for s in [0.0f32, 0.0, 0.8, 0.0, 0.0, 0.0] {
                w.write_sample(s).unwrap();
            }
        }
        w.finalize().unwrap();

        let mut dec = PcmDecoder::open(&path).unwrap();
        assert_eq!(dec.source_channels(), 6);
        assert_eq!(dec.channels(), 2);
        let mut pcm = Vec::new();
        while dec.read_i16_le(&mut pcm).unwrap() {}
        assert_eq!(pcm.len(), 256 * 2 * 2);

        let first_l = i16::from_le_bytes([pcm[0], pcm[1]]);
        let first_r = i16::from_le_bytes([pcm[2], pcm[3]]);
        assert!(first_l > 5_000, "center channel dropped from L: {first_l}");
        assert_eq!(first_l, first_r, "center downmix must be balanced L/R");
    }
}
