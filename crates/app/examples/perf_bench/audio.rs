//! Suite 4: audio DSP, progressive stems, seqlocks, and spectrum analyzer
//! benchmarks at 48 kHz stereo.

use std::f64::consts::TAU;
use std::hint::black_box;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use nikgob_audio::bench_hooks::{
    BenchConsumed, BenchCrossfadeParams, BenchCursor, BenchCursorSnapshot, BenchEq,
    BenchProgressiveRead, BenchProgressiveStemPair, BiquadCoefs, BiquadState, eq_filter_gains,
    pipeline_crossfade_mix, pipeline_mix_tail, render_mix_vocals, vocal_glide_step,
};
use nikgob_audio::{
    Analyzer, EQ_BANDS, EQ_FREQS, ProgressiveStems, SNAPSHOT_LEN, VisualizerTap, eq_preamp_db,
};

use crate::alloc::Snapshot;
use crate::stats::{Config, MicroBenchResult, Unit, from_samples, micro};

const SUITE: &str = "audio";
const SAMPLE_RATE: u32 = 48_000;
const CHANNELS: usize = 2;
const FRAMES_256: usize = 256;
const FRAMES_1024: usize = 1024;
const BUDGET_256F_US: f64 = 5333.33;
const BUDGET_1024F_US: f64 = 21333.33;
const EQ_Q: f64 = 1.41;

/// Deterministic interleaved stereo test signal (62 Hz bass + mid + treble).
fn make_stereo_signal(frames: usize, seed: u64, amp: f32) -> Vec<f32> {
    let phase_l = (seed & 0xffff) as f64 * 1e-4;
    let phase_r = ((seed >> 16) & 0xffff) as f64 * 1e-4 + 0.7;
    let rate = f64::from(SAMPLE_RATE);
    let mut out = Vec::with_capacity(frames * CHANNELS);
    for i in 0..frames {
        let t = i as f64 / rate;
        let l = (0.45 * (TAU * 62.0 * t + phase_l).sin()
            + 0.35 * (TAU * 440.0 * t + phase_l * 1.3).sin()
            + 0.20 * (TAU * 3520.0 * t + phase_l * 2.1).sin()) as f32
            * amp;
        let r = (0.45 * (TAU * 62.0 * t + phase_r).sin()
            + 0.35 * (TAU * 523.25 * t + phase_r * 1.1).sin()
            + 0.20 * (TAU * 4186.0 * t + phase_r * 1.7).sin()) as f32
            * amp;
        out.push(l);
        out.push(r);
    }
    out
}

/// Deterministic planar stereo `(left, right)` test signal.
fn make_planar_signal(frames: usize, seed: u64, amp: f32) -> (Vec<f32>, Vec<f32>) {
    let phase_l = (seed & 0xffff) as f64 * 1e-4;
    let phase_r = ((seed >> 16) & 0xffff) as f64 * 1e-4 + 0.5;
    let rate = f64::from(SAMPLE_RATE);
    let mut left = Vec::with_capacity(frames);
    let mut right = Vec::with_capacity(frames);
    for i in 0..frames {
        let t = i as f64 / rate;
        let l = (0.50 * (TAU * 80.0 * t + phase_l).sin()
            + 0.30 * (TAU * 660.0 * t + phase_l * 1.4).sin()
            + 0.20 * (TAU * 4800.0 * t + phase_l * 1.9).sin()) as f32
            * amp;
        let r = (0.50 * (TAU * 80.0 * t + phase_r).sin()
            + 0.30 * (TAU * 784.0 * t + phase_r * 1.2).sin()
            + 0.20 * (TAU * 5200.0 * t + phase_r * 1.6).sin()) as f32
            * amp;
        left.push(l);
        right.push(r);
    }
    (left, right)
}

/// Deterministic mono test signal for feeding [`VisualizerTap`].
fn make_mono_signal(samples: usize, seed: u64, amp: f32) -> Vec<f32> {
    let phase = (seed & 0xffff) as f64 * 1e-4;
    let rate = f64::from(SAMPLE_RATE);
    (0..samples)
        .map(|i| {
            let t = i as f64 / rate;
            (0.50 * (TAU * 62.0 * t + phase).sin()
                + 0.30 * (TAU * 440.0 * t + phase * 1.5).sin()
                + 0.20 * (TAU * 3520.0 * t + phase * 2.3).sin()) as f32
                * amp
        })
        .collect()
}

pub fn run(cfg: &Config) -> Vec<MicroBenchResult> {
    let mut out = Vec::new();

    if cfg.wants("audio_biquad_10band_256f") {
        out.push(bench_biquad_10band_256f(cfg));
    }
    if cfg.wants("audio_eq_process_256f_steady") {
        out.push(bench_eq_process_256f_steady(cfg));
    }
    if cfg.wants("audio_eq_process_256f_gliding") {
        out.push(bench_eq_process_256f_gliding(cfg));
    }
    if cfg.wants("audio_eq_fit_curve") {
        out.push(bench_eq_fit_curve());
    }
    if cfg.wants("audio_crossfade_mix_1024f") {
        out.push(bench_crossfade_mix_1024f(cfg));
    }
    if cfg.wants("audio_render_mix_vocals_256f") {
        out.push(bench_render_mix_vocals_256f(cfg));
    }
    if cfg.wants("audio_progressive_stems_mix_minus_voc") {
        out.push(bench_progressive_stems(cfg, true));
    }
    if cfg.wants("audio_progressive_stems_both") {
        out.push(bench_progressive_stems(cfg, false));
    }
    if cfg.wants("audio_consumed_seqlock_uncontended") {
        out.push(bench_consumed_seqlock_uncontended());
    }
    if cfg.wants("audio_cursor_seqlock_uncontended") {
        out.push(bench_cursor_seqlock_uncontended());
    }
    if cfg.wants("audio_consumed_seqlock_contended") {
        out.push(bench_consumed_seqlock_contended());
    }
    if cfg.wants("audio_analyzer_update_full") {
        out.push(bench_analyzer_update(cfg, false));
    }
    if cfg.wants("audio_analyzer_update_bass_only") {
        out.push(bench_analyzer_update(cfg, true));
    }

    out
}

fn bench_biquad_10band_256f(cfg: &Config) -> MicroBenchResult {
    const GAINS: [f64; EQ_BANDS] = [5.5, 7.0, 5.0, 1.5, -1.0, 2.0, 3.5, 2.5, -2.0, 4.0];
    let coefs: [BiquadCoefs; EQ_BANDS] = std::array::from_fn(|b| {
        BiquadCoefs::peaking(f64::from(SAMPLE_RATE), f64::from(EQ_FREQS[b]), EQ_Q, GAINS[b])
    });
    let mut states = [[BiquadState::default(); EQ_BANDS]; CHANNELS];
    let src = make_stereo_signal(FRAMES_256, cfg.seed, 0.5);
    let mut dst = vec![0.0f32; FRAMES_256 * CHANNELS];

    micro(SUITE, "audio_biquad_10band_256f", Unit::Us, 10, 200, 25, || {
        for (out_frame, in_frame) in dst
            .chunks_exact_mut(CHANNELS)
            .zip(src.chunks_exact(CHANNELS))
        {
            for ch in 0..CHANNELS {
                let mut x = f64::from(in_frame[ch]);
                for (c, s) in coefs.iter().zip(states[ch].iter_mut()) {
                    x = s.tick(c, x);
                }
                out_frame[ch] = x as f32;
            }
        }
        for ch_states in &mut states {
            for s in ch_states {
                s.settle();
            }
        }
        black_box(&dst);
    })
    .with_unit("us/buf")
    .with_budget(BUDGET_256F_US)
    .with_notes("256f 48kHz stereo, 10-band f64 cascade x2ch")
}

fn bench_eq_process_256f_steady(cfg: &Config) -> MicroBenchResult {
    const CURVE: [f32; EQ_BANDS] = [5.5, 7.0, 5.0, 1.5, -1.0, 2.0, 3.5, 2.5, -2.0, 4.0];
    let mut eq = BenchEq::new();
    eq.configure(SAMPLE_RATE);
    eq.set_curve(true, CURVE, eq_preamp_db(&CURVE));

    let src = make_stereo_signal(FRAMES_256, cfg.seed.wrapping_add(1), 0.5);
    let mut buf = vec![0.0f32; FRAMES_256 * CHANNELS];
    // Run >1.3 s so the 30 ms glide is completely settled before measuring.
    for _ in 0..256 {
        buf.copy_from_slice(&src);
        eq.process(&mut buf, CHANNELS);
    }

    micro(
        SUITE,
        "audio_eq_process_256f_steady",
        Unit::Us,
        10,
        200,
        25,
        || {
            buf.copy_from_slice(&src);
            eq.process(&mut buf, CHANNELS);
            black_box(&buf);
        },
    )
    .with_unit("us/buf")
    .with_budget(BUDGET_256F_US)
    .with_notes("256f 48kHz stereo, 10 active non-zero bands settled")
}

fn bench_eq_process_256f_gliding(cfg: &Config) -> MicroBenchResult {
    const CURVE_A: [f32; EQ_BANDS] = [8.0, 6.0, 3.0, -2.0, -5.0, -3.0, 1.0, 4.0, 7.0, 9.0];
    const CURVE_B: [f32; EQ_BANDS] = [-8.0, -5.0, -2.0, 4.0, 7.0, 5.0, -1.0, -4.0, -6.0, -9.0];
    let pre_a = eq_preamp_db(&CURVE_A);
    let pre_b = eq_preamp_db(&CURVE_B);

    let mut eq = BenchEq::new();
    eq.configure(SAMPLE_RATE);
    eq.set_curve(true, CURVE_A, pre_a);

    let src = make_stereo_signal(FRAMES_256, cfg.seed.wrapping_add(2), 0.5);
    let mut buf = vec![0.0f32; FRAMES_256 * CHANNELS];
    let mut block_idx = 0usize;

    // 1 block per sample so p95/p99 captures every-8-blocks Layout::fit spikes.
    micro(
        SUITE,
        "audio_eq_process_256f_gliding",
        Unit::Us,
        64,
        2000,
        1,
        || {
            if block_idx.is_multiple_of(8) {
                if (block_idx / 8).is_multiple_of(2) {
                    eq.set_curve(true, CURVE_A, pre_a);
                } else {
                    eq.set_curve(true, CURVE_B, pre_b);
                }
            }
            block_idx = block_idx.wrapping_add(1);
            buf.copy_from_slice(&src);
            eq.process(&mut buf, CHANNELS);
            black_box(&buf);
        },
    )
    .with_unit("us/buf")
    .with_budget(BUDGET_256F_US)
    .with_notes("256f 48kHz stereo, eq_gen bumped every 8 blocks (fit + 32f coef glide)")
}

fn bench_eq_fit_curve() -> MicroBenchResult {
    let curve: [f32; EQ_BANDS] = std::array::from_fn(|b| if b.is_multiple_of(2) { 12.0 } else { -12.0 });

    micro(SUITE, "audio_eq_fit_curve", Unit::Us, 20, 200, 5, || {
        black_box(eq_filter_gains(black_box(&curve)));
    })
    .with_notes("steep alternating +-12 dB 10-band curve")
}

fn bench_crossfade_mix_1024f(cfg: &Config) -> MicroBenchResult {
    let out_inst_src = make_stereo_signal(FRAMES_1024, cfg.seed.wrapping_add(3), 0.6);
    let in_inst_src = make_stereo_signal(FRAMES_1024, cfg.seed.wrapping_add(4), 0.6);
    let out_voc_src = make_stereo_signal(FRAMES_1024, cfg.seed.wrapping_add(5), 0.5);
    let in_voc_src = make_stereo_signal(FRAMES_1024, cfg.seed.wrapping_add(6), 0.5);
    let tail_inst_src = make_stereo_signal(FRAMES_1024, cfg.seed.wrapping_add(7), 0.15);
    let tail_voc_src = make_stereo_signal(FRAMES_1024, cfg.seed.wrapping_add(8), 0.15);

    let mut buf = vec![0.0f32; FRAMES_1024 * CHANNELS];
    let mut vocal_buf = vec![0.0f32; FRAMES_1024 * CHANNELS];

    let xfade_len: u64 = u64::from(SAMPLE_RATE) * 3;
    let mut done: u64 = 0;
    let tail_total: u64 = u64::from(SAMPLE_RATE);
    let tail_quarter: u64 = tail_total / 4;
    let mut tail_left: u64 = tail_quarter;

    micro(
        SUITE,
        "audio_crossfade_mix_1024f",
        Unit::Us,
        10,
        200,
        10,
        || {
            buf.copy_from_slice(&out_inst_src);
            vocal_buf.copy_from_slice(&out_voc_src);
            pipeline_crossfade_mix(
                &mut buf,
                &in_inst_src,
                &mut vocal_buf,
                &in_voc_src,
                BenchCrossfadeParams {
                    step: FRAMES_1024,
                    channels: CHANNELS,
                    done,
                    len: xfade_len,
                    out_gains: (0.94, 0.90),
                    in_gains: (0.86, 0.90),
                    cur_stems: true,
                    to_stems: true,
                    stem_targets: (1.0, 0.75),
                    vocal_solo: false,
                },
            );
            pipeline_mix_tail(
                &mut buf,
                &tail_inst_src,
                CHANNELS,
                tail_left,
                tail_total,
                0.85,
            );
            pipeline_mix_tail(
                &mut vocal_buf,
                &tail_voc_src,
                CHANNELS,
                tail_left,
                tail_total,
                0.85,
            );
            black_box((&buf, &vocal_buf));
            done = (done + FRAMES_1024 as u64) % xfade_len;
            tail_left = if tail_left > FRAMES_1024 as u64 * 2 {
                tail_left - FRAMES_1024 as u64
            } else {
                tail_quarter
            };
        },
    )
    .with_unit("us/buf")
    .with_budget(BUDGET_1024F_US)
    .with_notes("1024f 48kHz stereo dual-stem equal-power crossfade + mix_tail")
}

fn bench_render_mix_vocals_256f(cfg: &Config) -> MicroBenchResult {
    let step = vocal_glide_step(SAMPLE_RATE);
    // Amplitude 1.05 keeps mixed peaks exercising both below- and above-knee soft_limit.
    let inst_src = make_stereo_signal(FRAMES_256, cfg.seed.wrapping_add(10), 1.05);
    let voc_src = make_stereo_signal(FRAMES_256, cfg.seed.wrapping_add(11), 1.05);
    // Split vocal slice to match wrapped rtrb ring slices.
    let split = 160 * CHANNELS;
    let voc_slices = (&voc_src[..split], &voc_src[split..]);
    let mut dst = vec![0.0f32; FRAMES_256 * CHANNELS];
    let mut cur = (1.0f32, 0.0f32);
    let mut target = (0.0f32, 1.0f32);
    let flip_margin = step * FRAMES_256 as f32;

    micro(
        SUITE,
        "audio_render_mix_vocals_256f",
        Unit::Us,
        10,
        200,
        25,
        || {
            if (cur.0 - target.0).abs() <= flip_margin && (cur.1 - target.1).abs() <= flip_margin {
                target = if target.1 > 0.5 {
                    (1.0, 0.0)
                } else {
                    (0.0, 1.0)
                };
            }
            dst.copy_from_slice(&inst_src);
            render_mix_vocals(&mut dst, voc_slices, CHANNELS, &mut cur, target, step, true);
            black_box(&dst);
        },
    )
    .with_unit("us/buf")
    .with_budget(BUDGET_256F_US)
    .with_notes("256f 48kHz stereo, active 30ms StemMix glide + soft_limit")
}

fn bench_progressive_stems(cfg: &Config, mix_minus_voc: bool) -> MicroBenchResult {
    // 8 s at 48 kHz = 384,000 frames = 375 * 1024 exact reads; 48,000-frame chunks
    // force natural cross-chunk reads (48,000 % 1024 != 0).
    const TOTAL_FRAMES: usize = 384_000;
    const CHUNK_FRAMES: usize = 48_000;
    const READS_PER_PASS: usize = TOTAL_FRAMES / FRAMES_1024; // 375
    const INNER: usize = 25;
    const BATCHES_PER_PASS: usize = READS_PER_PASS / INNER; // 15
    const WARMUP_BATCHES: usize = BATCHES_PER_PASS; // 1 full pass
    const MEASURED_BATCHES: usize = 80; // 2,000 measured reads

    let (mix_l_vec, mix_r_vec) = make_planar_signal(TOTAL_FRAMES, cfg.seed.wrapping_add(20), 0.75);
    let (voc_l_vec, voc_r_vec) = make_planar_signal(TOTAL_FRAMES, cfg.seed.wrapping_add(21), 0.35);

    let stems = if mix_minus_voc {
        let mix_l: Arc<[f32]> = Arc::from(mix_l_vec);
        let mix_r: Arc<[f32]> = Arc::from(mix_r_vec);
        let s = ProgressiveStems::new_with_mix(
            SAMPLE_RATE,
            TOTAL_FRAMES,
            CHUNK_FRAMES,
            mix_l,
            mix_r,
        );
        for chunk_idx in 0..s.total_chunks() {
            let start = chunk_idx * CHUNK_FRAMES;
            let end = (start + CHUNK_FRAMES).min(TOTAL_FRAMES);
            s.push_vocal_chunk(
                chunk_idx,
                start,
                voc_l_vec[start..end].to_vec(),
                voc_r_vec[start..end].to_vec(),
            );
        }
        s.mark_finished();
        s
    } else {
        let s = ProgressiveStems::new(SAMPLE_RATE, TOTAL_FRAMES, CHUNK_FRAMES);
        for chunk_idx in 0..s.total_chunks() {
            let start = chunk_idx * CHUNK_FRAMES;
            let end = (start + CHUNK_FRAMES).min(TOTAL_FRAMES);
            let inst_l: Vec<f32> = mix_l_vec[start..end]
                .iter()
                .zip(&voc_l_vec[start..end])
                .map(|(&m, &v)| (m - v).clamp(-1.0, 1.0))
                .collect();
            let inst_r: Vec<f32> = mix_r_vec[start..end]
                .iter()
                .zip(&voc_r_vec[start..end])
                .map(|(&m, &v)| (m - v).clamp(-1.0, 1.0))
                .collect();
            s.push_chunk(
                chunk_idx,
                start,
                inst_l,
                inst_r,
                voc_l_vec[start..end].to_vec(),
                voc_r_vec[start..end].to_vec(),
            );
        }
        s.mark_finished();
        s
    };

    let mut pair = BenchProgressiveStemPair::new(stems).expect("valid 48 kHz ProgressiveStems");
    let mut inst_out = vec![0.0f32; FRAMES_1024 * CHANNELS];
    let mut voc_out = vec![0.0f32; FRAMES_1024 * CHANNELS];

    // Warmup one full pass through all chunks.
    for _ in 0..WARMUP_BATCHES {
        for _ in 0..INNER {
            let got = pair.read_pair(&mut inst_out, &mut voc_out, Duration::ZERO);
            assert!(
                matches!(got, Ok(BenchProgressiveRead::Frames(FRAMES_1024))),
                "unexpected progressive stem read during warmup: {got:?}"
            );
            black_box((&inst_out, &voc_out));
        }
    }
    pair.seek_frame(0);

    let mut samples = Vec::with_capacity(MEASURED_BATCHES);
    let mut in_pass = 0usize;
    let before = Snapshot::now();
    for _ in 0..MEASURED_BATCHES {
        if in_pass >= BATCHES_PER_PASS {
            pair.seek_frame(0);
            in_pass = 0;
        }
        let t = Instant::now();
        for _ in 0..INNER {
            let got = pair.read_pair(&mut inst_out, &mut voc_out, Duration::ZERO);
            black_box(got.ok());
            black_box((&inst_out, &voc_out));
        }
        samples.push(Unit::Us.of(t.elapsed()) / INNER as f64);
        in_pass += 1;
    }
    let used = before.until(Snapshot::now());

    let (name, notes) = if mix_minus_voc {
        (
            "audio_progressive_stems_mix_minus_voc",
            "1024f 48kHz stereo, on-the-fly (mix - voc).clamp",
        )
    } else {
        (
            "audio_progressive_stems_both",
            "1024f 48kHz stereo, explicit inst + voc planes",
        )
    };
    let total_ops = (MEASURED_BATCHES * INNER) as f64;
    let mut res = from_samples(SUITE, name, "us/buf", &samples, used)
        .with_budget(BUDGET_1024F_US)
        .with_notes(notes);
    res.allocs_per_op = used.allocs as f64 / total_ops;
    res.bytes_per_op = used.bytes as f64 / total_ops;
    res
}

fn bench_consumed_seqlock_uncontended() -> MicroBenchResult {
    let consumed = BenchConsumed::new();
    let mut i = 0u64;

    micro(
        SUITE,
        "audio_consumed_seqlock_uncontended",
        Unit::Ns,
        20,
        200,
        500,
        || {
            consumed.write(Some(1 + (i & 1)), i.wrapping_mul(5_333_333));
            black_box(consumed.read());
            i = i.wrapping_add(1);
        },
    )
    .with_notes("Consumed::write + read pair, uncontended (100k ops)")
}

fn bench_cursor_seqlock_uncontended() -> MicroBenchResult {
    let cursor = BenchCursor::new();
    let mut i = 0u64;

    micro(
        SUITE,
        "audio_cursor_seqlock_uncontended",
        Unit::Ns,
        20,
        200,
        500,
        || {
            let pos = i.wrapping_mul(5_333_333);
            cursor.write(BenchCursorSnapshot {
                has_item: true,
                moving: true,
                id: 1 + (i & 1),
                pos_ns: pos,
                clock_ns: pos,
                applied_gen: 1,
                speed_num: 1,
                speed_den: 1,
            });
            black_box(cursor.read());
            i = i.wrapping_add(1);
        },
    )
    .with_notes("Cursor::write + read pair, uncontended (100k ops)")
}

fn bench_consumed_seqlock_contended() -> MicroBenchResult {
    const TOTAL_READS: usize = 100_000;
    const BATCH_INNER: usize = 20;
    const BATCHES: usize = TOTAL_READS / BATCH_INNER;
    const WARMUP_READS: usize = 2_000;
    const MAX_WRITER_ITERS: u64 = 50_000_000;
    const DEADLINE: Duration = Duration::from_secs(5);
    const PAIR_A: (Option<u64>, u64) = (Some(1), 210_000_000_000);
    const PAIR_B: (Option<u64>, u64) = (Some(2), 0);

    let consumed = Arc::new(BenchConsumed::new());
    consumed.write(PAIR_A.0, PAIR_A.1);

    let stop = Arc::new(AtomicBool::new(false));
    let ready = Arc::new(AtomicBool::new(false));
    let writer_consumed = Arc::clone(&consumed);
    let writer_stop = Arc::clone(&stop);
    let writer_ready = Arc::clone(&ready);
    let started = Instant::now();

    let writer = std::thread::spawn(move || {
        writer_ready.store(true, Ordering::Release);
        let mut i = 0u64;
        while !writer_stop.load(Ordering::Relaxed) && i < MAX_WRITER_ITERS {
            if (i & 1) == 0 {
                writer_consumed.write(PAIR_A.0, PAIR_A.1);
            } else {
                writer_consumed.write(PAIR_B.0, PAIR_B.1);
            }
            i = i.wrapping_add(1);
            if (i & 0x3fff) == 0 && started.elapsed() >= DEADLINE {
                break;
            }
        }
        i
    });

    let ready_deadline = Instant::now() + Duration::from_millis(500);
    while !ready.load(Ordering::Acquire) && Instant::now() < ready_deadline {
        std::thread::yield_now();
    }

    for _ in 0..WARMUP_READS {
        if started.elapsed() >= DEADLINE {
            break;
        }
        let (pair, _) = consumed.read_with_retries();
        black_box(pair);
    }

    let mut samples = Vec::with_capacity(BATCHES);
    let mut total_reads = 0u64;
    let mut total_retries = 0u64;
    let mut max_retries = 0u32;
    let mut torn = 0u64;

    let before = Snapshot::now();
    for _ in 0..BATCHES {
        if started.elapsed() >= DEADLINE {
            break;
        }
        let t = Instant::now();
        for _ in 0..BATCH_INNER {
            let (pair, retries) = consumed.read_with_retries();
            if pair != PAIR_A && pair != PAIR_B {
                torn += 1;
            }
            black_box(pair);
            total_retries = total_retries.saturating_add(u64::from(retries));
            max_retries = max_retries.max(retries);
        }
        samples.push(Unit::Ns.of(t.elapsed()) / BATCH_INNER as f64);
        total_reads += BATCH_INNER as u64;
    }
    let used = before.until(Snapshot::now());

    stop.store(true, Ordering::Release);
    let writer_writes = writer.join().unwrap_or(0);

    let denom = total_reads.max(1) as f64;
    let retry_pct = total_retries as f64 / denom * 100.0;
    let torn_note = if torn > 0 {
        format!(", TORN={torn}!")
    } else {
        String::new()
    };
    let mut res = from_samples(
        SUITE,
        "audio_consumed_seqlock_contended",
        Unit::Ns.label(),
        &samples,
        used,
    )
    .with_notes(format!(
        "{total_reads} reads, {total_retries} retries ({retry_pct:.2}%, max {max_retries}), {writer_writes} writes{torn_note}",
    ));
    res.allocs_per_op = used.allocs as f64 / denom;
    res.bytes_per_op = used.bytes as f64 / denom;
    res
}

fn bench_analyzer_update(cfg: &Config, bass_only: bool) -> MicroBenchResult {
    const WARMUP: usize = 64;
    const CALLS: usize = 2_000;
    const FEED_SAMPLES: usize = 768; // 16 ms at 48 kHz (60 Hz UI frame)

    let tap = Arc::new(VisualizerTap::new());
    let prefill = make_mono_signal(SNAPSHOT_LEN * 2, cfg.seed.wrapping_add(30), 0.6);
    tap.write_mono(&prefill);
    let feed = make_mono_signal(FEED_SAMPLES, cfg.seed.wrapping_add(31), 0.6);

    let mut analyzer = Analyzer::new(Arc::clone(&tap));
    let dt = Duration::from_millis(16);

    for _ in 0..WARMUP {
        tap.write_mono(&feed);
        if bass_only {
            analyzer.update_bass_only_with_dt(dt);
        } else {
            analyzer.update_with_dt(dt);
        }
    }

    let mut samples = Vec::with_capacity(CALLS);
    let before = Snapshot::now();
    for _ in 0..CALLS {
        // Advance tap outside the timer so every call sees fresh audio and runs the FFT.
        tap.write_mono(&feed);
        let t = Instant::now();
        if bass_only {
            analyzer.update_bass_only_with_dt(dt);
        } else {
            analyzer.update_with_dt(dt);
        }
        samples.push(Unit::Us.of(t.elapsed()));
        black_box(analyzer.bass_energy());
        if !bass_only {
            black_box(analyzer.bands());
        }
    }
    let used = before.until(Snapshot::now());

    let (name, notes) = if bass_only {
        (
            "audio_analyzer_update_bass_only",
            "4096-pt RealFFT + 20-150Hz bass only, 48kHz",
        )
    } else {
        (
            "audio_analyzer_update_full",
            "4096-pt RealFFT + 64 log bands + bass, 48kHz",
        )
    };
    from_samples(SUITE, name, "us/call", &samples, used).with_notes(notes)
}
