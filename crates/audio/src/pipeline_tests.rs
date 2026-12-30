use super::*;

/// `left` frames of stereo silence, handed out in odd-sized pieces.
struct Silence {
    left: u64,
}

impl FrameSource for Silence {
    fn sample_rate(&self) -> u32 {
        44_100
    }

    fn channels(&self) -> usize {
        2
    }

    fn total_frames(&self) -> Option<u64> {
        None
    }

    fn read(&mut self, out: &mut Vec<f32>) -> Result<ReadStatus, DecodeError> {
        if self.left == 0 {
            return Ok(ReadStatus::Eof);
        }
        let n = self.left.min(701);
        self.left -= n;
        out.extend(std::iter::repeat_n(0.0, n as usize * 2));
        Ok(ReadStatus::Data)
    }

    fn seek(&mut self, _frame: u64) -> Result<(), DecodeError> {
        Ok(())
    }
}

fn item(id: u64, frames: u64) -> Item {
    Item {
        id,
        gain_db: 0.0,
        src: ActiveSource::Single(Box::new(Silence { left: frames })),
        src_rate: 44_100,
        src_channels: 2,
        total_src: Some(frames),
        backup: None,
        stems: None,
        fx: ItemFx::default(),
        speed: Speed::ONE,
        slot: None,
        reuse_key: None,
        stem_open_error: None,
    }
}

/// Reads `item` (chaining into `next`) until its own end; returns the
/// number of frames handed out.
fn read_item(stream: &mut Stream, item: &mut Item, next: &mut Item) -> u64 {
    let mut out = Vec::new();
    loop {
        match stream.read(item, Some(next), 1024, &mut out, None).unwrap() {
            StreamRead::Frames(_) => {}
            StreamRead::Pending | StreamRead::Cancelled => panic!("pending/cancelled"),
            StreamRead::Eof => return (out.len() / 2) as u64,
        }
    }
}

fn linear(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

#[test]
fn a_gain_set_while_sounding_glides_there() {
    let mut a = Active::new(item(1, 100_000));
    a.item.gain_db = -3.0;
    // Nothing of it out yet: the new gain holds at once.
    a.set_gain_db(-9.0, 48_000, false);
    assert_eq!(a.gains(true, 1024), (linear(-9.0), linear(-9.0)));
    // Sounding: from where it is, chunk after chunk, to the new gain.
    a.set_gain_db(-3.0, 48_000, true);
    let len = 48_000 * GAIN_GLIDE.as_millis() as usize / 1000;
    let whole = linear(-3.0) - linear(-9.0);
    let (mut last, mut done) = (linear(-9.0), 0);
    while done < len {
        let (from, to) = a.gains(true, 1024);
        assert!((from - last).abs() < 1e-6, "a step at frame {done}");
        assert!(to > from, "not rising at frame {done}");
        assert!(to - from < whole / 10.0, "too fast at frame {done}");
        last = to;
        done += 1024;
    }
    assert!((last - linear(-3.0)).abs() < 1e-6);
    assert_eq!(a.gains(true, 1024), (linear(-3.0), linear(-3.0)));
    // Normalization off: no gain at all, gliding or not.
    a.set_gain_db(-12.0, 48_000, true);
    assert_eq!(a.gains(false, 1024), (1.0, 1.0));
    // The same gain again starts no glide.
    let mut b = Active::new(item(2, 100_000));
    b.set_gain_db(0.0, 48_000, true);
    assert!(b.glide.is_none());
}

#[test]
fn a_gliding_gain_reaches_its_end_on_the_last_frame() {
    let mut buf = vec![1.0f32; 8];
    apply_gain_glide(&mut buf, 2, 0.0, 1.0);
    assert_eq!(buf, vec![0.25, 0.25, 0.5, 0.5, 0.75, 0.75, 1.0, 1.0]);
    let mut flat = vec![1.0f32; 4];
    apply_gain_glide(&mut flat, 2, 0.5, 0.5);
    assert_eq!(flat, vec![0.5; 4]);
}

#[test]
fn the_ring_is_kept_a_second_ahead() {
    // The engine's ring (2^19 samples) holds a full second at every
    // common rate, so the target is not cut by the half-ring ceiling.
    let ring = 1 << 19;
    for rate in [44_100u32, 48_000, 96_000] {
        let samples = fill_target(rate, 2, ring);
        let ms = samples as u64 * 1000 / (u64::from(rate) * 2);
        assert!(ms >= 1000, "{rate} Hz: only {ms} ms ahead");
    }
    // A small ring still leaves half of itself free for the producer.
    assert_eq!(fill_target(48_000, 2, 4096), 2048);
}

fn at_speed(mut item: Item, speed: f32) -> Item {
    item.set_fx(ItemFx {
        speed,
        ..ItemFx::default()
    });
    item
}

const CFG: Cfg = Cfg {
    rate: 48_000,
    channels: 2,
    gen_id: 1,
};

#[test]
fn the_end_of_an_item_is_counted_in_sound_not_in_source_frames() {
    // A second of 44.1 kHz at 1.25 is 0.8 s of sound: 38400 frames.
    let fast = Active::new(at_speed(item(1, 44_100), 1.25));
    assert_eq!(fast.remaining(CFG), Some(38_400));
    let slow = Active::new(at_speed(item(1, 44_100), 0.85));
    assert_eq!(slow.remaining(CFG), Some((44_100u64 * 3200).div_ceil(2499)));
    let plain = Active::new(item(1, 44_100));
    assert_eq!(plain.remaining(CFG), Some(48_000));
    // From the middle, after a seek: what is left of it.
    let mut fast = Active::new(at_speed(item(1, 44_100), 1.25));
    fast.reposition(22_050).unwrap();
    assert_eq!(fast.remaining(CFG), Some(19_200));
}

#[test]
fn items_at_one_speed_share_a_resampler_and_keep_exact_lengths() {
    let frames = [44_101u64, 50_003];
    let (mut a, mut b) = (
        at_speed(item(1, frames[0]), 1.2),
        at_speed(item(2, frames[1]), 1.2),
    );
    let mut c = at_speed(item(3, 10), 1.2);
    let mut stream = Stream::new(&a, CFG).unwrap();
    let ceil = |n: u64| (n * 400).div_ceil(441);
    assert_eq!(read_item(&mut stream, &mut a, &mut b), ceil(frames[0]));
    assert!(stream.chained);
    stream.rebase();
    assert_eq!(
        read_item(&mut stream, &mut b, &mut c),
        ceil(frames[0] + frames[1]) - ceil(frames[0])
    );
}

#[test]
fn items_at_different_speeds_do_not_share_a_resampler() {
    let (mut a, mut b) = (at_speed(item(1, 44_101), 1.2), at_speed(item(2, 50_003), 0.85));
    let mut stream = Stream::new(&a, CFG).unwrap();
    // The first is flushed to its own exact end instead of flowing on.
    assert_eq!(read_item(&mut stream, &mut a, &mut b), (44_101u64 * 400).div_ceil(441));
    assert!(!stream.chained);
    // Neither do a plain item and one that keeps its timbre.
    let (mut a, mut b) = (at_speed(item(1, 44_101), 1.2), at_speed(item(2, 50_003), 1.2));
    b.fx.keep_formants = true;
    let mut stream = Stream::new(&a, CFG).unwrap();
    assert_eq!(read_item(&mut stream, &mut a, &mut b), (44_101u64 * 400).div_ceil(441));
    assert!(!stream.chained);
}

#[test]
fn keeping_the_timbre_keeps_the_exact_length_through_a_chain() {
    let keep = |item: Item| {
        let mut item = at_speed(item, 1.2);
        item.fx.keep_formants = true;
        item
    };
    let frames = [44_101u64, 50_003];
    let (mut a, mut b, mut c) = (keep(item(1, frames[0])), keep(item(2, frames[1])), keep(item(3, 10)));
    let mut stream = Stream::new(&a, CFG).unwrap();
    assert!(stream.inst.post.is_some());
    let ceil = |n: u64| (n * 400).div_ceil(441);
    assert_eq!(read_item(&mut stream, &mut a, &mut b), ceil(frames[0]));
    assert!(stream.chained);
    stream.rebase();
    assert_eq!(
        read_item(&mut stream, &mut b, &mut c),
        ceil(frames[0] + frames[1]) - ceil(frames[0])
    );
}

#[test]
fn chained_items_get_their_own_exact_lengths_through_one_resampler() {

    let cfg = Cfg {
        rate: 48_000,
        channels: 2,
        gen_id: 1,
    };
    let frames = [44_101u64, 50_003, 30_011];
    let (mut a, mut b, mut c) = (item(1, frames[0]), item(2, frames[1]), item(3, frames[2]));
    let mut stream = Stream::new(&a, cfg).unwrap();
    let ceil = |n: u64| (n * 48_000).div_ceil(44_100);

    assert_eq!(read_item(&mut stream, &mut a, &mut b), ceil(frames[0]));
    assert!(stream.chained);
    stream.rebase();
    // The follower's frames already fed during the chain still count.
    assert_eq!(
        read_item(&mut stream, &mut b, &mut c),
        ceil(frames[0] + frames[1]) - ceil(frames[0])
    );
}

struct Vowel {
    rate: u32,
    frames: u64,
    pos: u64,
    speed: f64,
}

impl FrameSource for Vowel {
    fn sample_rate(&self) -> u32 {
        self.rate
    }

    fn channels(&self) -> usize {
        2
    }

    fn total_frames(&self) -> Option<u64> {
        Some(self.frames)
    }

    fn read(&mut self, out: &mut Vec<f32>) -> Result<ReadStatus, DecodeError> {
        if self.pos >= self.frames {
            return Ok(ReadStatus::Eof);
        }
        let n = (self.frames - self.pos).min(701);
        let f0 = 160.0 * self.speed;
        let centre = 1000.0 * self.speed;
        let width = 350.0 * self.speed;
        for i in self.pos..self.pos + n {
            // Played 1:1 on CFG (48 kHz) from a 96 kHz source -> pitch shifted by 0.5x.
            let t = i as f64 / f64::from(CFG.rate);
            let mut s = 0.0;
            let mut h = 1.0;
            while f0 * h < 6000.0 {
                let f = f0 * h;
                let amp = 1.0 / (1.0 + ((f - centre) / width).powi(2));
                s += amp * (std::f64::consts::TAU * f * t + h).sin();
                h += 1.0;
            }
            let sample = (s * 0.1) as f32;
            out.extend_from_slice(&[sample, sample]);
        }
        self.pos += n;
        Ok(ReadStatus::Data)
    }

    fn seek(&mut self, frame: u64) -> Result<(), DecodeError> {
        self.pos = frame.min(self.frames);
        Ok(())
    }
}

fn vowel_item(id: u64, rate: u32, frames: u64, speed: f32, keep_formants: bool) -> Item {
    let mut item = Item {
        id,
        gain_db: 0.0,
        src: ActiveSource::Single(Box::new(Vowel {
            rate,
            frames,
            pos: 0,
            speed: f64::from(speed),
        })),
        src_rate: rate,
        src_channels: 2,
        total_src: Some(frames),
        backup: None,
        stems: None,
        fx: ItemFx::default(),
        speed: Speed::ONE,
        slot: None,
        reuse_key: None,
        stem_open_error: None,
    };
    item.set_fx(ItemFx {
        speed,
        keep_formants,
        ..ItemFx::default()
    });
    item
}

#[test]
fn formant_preservation_runs_when_src_rate_times_speed_equals_device_rate() {
    // 96 kHz at 0.5x on a 48 kHz device: 96_000 * 0.5 == 48_000, so ratio is 1:1
    // (no resampler), yet pitch dropped an octave and formants must still run.
    let frames = 48_000u64;
    let mut with_formant = vowel_item(1, 96_000, frames, 0.5, true);
    let mut without_formant = vowel_item(2, 96_000, frames, 0.5, false);

    let mut s_on = Stream::new(&with_formant, CFG).unwrap();
    assert!(s_on.inst.resampler.is_none(), "ratio is 1:1, no resampler needed");
    assert!(s_on.inst.post.is_some(), "formant stage must run at 96 kHz @ 0.5x");

    let mut s_off = Stream::new(&without_formant, CFG).unwrap();
    assert!(s_off.inst.resampler.is_none());
    assert!(s_off.inst.post.is_none());

    let drain_stream = |s: &mut Stream, item: &mut Item| -> Vec<f32> {
        let mut out = Vec::new();
        for _ in 0..10_000 {
            match s.read(item, None, 1024, &mut out, None).unwrap() {
                StreamRead::Frames(_) => {}
                StreamRead::Pending | StreamRead::Cancelled => panic!("unexpected pending"),
                StreamRead::Eof => return out,
            }
        }
        panic!("stream did not reach EOF");
    };
    let out_on = drain_stream(&mut s_on, &mut with_formant);
    let out_off = drain_stream(&mut s_off, &mut without_formant);

    assert_eq!(out_on.len(), frames as usize * 2);
    assert_eq!(out_off.len(), frames as usize * 2);
    assert!(out_on.iter().all(|s| s.is_finite()));
    let diff = out_on
        .iter()
        .zip(&out_off)
        .map(|(a, b)| (a - b).abs())
        .fold(0.0f32, f32::max);
    assert!(diff > 0.05, "formant stage had no effect: max diff {diff}");

    // Toggling keep_formants at 1:1 ratio must rebuild the stream on reposition.
    let mut active = Active::new(vowel_item(3, 96_000, frames, 0.5, false));
    active.prepare(CFG).unwrap();
    assert!(active.stream.as_ref().unwrap().inst.post.is_none());
    active.item.set_fx(ItemFx {
        speed: 0.5,
        keep_formants: true,
        ..ItemFx::default()
    });
    active.reposition(0).unwrap();
    assert!(active.stream.is_none(), "stream must be rebuilt to enable formant stage");
    active.prepare(CFG).unwrap();
    assert!(active.stream.as_ref().unwrap().inst.post.is_some());

    // Two consecutive 96 kHz @ 0.5x items with keep_formants chain through Formant.
    let (mut a, mut b, mut c) = (
        vowel_item(4, 96_000, 10_003, 0.5, true),
        vowel_item(5, 96_000, 12_007, 0.5, true),
        vowel_item(6, 96_000, 10, 0.5, true),
    );
    let mut chained = Stream::new(&a, CFG).unwrap();
    assert!(chained.inst.resampler.is_none() && chained.inst.post.is_some());
    assert_eq!(read_item(&mut chained, &mut a, &mut b), 10_003);
    assert!(chained.chained);
    chained.rebase();
    assert_eq!(read_item(&mut chained, &mut b, &mut c), 12_007);
}

struct ConstSource {
    rate: u32,
    frames: u64,
    pos: u64,
    val: f32,
    chunk: u64,
}

impl FrameSource for ConstSource {
    fn sample_rate(&self) -> u32 {
        self.rate
    }

    fn channels(&self) -> usize {
        2
    }

    fn total_frames(&self) -> Option<u64> {
        Some(self.frames)
    }

    fn read(&mut self, out: &mut Vec<f32>) -> Result<ReadStatus, DecodeError> {
        if self.pos >= self.frames {
            return Ok(ReadStatus::Eof);
        }
        let n = (self.frames - self.pos).min(self.chunk);
        self.pos += n;
        out.extend(std::iter::repeat_n(self.val, n as usize * 2));
        Ok(ReadStatus::Data)
    }

    fn seek(&mut self, frame: u64) -> Result<(), DecodeError> {
        self.pos = frame.min(self.frames);
        Ok(())
    }
}

#[test]
fn dual_stem_active_preserves_linearity_across_speed_and_reverb() {
    use crate::types::Reverb;

    let frames = 24_000u64;
    let fx = ItemFx {
        speed: 1.25,
        low_shelf_db: 3.0,
        high_shelf_db: -2.0,
        preamp_db: -2.0,
        reverb: Some(Reverb {
            wet: 0.35,
            decay_s: 1.2,
            damping: 0.5,
            pre_delay_ms: 15.0,
        }),
        keep_formants: false,
    };

    let pair = StemPair::from_sources(
        Box::new(ConstSource {
            rate: 48_000,
            frames,
            pos: 0,
            val: 0.25,
            chunk: 311,
        }),
        Box::new(ConstSource {
            rate: 48_000,
            frames: frames - 2, // 2 frames shorter to test lockstep padding through resampler+fx
            pos: 0,
            val: 0.40,
            chunk: 509,
        }),
    )
    .unwrap();

    let mut stem_item = Item {
        id: 10,
        gain_db: 0.0,
        src: ActiveSource::Stems(pair),
        src_rate: 48_000,
        src_channels: 2,
        total_src: Some(frames),
        backup: None,
        stems: None,
        fx: ItemFx::default(),
        speed: Speed::ONE,
        slot: None,
        reuse_key: None,
        stem_open_error: None,
    };
    stem_item.set_fx(fx);
    let mut active = Active::new(stem_item);

    let mut inst_out = Vec::new();
    let mut voc_out = Vec::new();
    for _ in 0..10_000 {
        match active
            .read(CFG, 512, &mut inst_out, Some(&mut voc_out), None)
            .unwrap()
        {
            StreamRead::Frames(_) => {
                assert_eq!(inst_out.len(), voc_out.len(), "inst and vocal out drifted");
            }
            StreamRead::Pending | StreamRead::Cancelled => panic!("unexpected pending"),
            StreamRead::Eof => break,
        }
    }
    let expected_frames = (frames * 4).div_ceil(5) as usize; // 1.25x speed
    assert_eq!(inst_out.len(), expected_frames * 2);
    assert_eq!(voc_out.len(), expected_frames * 2);

    // Compare against a single pre-mixed source (0.25 + 0.5 * 0.40 = 0.45) through
    // the exact same resampler + FX chain (away from the final 2-frame pad).
    let mut mixed_item = Item {
        id: 11,
        gain_db: 0.0,
        src: ActiveSource::Single(Box::new(ConstSource {
            rate: 48_000,
            frames,
            pos: 0,
            val: 0.25 + 0.5 * 0.40,
            chunk: 512,
        })),
        src_rate: 48_000,
        src_channels: 2,
        total_src: Some(frames),
        backup: None,
        stems: None,
        fx: ItemFx::default(),
        speed: Speed::ONE,
        slot: None,
        reuse_key: None,
        stem_open_error: None,
    };
    mixed_item.set_fx(fx);
    let mut ref_active = Active::new(mixed_item);
    let mut ref_out = Vec::new();
    for _ in 0..10_000 {
        match ref_active.read(CFG, 512, &mut ref_out, None, None).unwrap() {
            StreamRead::Frames(_) => {}
            StreamRead::Pending | StreamRead::Cancelled => panic!("unexpected pending"),
            StreamRead::Eof => break,
        }
    }
    assert_eq!(ref_out.len(), inst_out.len());
    let check_len = (expected_frames - 256) * 2;
    let max_err = inst_out[..check_len]
        .iter()
        .zip(&voc_out[..check_len])
        .zip(&ref_out[..check_len])
        .map(|((&i, &v), &r)| ((i + 0.5 * v) - r).abs())
        .fold(0.0f32, f32::max);
    assert!(max_err < 1e-4, "linearity mismatch across speed+fx: {max_err}");
}

fn write_test_wav(path: &std::path::Path, rate: u32, frames: usize, value: f32) {
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: rate,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut w = hound::WavWriter::create(path, spec).unwrap();
    for _ in 0..frames * 2 {
        w.write_sample(value).unwrap();
    }
    w.finalize().unwrap();
}

#[test]
fn item_attach_and_detach_stems_state_transitions() {
    let dir = tempfile::tempdir().unwrap();
    let orig_path = dir.path().join("orig_44k.wav");
    let inst_path = dir.path().join("inst_48k.wav");
    let voc_path = dir.path().join("voc_48k.wav");
    let inst2_path = dir.path().join("inst2_48k.wav");
    let voc2_path = dir.path().join("voc2_48k.wav");
    write_test_wav(&orig_path, 44_100, 44_100, 0.70);
    write_test_wav(&inst_path, 48_000, 48_000, 0.20);
    write_test_wav(&voc_path, 48_000, 48_000, 0.50);
    write_test_wav(&inst2_path, 48_000, 48_000, 0.15);
    write_test_wav(&voc2_path, 48_000, 48_000, 0.45);

    // 1. Start from single 44.1 kHz file.
    let mut item = Item::open(PlayItem::file(1, &orig_path).with_gain_db(-3.0), None).unwrap();
    assert!(!item.has_stems());
    assert_eq!(item.src_rate, 44_100);
    // Detaching when no stems are attached is a clean no-op.
    assert_eq!(item.detach_stems_at(0).unwrap(), None);

    // 2. Failing attach (missing file) leaves item untouched.
    let bad = StemPaths::new(dir.path().join("missing.wav"), &voc_path);
    assert!(item.attach_stems_at(bad, 500_000_000).is_err());
    assert!(!item.has_stems());
    assert_eq!(item.src_rate, 44_100);

    // 3. Hot-attach 48 kHz stems at 0.5 s -> seeks to 24,000 frames, keeps gain & backup.
    let landed = item
        .attach_stems_at(StemPaths::new(&inst_path, &voc_path), 500_000_000)
        .unwrap();
    assert_eq!(landed, 24_000);
    assert!(item.has_stems());
    assert_eq!(item.src_rate, 48_000);
    assert_eq!(item.gain_db, -3.0);
    assert!(item.backup.is_some());

    // 4. Re-attaching a second stem pair (model upgrade) preserves original backup!
    let landed2 = item
        .attach_stems_at(StemPaths::new(&inst2_path, &voc2_path), 250_000_000)
        .unwrap();
    assert_eq!(landed2, 12_000);
    assert!(item.has_stems());
    assert!(item.backup.is_some());

    // 5. Detach reverts to the original 44.1 kHz file at 0.5 s (22,050 frames).
    let detached = item.detach_stems_at(500_000_000).unwrap();
    assert_eq!(detached, Some(22_050));
    assert!(!item.has_stems());
    assert_eq!(item.src_rate, 44_100);
    assert_eq!(item.gain_db, -3.0);

    // 6. Opening directly with `PlayItem::with_stems` defers original file until detach.
    let mut pre = Item::open(
        PlayItem::file(2, &orig_path).with_stems(StemPaths::new(&inst_path, &voc_path)),
        None,
    )
    .unwrap();
    assert!(pre.has_stems());
    assert_eq!(pre.src_rate, 48_000);
    let landed_orig = pre.detach_stems_at(500_000_000).unwrap();
    assert_eq!(landed_orig, Some(22_050));
    assert!(!pre.has_stems());
    assert_eq!(pre.src_rate, 44_100);
}

#[test]
fn item_progressive_stems_upgrade_to_file_stems_preserves_original_backup() {
    let dir = tempfile::tempdir().unwrap();
    let orig_path = dir.path().join("orig_44k.wav");
    let inst_path = dir.path().join("inst_48k.wav");
    let voc_path = dir.path().join("voc_48k.wav");
    write_test_wav(&orig_path, 44_100, 44_100, 0.70);
    write_test_wav(&inst_path, 48_000, 48_000, 0.18);
    write_test_wav(&voc_path, 48_000, 48_000, 0.42);

    let mut item = Item::open(PlayItem::file(1, &orig_path).with_gain_db(-2.5), None).unwrap();

    // Invalid progressive stems (0 Hz) fail cleanly without mutating the item.
    let bad = ProgressiveStems::new(0, 44_100, 4_410);
    assert!(item.attach_progressive_stems_at(bad, 500_000_000).is_err());
    assert!(!item.has_stems());
    assert!(!item.is_progressive_stems());

    // Attach 44.1 kHz progressive stems at 0.5 s (chunk #5 uncomputed -> requests priority 5).
    let prog = ProgressiveStems::new(44_100, 44_100, 4_410);
    let landed = item
        .attach_progressive_stems_at(Arc::clone(&prog), 500_000_000)
        .unwrap();
    assert_eq!(landed, 22_050);
    assert!(item.has_stems());
    assert!(item.is_progressive_stems());
    assert_eq!(item.src_rate, 44_100);
    assert_eq!(item.gain_db, -2.5);
    assert!(item.backup.is_some());
    assert_eq!(prog.take_priority_chunk(), Some(5));

    // Upgrade from Progressive -> file-backed Stems preserves original backup!
    let landed_cached = item
        .attach_stems_at(StemPaths::new(&inst_path, &voc_path), 500_000_000)
        .unwrap();
    assert_eq!(landed_cached, 24_000);
    assert!(item.has_stems());
    assert!(!item.is_progressive_stems());
    assert_eq!(item.src_rate, 48_000);
    assert!(item.backup.is_some());

    // Detach still reverts cleanly to the original 44.1 kHz track.
    let detached = item.detach_stems_at(500_000_000).unwrap();
    assert_eq!(detached, Some(22_050));
    assert!(!item.has_stems());
    assert_eq!(item.src_rate, 44_100);
    assert_eq!(item.gain_db, -2.5);
}

#[test]
fn deferred_stream_backup_preserved_on_cancel_before_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let inst_path = dir.path().join("inst.wav");
    let voc_path = dir.path().join("voc.wav");
    write_test_wav(&inst_path, 48_000, 48_000, 0.2);
    write_test_wav(&voc_path, 48_000, 48_000, 0.4);

    let opened_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let opened_clone = Arc::clone(&opened_count);
    let slot = Slot::new(true);
    let play = PlayItem::stream(
        7,
        Box::new(move || {
            opened_clone.fetch_add(1, Ordering::SeqCst);
            Err("should not run while cancelled".into())
        }),
    )
    .with_stems(StemPaths::new(&inst_path, &voc_path));

    let mut item = Item::open(play, Some(Arc::clone(&slot))).unwrap();
    assert!(item.has_deferred_stream_backup());
    slot.cancel();

    // Cancelled detach must fail without invoking the stream opener and
    // must keep `OriginalSource::Deferred(ItemSource::Stream(_))` intact.
    assert!(item.detach_stems_at(0).is_err());
    assert_eq!(opened_count.load(Ordering::SeqCst), 0);
    assert!(
        item.has_deferred_stream_backup(),
        "deferred stream backup must be restored on cancelled detach"
    );
}

fn make_test_decoder() -> (
    Decoder,
    rtrb::Consumer<f32>,
    rtrb::Consumer<f32>,
    rtrb::Consumer<Mark>,
) {
    let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded();
    let (ev_tx, _ev_rx) = crossbeam_channel::unbounded();
    let (ring_p, ring_c) = rtrb::RingBuffer::new(1 << 16);
    let (voc_p, voc_c) = rtrb::RingBuffer::new(1 << 16);
    let (mark_p, mark_c) = rtrb::RingBuffer::new(64);
    let sh = Arc::new(Shared::new());
    let mut dec = Decoder::new(cmd_rx, cmd_tx, ev_tx, sh, ring_p, voc_p, mark_p);
    dec.cfg = Cfg {
        rate: 44_100,
        channels: 2,
        gen_id: 1,
    };
    dec.fill_target = fill_target(44_100, 2, dec.ring_capacity);
    (dec, ring_c, voc_c, mark_c)
}

fn const_pcm_item(id: u64, frames: usize, value: f32) -> Item {
    Item {
        id,
        gain_db: 0.0,
        src: ActiveSource::Single(Box::new(ConstSource {
            rate: 44_100,
            frames: frames as u64,
            pos: 0,
            val: value,
            chunk: 1024,
        })),
        src_rate: 44_100,
        src_channels: 2,
        total_src: Some(frames as u64),
        backup: None,
        stems: None,
        fx: ItemFx::default(),
        speed: Speed::ONE,
        slot: None,
        reuse_key: None,
        stem_open_error: None,
    }
}

fn progressive_item(id: u64, stems: Arc<ProgressiveStems>) -> Item {
    let mut it = const_pcm_item(id, stems.total_frames(), 0.0);
    it.attach_progressive_stems_at(stems, 0).unwrap();
    it
}

#[test]
fn produce_crossfade_pending_incoming_does_not_advance_timeline_or_push_silence() {
    let (mut dec, mut ring_c, mut voc_c, _mark_c) = make_test_decoder();

    let cur_frames = 4_096usize;
    let prog = ProgressiveStems::new(44_100, 4_096, 2_048);
    // Chunk 0 of `prog` is intentionally NOT pushed yet -> StreamRead::Pending.
    let mut cur = Active::new(const_pcm_item(1, cur_frames, 0.5));
    let mut to = Active::new(progressive_item(2, Arc::clone(&prog)));
    cur.prepare(dec.cfg).unwrap();
    to.prepare(dec.cfg).unwrap();
    dec.cur = Some(cur);
    dec.xfade = Some(Crossfade {
        to,
        len: 2_048,
        done: 0,
    });

    // While incoming chunk is pending, crossfade must stay idle without
    // advancing `x.done`, consuming `cur`, or pushing silence to rings.
    assert!(matches!(dec.produce_crossfade(), Step::Idle));
    assert!(dec.short_wait);
    assert_eq!(dec.xfade.as_ref().unwrap().done, 0);
    assert_eq!(dec.cur.as_ref().unwrap().produced, 0);
    assert_eq!(ring_c.slots(), 0);
    assert_eq!(voc_c.slots(), 0);

    // Once chunk 0 arrives, crossfade produces real mixed audio from frame 0.
    prog.push_chunk(
        0,
        0,
        vec![0.2; 2_048],
        vec![0.2; 2_048],
        vec![0.6; 2_048],
        vec![0.6; 2_048],
    );
    assert!(matches!(dec.produce_crossfade(), Step::Worked));
    assert!(dec.xfade.as_ref().unwrap().done > 0);
    assert!(ring_c.slots() > 0);
    assert_eq!(ring_c.slots(), voc_c.slots());
    let first_main = ring_c.pop().unwrap();
    let first_voc = voc_c.pop().unwrap();
    // At frame 0 (angle=0, cos=1, sin=0): outgoing non-stem 0.5 goes to main ring.
    assert!((first_main - 0.5).abs() < 1e-4, "first_main={first_main}");
    assert!(first_voc.abs() < 1e-4, "first_voc={first_voc}");
}

#[test]
fn crossfade_and_mix_tail_honor_vocal_solo_across_stem_combinations() {
    // 1. Stem -> Non-Stem crossfade with vocal_solo = true must mute outgoing
    // instrumental and pass ONLY outgoing vocals into the non-stem mix.
    {
        let (mut dec, mut ring_c, _voc_c, _mark_c) = make_test_decoder();
        dec.sh.set_vocal_level(0.0);
        dec.sh.set_vocal_solo(true);

        let prog = ProgressiveStems::new(44_100, 4_096, 4_096);
        prog.push_chunk(
            0,
            0,
            vec![0.9; 4_096],  // inst (must be muted by vocal_solo)
            vec![0.9; 4_096],
            vec![0.25; 4_096], // vocals (must pass at 1.0)
            vec![0.25; 4_096],
        );
        let mut cur = Active::new(progressive_item(10, prog));
        let mut to = Active::new(const_pcm_item(11, 4_096, 0.0));
        cur.prepare(dec.cfg).unwrap();
        to.prepare(dec.cfg).unwrap();
        dec.cur = Some(cur);
        dec.xfade = Some(Crossfade {
            to,
            len: 1_024,
            done: 0,
        });

        assert!(matches!(dec.produce_crossfade(), Step::Worked));
        let first = ring_c.pop().unwrap();
        assert!(
            (first - 0.25).abs() < 1e-3,
            "stem->non-stem with vocal_solo leaked instrumental: got {first}, expected ~0.25"
        );
    }

    // 2. Non-Stem -> Stem crossfade with vocal_solo = true must route outgoing
    // non-stem audio into `vocal_ring` so it does not cut to silence when the
    // renderer multiplies `ring` by `inst_g = 0`.
    {
        let (mut dec, mut ring_c, mut voc_c, _mark_c) = make_test_decoder();
        dec.sh.set_vocal_solo(true);

        let prog = ProgressiveStems::new(44_100, 4_096, 4_096);
        prog.push_chunk(
            0,
            0,
            vec![0.8; 4_096],
            vec![0.8; 4_096],
            vec![0.3; 4_096],
            vec![0.3; 4_096],
        );
        let mut cur = Active::new(const_pcm_item(20, 4_096, 0.6));
        let mut to = Active::new(progressive_item(21, prog));
        cur.prepare(dec.cfg).unwrap();
        to.prepare(dec.cfg).unwrap();
        dec.cur = Some(cur);
        dec.xfade = Some(Crossfade {
            to,
            len: 1_024,
            done: 0,
        });

        assert!(matches!(dec.produce_crossfade(), Step::Worked));
        let first_main = ring_c.pop().unwrap();
        let first_voc = voc_c.pop().unwrap();
        assert!(
            first_main.abs() < 1e-3,
            "non-stem->stem solo should not dump outgoing into muted inst ring: {first_main}"
        );
        assert!(
            (first_voc - 0.6).abs() < 1e-3,
            "non-stem->stem solo must fade outgoing via vocal_ring: got {first_voc}, expected ~0.6"
        );
    }

    // 3. `mix_tail` (stem -> non-stem) under vocal_solo = true must exclude
    // instrumental tail and include vocal tail even when vocal_level == 0.
    {
        let (mut dec, _ring_c, _voc_c, _mark_c) = make_test_decoder();
        dec.sh.set_vocal_level(0.0);
        dec.sh.set_vocal_solo(true);

        let fx_cfg = ItemFx {
            reverb: Some(crate::types::Reverb {
                wet: 0.8,
                decay_s: 1.0,
                damping: 0.2,
                pre_delay_ms: 0.0,
            }),
            ..ItemFx::default()
        };
        let mut inst_fx = Chain::new(&fx_cfg, 44_100, 2).unwrap();
        let mut voc_fx = Chain::new(&fx_cfg, 44_100, 2).unwrap();
        // Feed a strong impulse ONLY into `inst_fx` (zero into `voc_fx`).
        let mut impulse = vec![0.0f32; 512 * 2];
        impulse[0] = 1.0;
        impulse[1] = 1.0;
        inst_fx.process(&mut impulse);
        let mut zeros = vec![0.0f32; 512 * 2];
        voc_fx.process(&mut zeros);

        dec.tail = Some(Tail {
            fx: inst_fx,
            voc_fx: Some(voc_fx),
            gain_db: 0.0,
            left: 512,
            total: 512,
        });
        dec.buf = vec![0.0f32; 256 * 2];
        dec.mix_tail(false, false);
        let peak = dec.buf.iter().copied().map(f32::abs).fold(0.0f32, f32::max);
        assert!(
            peak < 1e-6,
            "mix_tail under vocal_solo leaked instrumental reverb tail: peak={peak}"
        );
    }
}
