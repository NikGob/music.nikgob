//! Single-line scrolling marquee text with smooth per-vertex alpha fade at
//! clipped horizontal edges. Because the fade is applied directly to the
//! glyph mesh vertices, it blends seamlessly over arbitrary backgrounds and
//! gradients without opaque overlay masks.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::Duration;

use egui::{Color32, Galley, Id, Pos2, Rect, Ui, pos2, text::TextWrapping};

use crate::{Theme, TypeStyle, components::anim};

/// Initial hold at the start before the line begins scrolling (seconds).
pub const HOLD_START: f32 = 2.0;
/// Steady scroll speed during the seamless circular loop (dp/s).
const SPEED: f32 = 36.0;
/// Gap between the end of the title and the wrapped copy gliding in behind it (dp).
pub const LOOP_GAP: f32 = 48.0;
/// Smooth acceleration/deceleration ramp at the start and end of each loop (seconds).
const RAMP_S: f32 = 0.45;
/// Legacy hold at the end for [`offset`] callers (seconds).
const HOLD_END: f32 = 1.4;
/// Legacy return speed for [`offset`] callers (dp/s).
const RETURN_SPEED: f32 = 135.0;
/// Width of the soft alpha fade at a clipped horizontal edge (dp).
const EDGE_FADE: f32 = 26.0;

fn smoothstep(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn fade_width(over: f32, width: f32) -> f32 {
    if over > 0.5 {
        EDGE_FADE.min(12.0 + over * 2.5).min(width * 0.35)
    } else {
        0.0
    }
}

/// Horizontal scroll offset for a seamless circular marquee loop whose repeat
/// period is `span` dp (`full_width + LOOP_GAP`): holds cleanly at 0 for
/// [`HOLD_START`], smoothly accelerates to [`SPEED`], glides continuously, and
/// eases back to rest right as the wrapped copy lands on 0.
pub fn loop_offset(elapsed: f64, span: f32) -> f32 {
    use std::f32::consts::PI;
    if span <= 0.5 || !elapsed.is_finite() || elapsed <= 0.0 {
        return 0.0;
    }
    let r = RAMP_S.min(span / SPEED);
    let travel = span / SPEED + r;
    let cycle = f64::from(HOLD_START + travel);
    let t = elapsed.rem_euclid(cycle) as f32;
    if t < HOLD_START {
        return 0.0;
    }
    let u = t - HOLD_START;
    if u < r {
        SPEED * 0.5 * (u - (r / PI) * (PI * u / r).sin())
    } else if u <= travel - r {
        0.5 * SPEED * r + SPEED * (u - r)
    } else {
        let s = (travel - u).max(0.0);
        (span - SPEED * 0.5 * (s - (r / PI) * (PI * s / r))).clamp(0.0, span)
    }
}

/// While the circular marquee holds still at the start of its cycle, how long
/// it stays there (seconds); `None` while gliding so idle holds cost no
/// repaints while motion runs at full display refresh rate.
fn loop_hold_remaining(elapsed: f64, span: f32) -> Option<f64> {
    if span <= 0.5 || !elapsed.is_finite() || elapsed < 0.0 {
        return None;
    }
    let hold = f64::from(HOLD_START);
    if elapsed == 0.0 {
        return Some(hold);
    }
    let r = RAMP_S.min(span / SPEED);
    let travel = f64::from(span / SPEED + r);
    let t = elapsed.rem_euclid(hold + travel);
    (t < hold).then_some(hold - t)
}

/// Horizontal scroll offset for a marquee line overflowing its viewport by
/// `overflow` dp (back-and-forth profile kept for compatibility callers).
pub fn offset(elapsed: f64, overflow: f32) -> f32 {
    if overflow <= 0.5 || !elapsed.is_finite() || elapsed <= 0.0 {
        return 0.0;
    }
    let travel = overflow / 34.0;
    let back = overflow / RETURN_SPEED;
    let cycle = f64::from(HOLD_START + travel + HOLD_END + back);
    let t = elapsed.rem_euclid(cycle) as f32;
    if t < HOLD_START {
        0.0
    } else if t < HOLD_START + travel {
        (t - HOLD_START) * 34.0
    } else if t < HOLD_START + travel + HOLD_END {
        overflow
    } else {
        (overflow - (t - HOLD_START - travel - HOLD_END) * RETURN_SPEED).max(0.0)
    }
}

fn vertex_between(a: &egui::epaint::Vertex, b: &egui::epaint::Vertex, t: f32) -> egui::epaint::Vertex {
    let c = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * t).round().clamp(0.0, 255.0) as u8;
    let (ca, cb) = (a.color, b.color);
    egui::epaint::Vertex {
        pos: a.pos + (b.pos - a.pos) * t,
        uv: a.uv + (b.uv - a.uv) * t,
        color: Color32::from_rgba_premultiplied(
            c(ca.r(), cb.r()),
            c(ca.g(), cb.g()),
            c(ca.b(), cb.b()),
            c(ca.a(), cb.a()),
        ),
    }
}

fn clip_poly_x(poly: &[egui::epaint::Vertex], at: f32, keep_left: bool) -> Vec<egui::epaint::Vertex> {
    let inside = |x: f32| if keep_left { x <= at } else { x >= at };
    let mut out = Vec::with_capacity(poly.len() + 2);
    for (k, a) in poly.iter().enumerate() {
        let b = &poly[(k + 1) % poly.len()];
        let (ia, ib) = (inside(a.pos.x), inside(b.pos.x));
        if ia {
            out.push(*a);
        }
        if ia != ib {
            let denom = b.pos.x - a.pos.x;
            let t = if denom.abs() > 1e-6 { ((at - a.pos.x) / denom).clamp(0.0, 1.0) } else { 0.0 };
            let mut v = vertex_between(a, b, t);
            v.pos.x = at;
            out.push(v);
        }
    }
    out
}

fn push_poly(mesh: &mut egui::epaint::Mesh, poly: &[egui::epaint::Vertex]) {
    if poly.len() < 3 {
        return;
    }
    let first = mesh.vertices.len() as u32;
    mesh.vertices.extend(poly.iter().copied());
    for k in 1..poly.len() as u32 - 1 {
        mesh.indices.extend([first, first + k, first + k + 1]);
    }
}

/// Clips `mesh` horizontally to `lo..=hi` and splits triangles crossing the
/// inner fade boundaries (`fade_in_l`, `fade_in_r`) so wide glyphs interpolate
/// alpha smoothly across the fade band with zero hard cutoff.
fn cut_mesh_x(mesh: &mut egui::epaint::Mesh, lo: f32, hi: f32, fade_in_l: Option<f32>, fade_in_r: Option<f32>) {
    let old = std::mem::take(&mut mesh.vertices);
    let indices = std::mem::take(&mut mesh.indices);
    mesh.vertices.reserve(old.len());
    mesh.indices.reserve(indices.len());
    let mut split_cuts = [None, None];
    let mut n_cuts = 0;
    if let Some(x) = fade_in_l
        && x > lo + 0.5
        && x < hi - 0.5
    {
        split_cuts[n_cuts] = Some(x);
        n_cuts += 1;
    }
    if let Some(x) = fade_in_r
        && x > lo + 0.5
        && x < hi - 0.5
    {
        split_cuts[n_cuts] = Some(x);
        n_cuts += 1;
    }

    let inner_lo = fade_in_l.filter(|&x| x > lo + 0.5 && x < hi - 0.5).unwrap_or(lo);
    let inner_hi = fade_in_r.filter(|&x| x > lo + 0.5 && x < hi - 0.5).unwrap_or(hi);
    for t in indices.chunks_exact(3) {
        let tri = [old[t[0] as usize], old[t[1] as usize], old[t[2] as usize]];
        let xs = tri.map(|v| v.pos.x);
        if xs.iter().all(|&x| x <= lo) || xs.iter().all(|&x| x >= hi) {
            continue;
        }
        // Fast path: interior glyphs inside the crisp middle region need zero
        // polygon clipping or temporary heap allocations.
        if xs.iter().all(|&x| x >= inner_lo && x <= inner_hi) {
            let first = mesh.vertices.len() as u32;
            mesh.vertices.extend_from_slice(&tri);
            mesh.indices.extend_from_slice(&[first, first + 1, first + 2]);
            continue;
        }
        let mut pieces: Vec<Vec<egui::epaint::Vertex>> = if xs.iter().all(|&x| (lo..=hi).contains(&x)) {
            vec![tri.to_vec()]
        } else {
            let poly = clip_poly_x(&clip_poly_x(&tri, lo, false), hi, true);
            if poly.len() < 3 {
                continue;
            }
            vec![poly]
        };
        for cut in split_cuts[..n_cuts].iter().flatten().copied() {
            let mut next = Vec::with_capacity(pieces.len());
            for poly in pieces {
                let min_x = poly.iter().map(|v| v.pos.x).fold(f32::INFINITY, f32::min);
                let max_x = poly.iter().map(|v| v.pos.x).fold(f32::NEG_INFINITY, f32::max);
                if min_x < cut && max_x > cut {
                    let left = clip_poly_x(&poly, cut, true);
                    let right = clip_poly_x(&poly, cut, false);
                    if left.len() >= 3 {
                        next.push(left);
                    }
                    if right.len() >= 3 {
                        next.push(right);
                    }
                } else {
                    next.push(poly);
                }
            }
            pieces = next;
        }
        for poly in pieces {
            push_poly(mesh, &poly);
        }
    }
}

/// Returns a copy of `galley` (drawn at `pos`) horizontally clipped to
/// `[clip_left, clip_right]` with smooth vertex-alpha fades of `left_fade`
/// and `right_fade` dp at the respective edges.
pub fn fade_galley_x(
    galley: &Galley,
    pos: Pos2,
    color: Color32,
    clip_left: f32,
    clip_right: f32,
    left_fade: f32,
    right_fade: f32,
) -> Arc<Galley> {
    let mut out = galley.clone();
    let width = (clip_right - clip_left).max(1.0);
    let lf = left_fade.max(0.0).min(width * 0.45);
    let rf = right_fade.max(0.0).min(width * 0.45);
    for placed in &mut out.rows {
        let base_x = pos.x + placed.pos.x;
        let mut row = (*placed.row).clone();
        let glyphs = row.visuals.glyph_vertex_range.clone();
        let whole = glyphs.start == 0 && glyphs.end == row.visuals.mesh.vertices.len();
        let mesh = &mut row.visuals.mesh;
        for v in &mut mesh.vertices[glyphs.clone()] {
            v.color = color;
        }
        let (lo, hi) = (clip_left - base_x, clip_right - base_x);
        if whole {
            let fade_in_l = (lf > 0.5).then_some(lo + lf);
            let fade_in_r = (rf > 0.5).then_some(hi - rf);
            let touches = mesh.vertices.iter().any(|v| {
                v.pos.x < lo + lf || v.pos.x > hi - rf
            });
            if touches {
                cut_mesh_x(mesh, lo, hi, fade_in_l, fade_in_r);
                row.visuals.glyph_vertex_range = 0..mesh.vertices.len();
            }
        }
        for v in &mut mesh.vertices[row.visuals.glyph_vertex_range.clone()] {
            let sx = base_x + v.pos.x;
            let al = if lf > 0.5 { smoothstep((sx - clip_left) / lf).powf(1.5) } else { 1.0 };
            let ar = if rf > 0.5 { smoothstep((clip_right - sx) / rf).powf(1.5) } else { 1.0 };
            let a = al.min(ar);
            if a < 0.999 {
                v.color = v.color.gamma_multiply(a);
            }
        }
        placed.row = Arc::new(row);
    }
    Arc::new(out)
}

/// Paints `text` on one line at `at` within `max_w`, clipped to `clip_x`
/// (defaults to `(at.x, at.x + max_w)` when `None`). When wider than `max_w`
/// and reduced motion is off, scrolls horizontally with a ~2 s initial hold
/// and smooth edge fades at any clipped side.
///
/// Returns the painted visible width (capped at `max_w`).
#[allow(clippy::too_many_arguments)]
pub fn paint_clipped(
    ui: &Ui,
    at: Pos2,
    id: Id,
    text: impl Into<String>,
    style: TypeStyle,
    color: Color32,
    max_w: f32,
    clip_x: Option<(f32, f32)>,
) -> f32 {
    paint_clipped_moving(ui, at, id, text, style, color, max_w, clip_x, true)
}

/// Like [`paint_clipped`], but a line that is not `moving` (paused, or a
/// still stage preview) is drawn at rest with no repaints at all.
#[allow(clippy::too_many_arguments)]
pub fn paint_clipped_moving(
    ui: &Ui,
    at: Pos2,
    id: Id,
    text: impl Into<String>,
    style: TypeStyle,
    color: Color32,
    max_w: f32,
    clip_x: Option<(f32, f32)>,
    moving: bool,
) -> f32 {
    let text = text.into();
    let max_w = max_w.max(1.0);
    let ctx = ui.ctx();
    let (clip_l, clip_r) = clip_x.unwrap_or((at.x, at.x + max_w));
    let reduced = Theme::get(ctx).reduced_motion;

    let mut job = style.job(text.clone(), color);
    job.wrap = if reduced {
        TextWrapping { max_width: max_w, max_rows: 1, break_anywhere: true, overflow_character: Some('…') }
    } else {
        TextWrapping { max_width: f32::INFINITY, max_rows: 1, break_anywhere: false, overflow_character: None }
    };
    let full = crate::typography::layout(ui.painter(), job);
    let full_w = full.size().x;
    let h = full.size().y.max(style.line_height) + 4.0;
    let clip_rect = Rect::from_min_max(pos2(clip_l, at.y - 2.0), pos2(clip_r, at.y + h)).intersect(ui.clip_rect());

    let clip_w = (clip_r - clip_l).max(1.0);
    if reduced || !moving || full_w <= max_w + 0.5 {
        let left_over = (clip_l - at.x).max(0.0);
        let right_over = (at.x + full_w - clip_r).max(0.0);
        let lf = fade_width(left_over, clip_w);
        let rf = fade_width(right_over, clip_w);
        if lf > 0.5 || rf > 0.5 {
            let faded = fade_galley_x(&full, at, color, clip_l, clip_r, lf, rf);
            ui.painter().with_clip_rect(clip_rect).galley(at, faded, color);
        } else {
            ui.painter().with_clip_rect(clip_rect).galley(at, full, color);
        }
        return full_w.min(max_w);
    }

    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    let sig = hasher.finish();
    let now = anim::now(ctx);
    let key = id.with("marquee");
    let t0 = ctx.data_mut(|d| {
        let state = d.get_temp::<(u64, f64)>(key);
        match state {
            Some((prev, start)) if prev == sig => start,
            _ => {
                d.insert_temp(key, (sig, now));
                now
            }
        }
    });
    // Seamless circular loop: after holding at the start, glides smoothly left
    // with a wrapped second copy following `LOOP_GAP` dp behind so it lands
    // directly back on `at.x` with zero snap-back or rewind jump.
    let span = full_w + LOOP_GAP;
    let t = (now - t0).max(0.0);
    let dx = loop_offset(t, span);
    let clipped = ui.painter().with_clip_rect(clip_rect);
    let paint_copy = |copy_x: f32| {
        if copy_x + full_w <= clip_l || copy_x >= clip_r {
            return;
        }
        let draw_at = pos2(copy_x, at.y);
        let left_over = (clip_l - copy_x).max(0.0);
        let right_over = (copy_x + full_w - clip_r).max(0.0);
        let lf = fade_width(left_over, clip_w);
        let rf = fade_width(right_over, clip_w);
        // Off the pixel grid while it glides: whole pixels make it step.
        if lf > 0.5 || rf > 0.5 || left_over > 0.5 || right_over > 0.5 {
            let faded = fade_galley_x(&full, draw_at, color, clip_l, clip_r, lf, rf);
            let (pos, g) = super::paint::afloat(&clipped, draw_at, &faded);
            clipped.galley(pos, g, color);
        } else {
            let (pos, g) = super::paint::afloat(&clipped, draw_at, &full);
            clipped.galley(pos, g, color);
        }
    };
    paint_copy(at.x - dx);
    if dx > 0.5 {
        paint_copy(at.x - dx + span);
    }
    // While holding still at the start of the loop, sleep until motion resumes;
    // while gliding, cap passive background wake cadence to 60 Hz (sub-pixel smooth
    // via `afloat` without forcing 144-240 Hz full-window redraws on idle screens).
    match loop_hold_remaining(t, span) {
        Some(rem) if rem > 0.016 => ctx.request_repaint_after(Duration::from_secs_f64(rem)),
        _ => ctx.request_repaint_after(Duration::from_millis(16)),
    }
    max_w
}

/// Paints `text` on one line inside `max_w` with soft-edge marquee scrolling
/// when it overflows. Returns the visible width (capped at `max_w`).
pub fn paint(
    ui: &Ui,
    at: Pos2,
    id: Id,
    text: impl Into<String>,
    style: TypeStyle,
    color: Color32,
    max_w: f32,
) -> f32 {
    paint_clipped(ui, at, id, text, style, color, max_w, None)
}

/// Like [`paint`], but a line that is not `moving` (paused, or a still stage
/// preview) is drawn at rest with no repaints at all.
pub fn paint_moving(
    ui: &Ui,
    at: Pos2,
    id: Id,
    text: impl Into<String>,
    style: TypeStyle,
    color: Color32,
    max_w: f32,
    moving: bool,
) -> f32 {
    paint_clipped_moving(ui, at, id, text, style, color, max_w, None, moving)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marquee_holds_two_seconds_scrolls_and_returns() {
        assert_eq!(offset(0.0, 80.0), 0.0);
        assert_eq!(offset(1.9, 80.0), 0.0);
        assert_eq!(offset(10.0, 0.0), 0.0);
        let mid = offset(2.6, 100.0);
        assert!(mid > 10.0 && mid < 100.0, "mid={mid}");
        assert_eq!(offset(5.2, 100.0), 100.0);
        let back = offset(6.6, 100.0);
        assert!(back < 100.0, "back={back}");
    }

    #[test]
    fn circular_marquee_holds_glides_smoothly_and_loops_seamlessly() {
        let span = 240.0;
        assert_eq!(loop_offset(0.0, span), 0.0);
        assert_eq!(loop_offset(1.9, span), 0.0);
        assert_eq!(loop_offset(10.0, 0.0), 0.0);
        // Smooth monotonic glide across the travel window.
        let a = loop_offset(2.2, span);
        let b = loop_offset(4.0, span);
        let c = loop_offset(7.0, span);
        assert!(a > 0.0 && a < b && b < c && c < span, "a={a} b={b} c={c}");
        // Right after completing one full cycle, resets cleanly to 0 for the next hold.
        let travel = f64::from(span / SPEED + RAMP_S);
        let next_hold = loop_offset(f64::from(HOLD_START) + travel + 0.2, span);
        assert_eq!(next_hold, 0.0);
    }

    #[test]
    fn a_still_hold_waits_it_out_instead_of_repainting() {
        let span = 240.0;
        assert_eq!(loop_hold_remaining(0.0, span), Some(2.0), "start hold waits the full 2 s");
        let rem = loop_hold_remaining(0.5, span).unwrap();
        assert!((rem - 1.5).abs() < 1e-9, "rem={rem}");
        assert!(loop_hold_remaining(3.0, span).is_none(), "gliding continuously");
        // After wrapping back to start, enters the hold again.
        let travel = f64::from(span / SPEED + RAMP_S);
        let rem2 = loop_hold_remaining(2.0 + travel + 0.4, span).unwrap();
        assert!((rem2 - 1.6).abs() < 1e-6, "rem2={rem2}");
        // No span: no cycle at all.
        assert_eq!(loop_hold_remaining(1.0, 0.0), None);
    }

    #[test]
    fn a_gliding_title_keeps_its_place_between_pixels() {
        // egui puts a galley on a whole pixel; a title 0.37 px further on
        // must still be drawn 0.37 px further on, not where it was.
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        crate::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        Theme::default().install(&ctx);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let g = ui.painter().layout_no_wrap("Title".to_owned(), crate::TypeRole::TitleSmall.font_id(), Color32::WHITE);
            let at = pos2(10.37, 4.0);
            let (pos, moved) = crate::components::paint::afloat(ui.painter(), at, &g);
            assert_eq!(pos, pos2(10.0, 4.0), "the galley sits on a whole pixel");
            let shift = moved.rows[0].pos.x - g.rows[0].pos.x;
            assert!((shift - 0.37).abs() < 1e-4, "its rows carry the rest: {shift}");
            assert!((pos.x + moved.rows[0].pos.x - (at.x + g.rows[0].pos.x)).abs() < 1e-4);
        });
        out.textures_delta.clear();
    }

    #[test]
    fn fade_galley_x_clips_and_fades_vertices_at_edges() {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        crate::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        Theme::default().install(&ctx);
        let mut checked = false;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let style = crate::TypeRole::TitleSmall.emphasized();
            let mut job = egui::text::LayoutJob::single_section(
                "A very long track title that definitely overflows the mini player viewport".to_owned(),
                style.text_format(Color32::WHITE),
            );
            job.wrap = TextWrapping { max_width: f32::INFINITY, max_rows: 1, break_anywhere: false, overflow_character: None };
            let g = ui.painter().layout_job(job);
            let pos = pos2(-40.0, 0.0);
            let faded = fade_galley_x(&g, pos, Color32::WHITE, 0.0, 120.0, 18.0, 18.0);
            let verts: Vec<_> = faded.rows.iter().flat_map(|r| r.row.visuals.mesh.vertices.iter().map(|v| (pos.x + r.pos.x + v.pos.x, v.color.a()))).collect();
            assert!(!verts.is_empty());
            // Every remaining vertex stays inside [0, 120].
            assert!(verts.iter().all(|&(x, _)| x >= -0.01 && x <= 120.01), "vertices leaked outside clip");
            // Vertices near edges have faded alpha while middle vertices stay opaque.
            assert!(verts.iter().any(|&(x, a)| x < 10.0 && a < 200), "left edge should fade");
            assert!(verts.iter().any(|&(x, a)| x > 110.0 && a < 200), "right edge should fade");
            assert!(verts.iter().any(|&(x, a)| (30.0..=90.0).contains(&x) && a == 255), "middle stays crisp");
            checked = true;
        });
        out.textures_delta.clear();
        assert!(checked);
    }
}
