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
        src: Box::new(Silence { left: frames }),
        src_rate: 44_100,
        src_channels: 2,
        total_src: Some(frames),
        fx: ItemFx::default(),
        speed: Speed::ONE,
        slot: None,
        reuse_key: None,
    }

}

/// Reads `item` (chaining into `next`) until its own end; returns the
/// number of frames handed out.
fn read_item(stream: &mut Stream, item: &mut Item, next: &mut Item) -> u64 {
    let mut out = Vec::new();
    loop {
        match stream.read(item, Some(next), 1024, &mut out).unwrap() {
            StreamRead::Frames(_) => {}
            StreamRead::Pending => panic!("pending"),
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
    assert!(stream.post.is_some());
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
        src: Box::new(Vowel {
            rate,
            frames,
            pos: 0,
            speed: f64::from(speed),
        }),
        src_rate: rate,
        src_channels: 2,
        total_src: Some(frames),
        fx: ItemFx::default(),
        speed: Speed::ONE,
        slot: None,
        reuse_key: None,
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
    assert!(s_on.resampler.is_none(), "ratio is 1:1, no resampler needed");
    assert!(s_on.post.is_some(), "formant stage must run at 96 kHz @ 0.5x");

    let mut s_off = Stream::new(&without_formant, CFG).unwrap();
    assert!(s_off.resampler.is_none());
    assert!(s_off.post.is_none());

    let drain_stream = |s: &mut Stream, item: &mut Item| -> Vec<f32> {
        let mut out = Vec::new();
        for _ in 0..10_000 {
            match s.read(item, None, 1024, &mut out).unwrap() {
                StreamRead::Frames(_) => {}
                StreamRead::Pending => panic!("unexpected pending"),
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
    assert!(active.stream.as_ref().unwrap().post.is_none());
    active.item.set_fx(ItemFx {
        speed: 0.5,
        keep_formants: true,
        ..ItemFx::default()
    });
    active.reposition(0).unwrap();
    assert!(active.stream.is_none(), "stream must be rebuilt to enable formant stage");
    active.prepare(CFG).unwrap();
    assert!(active.stream.as_ref().unwrap().post.is_some());

    // Two consecutive 96 kHz @ 0.5x items with keep_formants chain through Formant.
    let (mut a, mut b, mut c) = (
        vowel_item(4, 96_000, 10_003, 0.5, true),
        vowel_item(5, 96_000, 12_007, 0.5, true),
        vowel_item(6, 96_000, 10, 0.5, true),
    );
    let mut chained = Stream::new(&a, CFG).unwrap();
    assert!(chained.resampler.is_none() && chained.post.is_some());
    assert_eq!(read_item(&mut chained, &mut a, &mut b), 10_003);
    assert!(chained.chained);
    chained.rebase();
    assert_eq!(read_item(&mut chained, &mut b, &mut c), 12_007);
}
