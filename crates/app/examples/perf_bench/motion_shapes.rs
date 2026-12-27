//! Suite 2: `nikgob-motion` and `nikgob-shapes` micro-benchmarks.
//!
//! Measures closed-form spring solves (all three damping branches), active
//! scalar and RGBA4 `Animated` evaluations, cold `Morph::new`, per-frame
//! `Morph::as_cubics`, dynamic vs cached shape mesh tessellation, and ring
//! stroke flattening.

use std::hint::black_box;

use egui::{Color32, Rect, Stroke, TextureId, pos2, vec2};
use nikgob_motion::{Animated, Spring, tokens};
use nikgob_shapes::{MaterialShape, Morph, paint};

use crate::stats::{Config, MicroBenchResult, Unit, micro};

const SUITE: &str = "motion_shapes";
const WARMUP: usize = 5;
const BATCHES: usize = 50;

pub fn run(cfg: &Config) -> Vec<MicroBenchResult> {
    let mut out = Vec::new();

    // 1. Spring::solve — underdamped (EXPRESSIVE_FAST_SPATIAL, z = 0.6).
    let name = "motion_spring_solve_underdamped";
    if cfg.wants(name) {
        let spring = tokens::EXPRESSIVE_FAST_SPATIAL;
        let mut step = 0u32;
        out.push(
            micro(SUITE, name, Unit::Ns, WARMUP, BATCHES, 50_000, || {
                let t = 0.01 + (step & 63) as f32 * 0.008;
                step = step.wrapping_add(1);
                black_box(spring.solve(black_box(1.0), black_box(0.5), black_box(t)));
            })
            .with_notes("z=0.6 k=800 sin_cos+exp"),
        );
    }

    // 2. Spring::solve — critically damped (DEFAULT_EFFECTS, z = 1.0).
    let name = "motion_spring_solve_critical";
    if cfg.wants(name) {
        let spring = tokens::DEFAULT_EFFECTS;
        let mut step = 0u32;
        out.push(
            micro(SUITE, name, Unit::Ns, WARMUP, BATCHES, 50_000, || {
                let t = 0.01 + (step & 63) as f32 * 0.005;
                step = step.wrapping_add(1);
                black_box(spring.solve(black_box(1.0), black_box(0.5), black_box(t)));
            })
            .with_notes("z=1.0 k=1600 critical"),
        );
    }

    // 3. Spring::solve — overdamped (z = 1.5, k = 300.0).
    let name = "motion_spring_solve_overdamped";
    if cfg.wants(name) {
        let spring = Spring::new(1.5, 300.0);
        let mut step = 0u32;
        out.push(
            micro(SUITE, name, Unit::Ns, WARMUP, BATCHES, 50_000, || {
                let t = 0.01 + (step & 63) as f32 * 0.01;
                step = step.wrapping_add(1);
                black_box(spring.solve(black_box(1.0), black_box(0.5), black_box(t)));
            })
            .with_notes("z=1.5 k=300 two-exp"),
        );
    }

    // 4. Animated::<f32>::value_and_settled(t) while actively moving.
    let name = "motion_animated_f32_active";
    if cfg.wants(name) {
        let mut anim = Animated::new(0.0_f32, tokens::EXPRESSIVE_DEFAULT_SPATIAL);
        anim.set_target(1.0, 0.0);
        let mut step = 0u32;
        out.push(
            micro(SUITE, name, Unit::Ns, WARMUP, BATCHES, 50_000, || {
                let now = 0.01 + f64::from(step & 31) * 0.005;
                step = step.wrapping_add(1);
                black_box(anim.value_and_settled(black_box(now)));
            })
            .with_notes("active scalar spring"),
        );
    }

    // 5. Animated::<[f32; 4]>::value_and_settled(t) while actively moving.
    let name = "motion_animated_rgba4_active";
    if cfg.wants(name) {
        let mut anim = Animated::new([0.10_f32, 0.20, 0.30, 1.0], tokens::SLOW_EFFECTS)
            .with_threshold(0.001);
        anim.set_target([0.92, 0.74, 0.41, 1.0], 0.0);
        let mut step = 0u32;
        out.push(
            micro(SUITE, name, Unit::Ns, WARMUP, BATCHES, 20_000, || {
                let now = 0.01 + f64::from(step & 31) * 0.005;
                step = step.wrapping_add(1);
                black_box(anim.value_and_settled(black_box(now)));
            })
            .with_notes("4-channel color spring"),
        );
    }

    // Pre-warm static unit-square polygons once before measuring morph/paint ops.
    let p_cookie9 = MaterialShape::Cookie9Sided.polygon();
    let p_sunny = MaterialShape::Sunny.polygon();
    let p_clover8 = MaterialShape::Clover8Leaf.polygon();
    let p_burst = MaterialShape::Burst.polygon();

    // 6. Morph::new — complex polygon pairs (Cookie9Sided->Sunny, Clover8Leaf->Burst).
    let name = "shapes_morph_new_complex";
    if cfg.wants(name) {
        let mut step = 0u32;
        out.push(
            micro(SUITE, name, Unit::Ns, WARMUP, BATCHES, 500, || {
                let (a, b) = if step & 1 == 0 {
                    (p_cookie9, p_sunny)
                } else {
                    (p_clover8, p_burst)
                };
                step = step.wrapping_add(1);
                black_box(Morph::new(black_box(a), black_box(b)));
            })
            .with_notes("Cookie9->Sunny & Clover8->Burst"),
        );
    }

    let morph_c9_sun = Morph::new(p_cookie9, p_sunny);

    // 7. Morph::as_cubics(progress) across 64 progress steps.
    let name = "shapes_morph_as_cubics";
    if cfg.wants(name) {
        let mut step = 0u32;
        out.push(
            micro(SUITE, name, Unit::Ns, WARMUP, BATCHES, 5_000, || {
                let progress = (step & 63) as f32 / 63.0;
                step = step.wrapping_add(1);
                black_box(morph_c9_sun.as_cubics(black_box(progress)));
            })
            .with_notes("64 progress steps"),
        );
    }

    // Owned morphed cubics (never matches the static MaterialShape pointer cache).
    let morphed_cubics = morph_c9_sun.as_cubics(0.5);
    let cover_rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(420.0, 420.0));
    let ring_rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(460.0, 460.0));
    let opts_1x = paint::FillOptions::for_ppp(1.0);
    let fill_color = Color32::from_rgb(0x67, 0x50, 0xA4);

    // 8. paint::fill_mesh — dynamic uncached flatten + ear-clipping + feather.
    let name = "shapes_fill_mesh_dynamic";
    if cfg.wants(name) {
        let mut step = 0u32;
        out.push(
            micro(SUITE, name, Unit::Ns, WARMUP, BATCHES, 500, || {
                let rot = (step & 63) as f32 * 0.05;
                step = step.wrapping_add(1);
                black_box(paint::fill_mesh(
                    black_box(&morphed_cubics),
                    black_box(cover_rect),
                    black_box(rot),
                    fill_color,
                    &opts_1x,
                ));
            })
            .with_notes("420x420 dynamic ear-clip+AA"),
        );
    }

    // 9. paint::texture_mesh — dynamic cover clip mesh + cover_bounds + UVs.
    let name = "shapes_texture_mesh_dynamic";
    if cfg.wants(name) {
        let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        let tex = TextureId::Managed(1);
        let mut step = 0u32;
        out.push(
            micro(SUITE, name, Unit::Ns, WARMUP, BATCHES, 500, || {
                let rot = (step & 63) as f32 * 0.05;
                step = step.wrapping_add(1);
                black_box(paint::texture_mesh(
                    black_box(&morphed_cubics),
                    black_box(cover_rect),
                    black_box(rot),
                    tex,
                    uv,
                    Color32::WHITE,
                    &opts_1x,
                ));
            })
            .with_notes("420x420 dynamic UV+AA"),
        );
    }

    // 10. paint::fill_material_mesh — static cached O(N) transform baseline.
    let name = "shapes_fill_material_mesh_cached";
    if cfg.wants(name) {
        let mut step = 0u32;
        out.push(
            micro(SUITE, name, Unit::Ns, WARMUP, BATCHES, 5_000, || {
                let rot = (step & 63) as f32 * 0.05;
                step = step.wrapping_add(1);
                black_box(paint::fill_material_mesh(
                    black_box(MaterialShape::Cookie9Sided),
                    black_box(cover_rect),
                    black_box(rot),
                    fill_color,
                    &opts_1x,
                ));
            })
            .with_notes("420x420 cached O(N)"),
        );
    }

    // 11. paint::outline_shape — ring stroke path flattening.
    let name = "shapes_outline_shape";
    if cfg.wants(name) {
        let stroke = Stroke::new(2.0, Color32::WHITE);
        let mut step = 0u32;
        out.push(
            micro(SUITE, name, Unit::Ns, WARMUP, BATCHES, 2_000, || {
                let rot = (step & 63) as f32 * 0.05;
                step = step.wrapping_add(1);
                let _ = black_box(paint::outline_shape(
                    black_box(&morphed_cubics),
                    black_box(ring_rect),
                    black_box(rot),
                    opts_1x.tolerance,
                    stroke,
                ));
            })
            .with_notes("460x460 stroke path"),
        );
    }

    out
}
