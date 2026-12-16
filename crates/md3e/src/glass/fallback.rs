//! Frosted glass without a GPU pass: a translucent body in the glass's tone
//! with soft diffusion (matte whisper hairline for Sea Glass, directional
//! Fresnel rim for Liquid Glass) and shadow, in the shaders' own outline.
//! Under «Снизить прозрачность» the body is opaque. Nothing behind it is
//! sampled, so it never blurs; it covers what is under just enough that
//! even white or black content there keeps the composite in the range its
//! labels stay legible in (the range the shaders keep), and a little more
//! for the denser variants.

use std::{
    f32::consts::{FRAC_PI_2, PI},
    sync::Arc,
};

use egui::{
    Color32, Mesh, Painter, Pos2, Rect, Shape, Stroke,
    epaint::{ColorMode, PathShape, PathStroke, StrokeKind, Vertex},
    vec2,
};

use super::{
    GlassStyle, Touch,
    optics::{Params, SHADOW_BLUR, SHADOW_Y, Shape as Outline, covering_alpha, formed},
    sea,
};
use crate::components::paint::rounded_rect_points;

/// The body's opacity when its tone runs from `top` to `params.body`: the
/// variant's own frost (clear airier, tinted and large surfaces denser),
/// never less than what keeps the labels legible over the worst content,
/// and never quite opaque unless asked to be.
pub(super) fn body_alpha(params: &Params, top: Color32, opaque: bool) -> f32 {
    if opaque {
        return 1.0;
    }
    let frost = (0.72 + 0.30 * params.fill[3]).clamp(0.74, 0.94);
    let need = |c: Color32| covering_alpha(c, params.lum).unwrap_or(0.97);
    frost.max(need(params.body)).max(need(top)).min(0.97)
}

/// The outline the shaders draw: circular corners, or with `smooth` the
/// continuous-curvature ones (a superellipse of exponent 3.6 on a radius
/// 1.32 times larger, as `sd` in the shaders), in the order and direction
/// of [`rounded_rect_points`].
pub(super) fn outline_points(shape: &Outline) -> Vec<Pos2> {
    if shape.smooth <= 0.0 {
        return rounded_rect_points(shape.rect, shape.radii);
    }
    let rect = shape.rect;
    let smooth = shape.smooth.min(1.0);
    let lim = (rect.width().min(rect.height()) * 0.5).max(0.0);
    let n = 2.0 + 1.6 * smooth;
    let r = shape.radii.0.map(|r| (r.min(lim) * (1.0 + 0.32 * smooth)).clamp(0.0, lim));
    let corners = [
        (egui::pos2(rect.left() + r[0], rect.top() + r[0]), r[0], PI),
        (egui::pos2(rect.right() - r[1], rect.top() + r[1]), r[1], 1.5 * PI),
        (egui::pos2(rect.right() - r[2], rect.bottom() - r[2]), r[2], 0.0),
        (egui::pos2(rect.left() + r[3], rect.bottom() - r[3]), r[3], FRAC_PI_2),
    ];
    let mut pts = Vec::with_capacity(96);
    for (c, radius, start) in corners {
        if radius < 0.25 {
            pts.push(c);
            continue;
        }
        let segs = ((radius * FRAC_PI_2) / 2.0).ceil().clamp(4.0, 28.0) as usize;
        for i in 0..=segs {
            let (s, co) = (start + FRAC_PI_2 * i as f32 / segs as f32).sin_cos();
            // |x|^n + |y|^n = 1.
            let x = co.signum() * co.abs().powf(2.0 / n);
            let y = s.signum() * s.abs().powf(2.0 / n);
            pts.push(c + radius * vec2(x, y));
        }
    }
    pts.dedup_by(|a, b| a.distance_sq(*b) < 1e-4);
    if pts.len() > 1 && pts[0].distance_sq(pts[pts.len() - 1]) < 1e-4 {
        pts.pop();
    }
    pts
}

/// A convex outline filled with a colour that depends on the point.
pub(super) fn gradient_polygon(points: &[Pos2], color: impl Fn(Pos2) -> Color32) -> Mesh {
    let mut mesh = Mesh::default();
    if points.len() < 3 {
        return mesh;
    }
    let n = points.len() as u32;
    let c = points.iter().fold(Pos2::ZERO, |a, p| a + p.to_vec2()) / points.len() as f32;
    mesh.vertices.push(Vertex { pos: c, uv: egui::epaint::WHITE_UV, color: color(c) });
    for &p in points {
        mesh.vertices.push(Vertex { pos: p, uv: egui::epaint::WHITE_UV, color: color(p) });
    }
    for i in 0..n {
        mesh.add_triangle(0, 1 + i, 1 + (i + 1) % n);
    }
    mesh
}

pub(super) fn surface(out: &mut Vec<Shape>, dark: bool, shape: Outline, params: &Params, opaque: bool, touch: Touch, materialize: f32) {
    let rect = shape.rect;
    let k = materialize.clamp(0.0, 1.0);
    let is_sea = params.style == GlassStyle::Sea;
    // The shadow's rounded rect approximates the squircle's larger corners.
    let radii = if shape.smooth > 0.0 { crate::components::paint::Radii(shape.radii.0.map(|r| r * 1.12)).clamped(rect) } else { shape.radii };
    if params.shadow_alpha > 0.0 {
        let shadow = egui::epaint::Shadow {
            offset: [0, SHADOW_Y as i8],
            blur: SHADOW_BLUR as u8,
            spread: 0,
            color: Color32::from_black_alpha((params.shadow_alpha * 255.0 * k) as u8),
        };
        let r = radii.0.map(|r| r.round().clamp(0.0, 255.0) as u8);
        out.push(shadow.as_shape(rect, egui::CornerRadius { nw: r[0], ne: r[1], se: r[2], sw: r[3] }).into());
    }
    let points = outline_points(&shape);
    let body = params.body;
    let lift = if is_sea {
        if dark { 0.03 } else { 0.05 }
    } else if dark {
        0.06
    } else {
        0.14
    };
    let top = crate::lerp_color(body, Color32::WHITE, lift);
    // Solid early, as the shaders' coverage; the rim and the shadow form with
    // the rest of the materialization.
    let alpha = body_alpha(params, top, opaque) * formed(k);
    let (y0, h) = (rect.top(), rect.height().max(1.0));
    out.push(Shape::mesh(gradient_polygon(&points, |p| {
        let t = ((p.y - y0) / h).clamp(0.0, 1.0);
        crate::lerp_color(top, body, t).gamma_multiply(alpha)
    })));

    // Under the pointer the glass warms gently from within.
    if let Some(at) = touch.pointer.filter(|p| rect.contains(*p))
        && touch.hover + touch.press > 0.01
    {
        let glow = if is_sea {
            (0.025 * touch.hover + 0.045 * touch.press) * k
        } else {
            (0.05 * touch.hover + 0.10 * touch.press) * k
        };
        let r = rect.width().min(rect.height()).max(46.0);
        let glow_col = if is_sea { sea::INK_DARK_MIST } else { Color32::WHITE };
        out.push(Shape::mesh(gradient_polygon(&points, move |p| {
            let d = (p - at).length() / r;
            glow_col.gamma_multiply((glow * (-d * d).exp()).clamp(0.0, 1.0))
        })));
    }

    if is_sea {
        // Matte tumbled sea glass: whisper 0.75px mineral hairline, zero white chrome glare.
        let edge_col = if dark {
            sea::INK_DARK_MIST.gamma_multiply((0.09 * k).clamp(0.0, 1.0))
        } else {
            sea::INK_LIGHT_MIST.gamma_multiply((0.09 * k).clamp(0.0, 1.0))
        };
        out.push(Shape::Path(PathShape::closed_line(
            points.clone(),
            PathStroke::from(Stroke::new(0.75, edge_col)).inside(),
        )));
        if params.rim_dark > 0.0 {
            out.push(Shape::Path(PathShape::closed_line(
                points,
                PathStroke::from(Stroke::new(0.5, Color32::from_black_alpha((params.rim_dark * 0.55 * 255.0 * k) as u8))).outside(),
            )));
        }
        return;
    }

    // Liquid Glass crystalline Fresnel rim: lit where its normal faces the key
    // (which turns to the pointer), a weaker counter-light on the other side.
    let mut key = vec2(-0.55, -0.83).normalized();
    if let Some(at) = touch.pointer {
        let to = at - rect.center();
        if to.length_sq() > 1.0 {
            key = (key + (to.normalized() - key) * (0.6 * touch.hover)).normalized();
        }
    }
    let (spec, counter) = (params.specular * k, params.counter * k);
    let center = rect.center();
    let half = (rect.size() * 0.5).max(vec2(1.0, 1.0));
    let rim = move |_: Rect, p: Pos2| {
        let n = vec2((p.x - center.x) / half.x, (p.y - center.y) / half.y).normalized();
        let ndl = n.dot(key);
        let lit = spec * ndl.max(0.0).powf(1.4) + counter * (-ndl).max(0.0).powi(2);
        Color32::WHITE.gamma_multiply(lit.clamp(0.0, 1.0))
    };
    out.push(Shape::Path(PathShape::closed_line(
        points.clone(),
        PathStroke { width: 1.2, color: ColorMode::UV(Arc::new(rim)), kind: StrokeKind::Inside },
    )));
    if params.rim_dark > 0.0 {
        out.push(Shape::Path(PathShape::closed_line(
            points,
            PathStroke::from(Stroke::new(0.75, Color32::from_black_alpha((params.rim_dark * 0.7 * 255.0 * k) as u8))).outside(),
        )));
    }
}

fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0).max(1e-5)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// The fallback of a scroll edge: the surface's colour fading in towards the
/// edge, honoring `top_cap_px` cleanly across the open gap above floating bars.
pub(super) fn edge(painter: &Painter, band: Rect, top: bool, surface: Color32, amount: f32, opacity: f32, top_cap_px: f32) {
    let (y0, h) = (band.top(), band.height().max(1.0));
    let mut ys = Vec::with_capacity(14);
    let rows = 12;
    for i in 0..=rows {
        ys.push(y0 + h * (i as f32 / rows as f32));
    }
    if top && top_cap_px > 0.5 && top_cap_px < h {
        ys.push(y0 + top_cap_px);
        ys.sort_by(f32::total_cmp);
    }
    let mut mesh = Mesh::default();
    for (i, &y) in ys.iter().enumerate() {
        let dist_edge = if top { (y - band.top()).max(0.0) } else { (band.bottom() - y).max(0.0) };
        let towards = (1.0 - dist_edge / h).clamp(0.0, 1.0);
        let m = towards * towards * (3.0 - 2.0 * towards);
        let cap = if top && top_cap_px > 0.5 { 1.0 - smoothstep(0.0, top_cap_px, dist_edge) } else { 0.0 };
        let a = (m * amount).max(cap * 0.95) * opacity;
        let c = surface.gamma_multiply(a.clamp(0.0, 1.0));
        mesh.vertices.push(Vertex { pos: egui::pos2(band.left(), y), uv: egui::epaint::WHITE_UV, color: c });
        mesh.vertices.push(Vertex { pos: egui::pos2(band.right(), y), uv: egui::epaint::WHITE_UV, color: c });
        if i > 0 {
            let b = (i as u32) * 2;
            mesh.add_triangle(b - 2, b - 1, b + 1);
            mesh.add_triangle(b - 2, b + 1, b);
        }
    }
    painter.add(Shape::mesh(mesh));
}
