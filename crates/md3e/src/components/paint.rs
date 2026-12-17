//! Container painting with fractional corner radii, state layers and focus
//! rings. egui's `CornerRadius` is whole points; springs morph radii in
//! fractions, so containers are drawn as convex paths instead.

use std::f32::consts::FRAC_PI_2;

use egui::{
    Color32, Mesh, Painter, Pos2, Rect, Shape, Stroke, StrokeKind, TextureId, Vec2,
    epaint::{PathShape, RectShape, Vertex},
    pos2, vec2,
};

use crate::tokens::{Elevation, focus};

/// Per-corner radii: north-west, north-east, south-east, south-west.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Radii(pub [f32; 4]);

impl Radii {
    pub const fn all(r: f32) -> Self {
        Self([r; 4])
    }

    /// Leading (left) corners `l`, trailing (right) corners `r`.
    pub const fn sides(l: f32, r: f32) -> Self {
        Self([l, r, r, l])
    }

    pub const fn top(r: f32) -> Self {
        Self([r, r, 0.0, 0.0])
    }

    /// Each radius clamped to half the shorter side.
    pub fn clamped(self, rect: Rect) -> Self {
        let max = (rect.width().min(rect.height()) * 0.5).max(0.0);
        Self(self.0.map(|r| r.clamp(0.0, max)))
    }

    pub fn shrink(self, by: f32) -> Self {
        Self(self.0.map(|r| (r - by).max(0.0)))
    }

    pub fn expand(self, by: f32) -> Self {
        Self(self.0.map(|r| r + by))
    }

    pub fn lerp(self, other: Self, t: f32) -> Self {
        let mut o = [0.0; 4];
        for (i, v) in o.iter_mut().enumerate() {
            *v = self.0[i] + (other.0[i] - self.0[i]) * t;
        }
        Self(o)
    }

    fn whole_points(self) -> egui::CornerRadius {
        let c = |r: f32| r.round().clamp(0.0, 255.0) as u8;
        egui::CornerRadius {
            nw: c(self.0[0]),
            ne: c(self.0[1]),
            se: c(self.0[2]),
            sw: c(self.0[3]),
        }
    }
}

impl From<f32> for Radii {
    fn from(r: f32) -> Self {
        Self::all(r)
    }
}

/// The outline of a rounded rectangle, clockwise from the top-left arc.
pub fn rounded_rect_points(rect: Rect, radii: Radii) -> Vec<Pos2> {
    let r = radii.clamped(rect).0;
    let centers = [
        (pos2(rect.left() + r[0], rect.top() + r[0]), r[0], 2.0 * FRAC_PI_2),
        (pos2(rect.right() - r[1], rect.top() + r[1]), r[1], 3.0 * FRAC_PI_2),
        (pos2(rect.right() - r[2], rect.bottom() - r[2]), r[2], 0.0),
        (pos2(rect.left() + r[3], rect.bottom() - r[3]), r[3], FRAC_PI_2),
    ];
    let mut pts = Vec::with_capacity(64);
    for (c, radius, start) in centers {
        if radius < 0.25 {
            pts.push(c);
            continue;
        }
        // About one segment per 2 px of arc, at least 3.
        let n = ((radius * FRAC_PI_2) / 2.0).ceil().clamp(3.0, 24.0) as usize;
        for i in 0..=n {
            let a = start + FRAC_PI_2 * i as f32 / n as f32;
            pts.push(c + radius * egui::vec2(a.cos(), a.sin()));
        }
    }
    // On a pill the arcs meet in one point; egui's tessellator turns
    // duplicate vertices into broken normals, so drop them.
    pts.dedup_by(|a, b| a.distance_sq(*b) < 1e-4);
    if pts.len() > 1 && pts[0].distance_sq(pts[pts.len() - 1]) < 1e-4 {
        pts.pop();
    }
    pts
}

/// Clips a convex polygon `subject` against a convex polygon `clip`
/// (Sutherland–Hodgman), returning their convex intersection. Works for
/// either winding order of `clip`.
pub fn clip_convex_polygon(subject: &[Pos2], clip: &[Pos2]) -> Vec<Pos2> {
    if subject.len() < 3 || clip.len() < 3 {
        return Vec::new();
    }
    // Positive signed area in screen space (+x right, +y down) means clockwise
    // winding where interior points lie on the +cross side of each edge.
    let area: f32 = (0..clip.len())
        .map(|i| {
            let a = clip[i];
            let b = clip[(i + 1) % clip.len()];
            a.x * b.y - b.x * a.y
        })
        .sum();
    if area.abs() < 1e-6 {
        return Vec::new();
    }
    let sign = if area > 0.0 { 1.0 } else { -1.0 };
    let mut out = subject.to_vec();
    let mut next = Vec::with_capacity(subject.len() + clip.len());
    for i in 0..clip.len() {
        let a = clip[i];
        let b = clip[(i + 1) % clip.len()];
        let edge = b - a;
        if edge.length_sq() < 1e-8 {
            continue;
        }
        next.clear();
        let n = out.len();
        if n < 3 {
            return Vec::new();
        }
        let side = |p: Pos2| sign * (edge.x * (p.y - a.y) - edge.y * (p.x - a.x));
        let mut prev = out[n - 1];
        let mut d_prev = side(prev);
        for &curr in &out {
            let d_curr = side(curr);
            let prev_in = d_prev >= 0.0;
            let curr_in = d_curr >= 0.0;
            if curr_in {
                if !prev_in {
                    let denom = d_prev - d_curr;
                    if denom.abs() > 1e-8 {
                        let t = (d_prev / denom).clamp(0.0, 1.0);
                        next.push(prev + (curr - prev) * t);
                    }
                }
                next.push(curr);
            } else if prev_in {
                let denom = d_prev - d_curr;
                if denom.abs() > 1e-8 {
                    let t = (d_prev / denom).clamp(0.0, 1.0);
                    next.push(prev + (curr - prev) * t);
                }
            }
            prev = curr;
            d_prev = d_curr;
        }
        std::mem::swap(&mut out, &mut next);
    }
    out.dedup_by(|a, b| a.distance_sq(*b) < 1e-4);
    if out.len() > 1 && out[0].distance_sq(out[out.len() - 1]) < 1e-4 {
        out.pop();
    }
    if out.len() < 3 {
        out.clear();
    }
    out
}

/// Paints a filled circle clipped cleanly to the convex polygon `clip` (such
/// as [`rounded_rect_points`]), avoiding square `clip_rect` bleed into the
/// rounded corners of a card or tile.
pub fn circle_in_clip(painter: &Painter, clip: &[Pos2], center: Pos2, radius: f32, fill: Color32) {
    use std::f32::consts::TAU;
    if radius <= 0.0 || fill.a() == 0 || clip.len() < 3 {
        return;
    }
    let steps = ((radius * TAU * 0.25).ceil() as usize).clamp(24, 64);
    let circle: Vec<Pos2> = (0..steps)
        .map(|i| {
            let a = TAU * i as f32 / steps as f32;
            center + vec2(a.cos(), a.sin()) * radius
        })
        .collect();
    let clipped = clip_convex_polygon(&circle, clip);
    if clipped.len() >= 3 {
        painter.add(Shape::Path(PathShape::convex_polygon(clipped, fill, Stroke::NONE)));
    }
}

/// A texture over the convex outline `points` (as [`rounded_rect_points`]
/// gives them): `uv` is the part of the texture that `rect` shows. An edge
/// `soft` says yes to fades over `feather` (half inside, half outside, as
/// the fringe of [`container`]), so a picture cut to a container's own
/// outline ends exactly where the container does; an edge it says no to is
/// hard (the seam between two pictures standing side by side).
pub fn textured_polygon(points: &[Pos2], rect: Rect, uv: Rect, texture: TextureId, feather: f32, soft: &dyn Fn(Pos2, Pos2) -> bool) -> Mesh {
    let mut mesh = Mesh::with_texture(texture);
    let n = points.len();
    if n < 3 {
        return mesh;
    }
    let uv_at = |p: Pos2| {
        let fx = ((p.x - rect.min.x) / rect.width().max(1e-6)).clamp(0.0, 1.0);
        let fy = ((p.y - rect.min.y) / rect.height().max(1e-6)).clamp(0.0, 1.0);
        pos2(uv.min.x + fx * uv.width(), uv.min.y + fy * uv.height())
    };
    // Which side is out.
    let area: f32 = (0..n).map(|i| points[i].x * points[(i + 1) % n].y - points[(i + 1) % n].x * points[i].y).sum();
    let out = if area >= 0.0 { 1.0 } else { -1.0 };
    let normal = |a: Pos2, b: Pos2| -> Vec2 {
        let d = b - a;
        let len = d.length();
        if len <= 0.0 || feather <= 0.0 || !soft(a, b) { Vec2::ZERO } else { vec2(d.y, -d.x) / len * out }
    };
    let half = feather.max(0.0) * 0.5;
    let mut outer: Vec<Pos2> = Vec::with_capacity(n);
    for i in 0..n {
        let (n0, n1) = (normal(points[(i + n - 1) % n], points[i]), normal(points[i], points[(i + 1) % n]));
        // Both edges soft: the miter that moves each by one unit; one: its
        // own normal, along the hard edge.
        let m = n0 + n1;
        let offset = if n0 == Vec2::ZERO || n1 == Vec2::ZERO { m } else { m * (2.0 / m.length_sq().max(0.25)) };
        let inner = points[i] - offset * half;
        mesh.vertices.push(Vertex { pos: inner, uv: uv_at(inner), color: Color32::WHITE });
        outer.push(points[i] + offset * half);
    }
    for p in outer {
        mesh.vertices.push(Vertex { pos: p, uv: uv_at(p), color: Color32::TRANSPARENT });
    }
    let n = n as u32;
    for i in 1..n - 1 {
        mesh.add_triangle(0, i, i + 1);
    }
    if half > 0.0 {
        for i in 0..n {
            let j = (i + 1) % n;
            mesh.add_triangle(i, j, n + j);
            mesh.add_triangle(i, n + j, n + i);
        }
    }
    mesh
}

/// A rounded container, optionally outlined.
pub fn container(painter: &Painter, rect: Rect, radii: Radii, fill: Color32, border: Stroke) {
    container_snapped(painter, rect, radii, fill, border, true);
}

/// [`container`] at its exact place, not moved to whole pixels: for what
/// moves slowly and steadily (a progress bar's played part and handle),
/// whose edge would otherwise jump a pixel at a time.
pub fn container_smooth(painter: &Painter, rect: Rect, radii: Radii, fill: Color32, border: Stroke) {
    container_snapped(painter, rect, radii, fill, border, false);
}

fn container_snapped(painter: &Painter, rect: Rect, radii: Radii, fill: Color32, border: Stroke, snap: bool) {
    if fill.a() == 0 && border.is_empty() {
        return;
    }
    let clamped = radii.clamped(rect).0;
    if clamped.iter().all(|&r| r <= 255.0 && (r - r.round()).abs() <= 0.25) {
        let mut shape = RectShape::new(rect, Radii(clamped).whole_points(), fill, border, StrokeKind::Inside);
        if !snap {
            shape = shape.with_round_to_pixels(false);
        }
        painter.add(Shape::Rect(shape));
        return;
    }
    if border.is_empty() {
        painter.add(Shape::Path(PathShape::convex_polygon(
            rounded_rect_points(rect, radii),
            fill,
            Stroke::NONE,
        )));
    } else {
        if fill.a() > 0 {
            painter.add(Shape::Path(PathShape::convex_polygon(
                rounded_rect_points(rect, radii),
                fill,
                Stroke::NONE,
            )));
        }
        let half = border.width * 0.5;
        let inset = rect.shrink(half);
        if inset.is_positive() {
            painter.add(Shape::Path(PathShape::closed_line(
                rounded_rect_points(inset, radii.shrink(half)),
                border,
            )));
        }
    }
}

/// `galley` to draw at `pos`, kept off the pixel grid: egui puts a galley
/// on a whole pixel, so text that glides slowly (a marquee) steps a pixel
/// at a time, now moving and now still. The galley goes on the whole pixel
/// and its rows carry the rest, which egui adds as it is.
pub fn afloat(painter: &Painter, pos: Pos2, galley: &std::sync::Arc<egui::Galley>) -> (Pos2, std::sync::Arc<egui::Galley>) {
    let ppp = painter.pixels_per_point();
    let whole = pos2((pos.x * ppp).round() / ppp, (pos.y * ppp).round() / ppp);
    let rest = pos - whole;
    if !rest.x.is_finite() || !rest.y.is_finite() || (rest.x * ppp).abs().max((rest.y * ppp).abs()) < 0.02 {
        return (whole, galley.clone());
    }
    let mut out = (**galley).clone();
    for placed in &mut out.rows {
        placed.pos += rest;
    }
    out.mesh_bounds = out.mesh_bounds.translate(rest);
    (whole, std::sync::Arc::new(out))
}

/// The level's two-layer soft shadow (wide ambient bloom + tight downward key
/// shadow, tuned to the active dark/light theme) under a container of this shape.
pub fn shadow(painter: &Painter, rect: Rect, radii: Radii, elevation: Elevation) {
    if elevation == Elevation::Level0 {
        return;
    }
    let dark = crate::Theme::get(painter.ctx()).dark;
    let rounding = radii.clamped(rect).whole_points();
    for layer in elevation.shadow_layers(dark) {
        if layer.color.a() > 0 {
            painter.add(layer.as_shape(rect, rounding));
        }
    }
}

/// The state layer: the content colour over the container at `opacity`.
pub fn state_layer(painter: &Painter, rect: Rect, radii: Radii, content: Color32, opacity: f32) {
    if opacity <= 0.001 {
        return;
    }
    container(
        painter,
        rect,
        radii,
        content.gamma_multiply(opacity),
        Stroke::NONE,
    );
}

/// The 3 dp focus ring, 2 dp outside the container, in `color` (secondary).
pub fn focus_ring(painter: &Painter, rect: Rect, radii: Radii, color: Color32) {
    let offset = focus::RING_OFFSET + focus::RING_WIDTH * 0.5;
    let outer = rect.expand(offset);
    painter.add(Shape::Path(PathShape::closed_line(
        rounded_rect_points(outer, radii.expand(offset)),
        Stroke::new(focus::RING_WIDTH, color),
    )));
}

/// A filled circle at `center` of `radius`, rendered as a single-pass
/// antialiased mesh matching [`ribbon`]'s edge profile (no texture-atlas
/// disc mismatch, no pixel-snapping jump).
pub fn smooth_disc(center: Pos2, radius: f32, color: Color32, feather: f32) -> Shape {
    use std::f32::consts::TAU;
    if radius <= 0.0 || color.a() == 0 {
        return Shape::Noop;
    }
    let feather = feather.max(0.0);
    let width = radius * 2.0;
    let (core, color) = if feather > 0.0 && width < feather {
        (0.0, color.gamma_multiply(width / feather))
    } else {
        ((radius - feather * 0.5).max(0.0), color)
    };
    let rim = core + feather;
    let steps = ((rim * TAU * 0.5).ceil() as usize).clamp(12, 48);
    let mut mesh = Mesh::default();
    mesh.colored_vertex(center, color);
    for i in 0..steps {
        let a = TAU * i as f32 / steps as f32;
        let d = vec2(a.cos(), a.sin());
        mesh.colored_vertex(center + d * core, color);
        mesh.colored_vertex(center + d * rim, Color32::TRANSPARENT);
    }
    for i in 0..steps {
        let j = (i + 1) % steps;
        let (c0, r0) = (1 + 2 * i as u32, 2 + 2 * i as u32);
        let (c1, r1) = (1 + 2 * j as u32, 2 + 2 * j as u32);
        mesh.add_triangle(0, c0, c1);
        mesh.add_triangle(c0, c1, r1);
        mesh.add_triangle(c0, r1, r0);
    }
    Shape::mesh(mesh)
}

/// A stroke `width` wide along `pts`, with round ends (a closed ring when
/// `closed`), rendered as one mesh with a soft rim `feather` wide. Nothing is
/// drawn twice, so caps never show brighter/darker dots or AA-style seams.
pub fn ribbon(pts: &[Pos2], width: f32, closed: bool, color: Color32, feather: f32) -> Shape {
    ribbon_mesh(pts, None, width, closed, color, feather, width * 0.5)
}

/// Like [`ribbon`] (open path), with a round cap at `pts[0]` and a smooth
/// rounded-corner cap of radius `end_radius` (clamped to `0..=width * 0.5`) at
/// the far end `pts[pts.len() - 1]`, seamlessly stitched into one mesh.
pub fn ribbon_with_end_radius(
    pts: &[Pos2],
    width: f32,
    color: Color32,
    feather: f32,
    end_radius: f32,
) -> Shape {
    ribbon_mesh(pts, None, width, false, color, feather, end_radius)
}

/// Like [`ribbon_with_end_radius`], using caller-supplied unit left-normals
/// (`normals.len() == pts.len()`, perpendicular to the tangent via `(-ty, tx)`)
/// so analytic curves keep exact thickness without finite-difference jitter.
pub fn ribbon_with_normals(
    pts: &[Pos2],
    normals: &[Vec2],
    width: f32,
    color: Color32,
    feather: f32,
    end_radius: f32,
) -> Shape {
    let custom = (normals.len() == pts.len()).then_some(normals);
    ribbon_mesh(pts, custom, width, false, color, feather, end_radius)
}

fn ribbon_mesh(
    pts: &[Pos2],
    normals: Option<&[Vec2]>,
    width: f32,
    closed: bool,
    color: Color32,
    feather: f32,
    end_radius: f32,
) -> Shape {
    use std::f32::consts::PI;
    let n = pts.len();
    if n < 2 || width <= 0.0 || color.a() == 0 {
        return Shape::Noop;
    }
    let feather = feather.max(0.0);
    // Thinner than the rim: fainter instead.
    let (core, color) = if feather > 0.0 && width < feather {
        (0.0, color.gamma_multiply(width / feather))
    } else {
        ((width * 0.5 - feather * 0.5).max(0.0), color)
    };
    let rim = core + feather;
    let unit = |v: Vec2| {
        let len = v.length();
        if len > 1e-6 { v / len } else { vec2(1.0, 0.0) }
    };
    let left = |i: usize| {
        if let Some(ns) = normals {
            let v = ns[i];
            let len = v.length();
            if len > 1e-6 {
                return v / len;
            }
        }
        let (a, b) = if closed {
            (pts[(i + n - 1) % n], pts[(i + 1) % n])
        } else {
            (pts[i.saturating_sub(1)], pts[(i + 1).min(n - 1)])
        };
        let d = unit(b - a);
        vec2(-d.y, d.x)
    };
    let mut mesh = Mesh::default();
    mesh.vertices.reserve(4 * n + 64);
    // Per point: outer left, core left, core right, outer right.
    for (i, p) in pts.iter().enumerate() {
        let l = left(i);
        mesh.colored_vertex(*p + l * rim, Color32::TRANSPARENT);
        mesh.colored_vertex(*p + l * core, color);
        mesh.colored_vertex(*p - l * core, color);
        mesh.colored_vertex(*p - l * rim, Color32::TRANSPARENT);
    }
    let segments = if closed { n } else { n - 1 };
    for i in 0..segments {
        let (a, b) = (4 * i as u32, 4 * ((i + 1) % n) as u32);
        for (x, y) in [(0, 1), (1, 2), (2, 3)] {
            mesh.add_triangle(a + x, a + y, b + x);
            mesh.add_triangle(a + y, b + y, b + x);
        }
    }
    if !closed {
        let half = width * 0.5;
        let emit_round_cap = |mesh: &mut Mesh, i: usize, back: Vec2| {
            let (p, l, at) = (pts[i], left(i), 4 * i as u32);
            let centre = mesh.vertices.len() as u32;
            mesh.colored_vertex(p, color);
            let steps = ((rim * PI * 0.5).ceil() as usize).clamp(4, 24);
            let (mut core_was, mut rim_was) = (at + 1, at);
            for j in 1..=steps {
                let (c, r) = if j == steps {
                    (at + 2, at + 3)
                } else {
                    let a = PI * j as f32 / steps as f32;
                    let d = l * a.cos() + back * a.sin();
                    let c = mesh.vertices.len() as u32;
                    mesh.colored_vertex(p + d * core, color);
                    mesh.colored_vertex(p + d * rim, Color32::TRANSPARENT);
                    (c, c + 1)
                };
                mesh.add_triangle(centre, core_was, c);
                mesh.add_triangle(core_was, c, r);
                mesh.add_triangle(core_was, r, rim_was);
                (core_was, rim_was) = (c, r);
            }
        };

        // Start cap (always semicircular, sharing start vertices).
        let start_l = left(0);
        let start_back = if normals.is_some() { vec2(-start_l.y, start_l.x) } else { -unit(pts[1] - pts[0]) };
        emit_round_cap(&mut mesh, 0, start_back);

        // End cap: round when `end_radius` meets half-width, otherwise a smooth
        // rounded-corner cap that morphs continuously from a flat bar into a
        // semicircle with zero overdraw.
        let r_end = end_radius.clamp(0.0, half);
        let end_l = left(n - 1);
        let end_back = if normals.is_some() { vec2(end_l.y, -end_l.x) } else { unit(pts[n - 1] - pts[n - 2]) };
        if r_end >= half - 0.02 || core <= 1e-4 {
            emit_round_cap(&mut mesh, n - 1, end_back);
        } else {
            let (p, l, at) = (pts[n - 1], end_l, 4 * (n - 1) as u32);
            let r_core = (r_end - feather * 0.5).clamp(0.0, core);
            let r_rim = r_core + feather;
            let inset = (core - r_core).max(0.0);
            let c_top = p + end_back * inset + l * inset;
            let c_bot = p + end_back * inset - l * inset;
            let centre = mesh.vertices.len() as u32;
            mesh.colored_vertex(p, color);
            let arc_steps = ((r_rim * FRAC_PI_2).ceil() as usize).clamp(4, 12);
            let (mut core_was, mut rim_was) = (at + 1, at);
            let push_step = |mesh: &mut Mesh, c_was: &mut u32, r_was: &mut u32, c_pt: Pos2, r_pt: Pos2| {
                let c = mesh.vertices.len() as u32;
                mesh.colored_vertex(c_pt, color);
                mesh.colored_vertex(r_pt, Color32::TRANSPARENT);
                mesh.add_triangle(centre, *c_was, c);
                mesh.add_triangle(*c_was, c, c + 1);
                mesh.add_triangle(*c_was, c + 1, *r_was);
                *c_was = c;
                *r_was = c + 1;
            };
            // Top-right corner: normal sweeps from +l (angle 0) to +end_back (PI/2).
            for j in 0..=arc_steps {
                let a = FRAC_PI_2 * j as f32 / arc_steps as f32;
                let n_out = l * a.cos() + end_back * a.sin();
                push_step(&mut mesh, &mut core_was, &mut rim_was, c_top + n_out * r_core, c_top + n_out * r_rim);
            }
            // Bottom-right corner: normal sweeps from +end_back (0) to -l (PI/2).
            for j in 0..=arc_steps {
                let a = FRAC_PI_2 * j as f32 / arc_steps as f32;
                let n_out = end_back * a.cos() - l * a.sin();
                push_step(&mut mesh, &mut core_was, &mut rim_was, c_bot + n_out * r_core, c_bot + n_out * r_rim);
            }
            // Stitch back to the end's right vertices.
            mesh.add_triangle(centre, core_was, at + 2);
            mesh.add_triangle(core_was, at + 2, at + 3);
            mesh.add_triangle(core_was, at + 3, rim_was);
        }
    }
    Shape::mesh(mesh)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn container_fast_paths_integer_radii_and_keeps_fractional_paths() {
        let ctx = egui::Context::default();
        let rect = Rect::from_min_size(pos2(10.0, 10.0), vec2(120.0, 48.0));
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            container(ui.painter(), rect, Radii::all(12.0), Color32::RED, Stroke::NONE);
            container(ui.painter(), rect, Radii::all(12.4), Color32::BLUE, Stroke::NONE);
        });
        out.textures_delta.clear();
        assert!(out.shapes.iter().any(|s| matches!(&s.shape, Shape::Rect(r) if r.fill == Color32::RED)));
        assert!(out.shapes.iter().any(|s| matches!(&s.shape, Shape::Path(p) if p.fill == Color32::BLUE)));
    }

    #[test]
    fn outlined_container_keeps_stroke_inside_bounds() {
        let ctx = egui::Context::default();
        let rect = Rect::from_min_size(pos2(10.0, 10.0), vec2(200.0, 80.0));
        let stroke = Stroke::new(1.0, Color32::WHITE);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            container(ui.painter(), rect, Radii::all(12.0), Color32::BLACK, stroke);
            container(ui.painter(), rect, Radii::all(12.4), Color32::BLACK, stroke);
        });
        out.textures_delta.clear();
        assert!(out.shapes.iter().any(|s| matches!(
            &s.shape,
            Shape::Rect(r) if r.rect == rect && r.stroke == stroke && r.stroke_kind == StrokeKind::Inside
        )));
        let stroke_path = out
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                Shape::Path(p) if !p.stroke.is_empty() => Some(p),
                _ => None,
            })
            .expect("fractional-radius container emits an inset stroke path");
        assert!(
            stroke_path.points.iter().all(|p| {
                p.x >= rect.left() + 0.49
                    && p.x <= rect.right() - 0.49
                    && p.y >= rect.top() + 0.49
                    && p.y <= rect.bottom() - 0.49
            }),
            "fractional-radius stroke path must stay inside rect"
        );
    }

    #[test]
    fn circle_in_clip_respects_rounded_corners_without_square_corner_bleed() {
        let ctx = egui::Context::default();
        let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(180.0, 180.0));
        let r = 16.0;
        let clip = rounded_rect_points(rect, Radii::all(r));
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            // Large backdrop glow near top-left corner, like Home mix artwork.
            circle_in_clip(ui.painter(), &clip, pos2(25.0, 28.0), 112.0, Color32::from_rgba_unmultiplied(200, 100, 180, 60));
        });
        out.textures_delta.clear();
        let path = out
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                Shape::Path(p) => Some(p),
                _ => None,
            })
            .expect("clipped glow emits a convex polygon");
        assert!(path.points.len() >= 3);
        let corners = [
            pos2(rect.left() + r, rect.top() + r),
            pos2(rect.right() - r, rect.top() + r),
            pos2(rect.right() - r, rect.bottom() - r),
            pos2(rect.left() + r, rect.bottom() - r),
        ];
        for &p in &path.points {
            assert!(
                p.x >= rect.left() - 1e-3 && p.x <= rect.right() + 1e-3
                    && p.y >= rect.top() - 1e-3 && p.y <= rect.bottom() + 1e-3,
                "vertex {p:?} outside rect"
            );
            // If a vertex lies in any corner quadrant, it must stay within radius `r`
            // of that corner's arc center (never poking out into a 90-degree square corner).
            for &(cx, cy) in &[
                (corners[0].x, corners[0].y),
                (corners[1].x, corners[1].y),
                (corners[2].x, corners[2].y),
                (corners[3].x, corners[3].y),
            ] {
                let in_quadrant = (cx == corners[0].x && p.x < cx && cy == corners[0].y && p.y < cy)
                    || (cx == corners[1].x && p.x > cx && cy == corners[1].y && p.y < cy)
                    || (cx == corners[2].x && p.x > cx && cy == corners[2].y && p.y > cy)
                    || (cx == corners[3].x && p.x < cx && cy == corners[3].y && p.y > cy);
                if in_quadrant {
                    let dist = (p.x - cx).hypot(p.y - cy);
                    assert!(dist <= r + 0.05, "vertex {p:?} bleeds into square corner (dist {dist} > {r})");
                }
            }
        }
    }

    #[test]
    fn shadow_level0_emits_no_shapes() {
        let ctx = egui::Context::default();
        let rect = Rect::from_min_size(pos2(20.0, 20.0), vec2(120.0, 34.0));
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            shadow(ui.painter(), rect, Radii::all(17.0), Elevation::Level0);
        });
        out.textures_delta.clear();
        assert!(out.shapes.is_empty(), "Level0 must emit no shadow shapes");
    }

    #[test]
    fn shadow_emits_two_theme_aware_layers() {
        let rect = Rect::from_min_size(pos2(20.0, 20.0), vec2(120.0, 34.0));
        let radii = Radii::all(17.0);
        let rounding = radii.clamped(rect).whole_points();

        let run_for = |dark: bool| {
            let ctx = egui::Context::default();
            crate::Theme::set(&ctx, crate::Theme::new(crate::ColorScheme::baseline(dark), dark));
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                shadow(ui.painter(), rect, radii, Elevation::Level2);
            });
            out.textures_delta.clear();
            let rects: Vec<RectShape> = out
                .shapes
                .into_iter()
                .filter_map(|s| match s.shape {
                    Shape::Rect(r) => Some(r),
                    _ => None,
                })
                .collect();
            let expected = Elevation::Level2.shadow_layers(dark);
            assert_eq!(rects.len(), 2, "dark={dark} must emit ambient + key shadow shapes");
            for (emitted, layer) in rects.iter().zip(expected.iter()) {
                let want = layer.as_shape(rect, rounding);
                assert_eq!(emitted.fill, want.fill);
                assert_eq!(emitted.rect, want.rect);
            }
            rects
        };

        let light = run_for(false);
        let dark = run_for(true);
        assert_ne!(light[0].fill, dark[0].fill, "ambient shadow adapts to dark vs light theme");
        assert_ne!(light[1].fill, dark[1].fill, "key shadow adapts to dark vs light theme");
    }
}
