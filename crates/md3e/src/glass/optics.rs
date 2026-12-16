//! The numbers of the glass: what each variant does in light and dark, for
//! bars and for large surfaces, and the tone range that keeps its labels
//! legible. Apple publishes no optics; these follow the guide's
//! approximations (blur, saturation, fills, rims, shadows) and were tuned
//! on screenshots.

use egui::{Color32, Rect};

use super::{GlassStyle, GlassVariant};
use crate::{Theme, components::paint::Radii};

/// The shadow under a surface, in points (Apple's 0 8px 24px).
pub const SHADOW_BLUR: f32 = 24.0;
pub const SHADOW_Y: f32 = 8.0;

/// The contrast the labels on glass keep against it at worst (WCAG AA for
/// body text, with a little room for the dither and rounding).
pub const LEGIBLE: f32 = 4.6;

/// A surface's outline.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shape {
    pub rect: Rect,
    pub radii: Radii,
    pub smooth: f32,
}

/// Everything the shader (or the fallback) needs about one surface, in
/// points and gamma-space colours.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Params {
    /// Which native shader & material pipeline renders this surface.
    pub style: GlassStyle,
    /// Premultiplied fill laid over the backdrop.
    pub fill: [f32; 4],
    /// The same tone, opaque: the fallback's body.
    pub body: Color32,
    pub saturation: f32,
    /// Dual-Kawase levels (1..=3) and the spread of each pass.
    pub blur_levels: u8,
    pub blur_offset: f32,
    /// 0: the sharp backdrop, 1: the blurred one.
    pub blur_mix: f32,
    /// The band along the rim where the backdrop bends, how far it bends
    /// there, and the colour fringe at the very edge (points).
    pub edge_band: f32,
    pub refraction: f32,
    pub dispersion: f32,
    /// The top-left specular rim, the bottom-right counter-light, the
    /// darkened outer edge, the inner depth.
    pub specular: f32,
    pub counter: f32,
    pub rim_dark: f32,
    pub depth: f32,
    /// Bright content behind clear glass is dimmed by up to this much.
    pub dim_bright: f32,
    /// The linear luminance the glass is kept within.
    pub lum: (f32, f32),
    pub shadow_alpha: f32,
    /// Style-specific material parameters (`u_extra`).
    pub extra: [f32; 4],
    /// Style-specific tint / caustic / shadow RGB + mode (`u_tint`).
    pub tint_rgb: [f32; 4],
}

fn linear(v: u8) -> f32 {
    to_linear(f32::from(v) / 255.0)
}

/// Relative (linear) luminance of an opaque colour.
pub fn luminance(c: Color32) -> f32 {
    0.2126 * linear(c.r()) + 0.7152 * linear(c.g()) + 0.0722 * linear(c.b())
}

/// The linear luminance range a background must stay in for `content` to
/// keep `ratio` against it: above a floor for dark labels, under a ceiling
/// for light ones.
pub fn legible_range(content: Color32, ratio: f32) -> (f32, f32) {
    let l = luminance(content);
    let floor = ratio * (l + 0.05) - 0.05;
    let ceiling = (l + 0.05) / ratio - 0.05;
    // The side with room: dark labels want a light glass, light labels a
    // dark one. (Mid-grey labels get the larger of both ranges.)
    if 1.0 - floor >= ceiling { (floor.clamp(0.0, 1.0), 1.0) } else { (0.0, ceiling.clamp(0.0, 1.0)) }
}

pub(super) fn premul(c: Color32, a: f32) -> [f32; 4] {
    let [r, g, b, _] = c.to_array();
    let f = |v: u8| f32::from(v) / 255.0 * a;
    [f(r), f(g), f(b), a]
}

impl Params {
    pub fn new(theme: &Theme, variant: GlassVariant, large: bool, content: Color32, tint: Color32, shadow: bool) -> Self {
        let mut p = if theme.glass.is_some_and(super::GlassLook::liquid) {
            super::liquid_optics::params(theme, variant, large)
        } else {
            super::sea::params(theme, variant, large, tint)
        };
        if !shadow {
            p.shadow_alpha = 0.0;
        }
        p.lum = legible_range(content, LEGIBLE);
        p
    }

    /// The lens in window pixels for a surface whose smaller half side is
    /// `lim` pixels, at `k` pixels per point. The band fits the surface,
    /// the bend stays under a third of the band (the profile's slope is at
    /// most 2 / band, so the sampled image never folds back on itself, a
    /// 36 pt button included), and the colour fringe is a tenth of the bend
    /// at most, under a pixel.
    pub fn lens_px(&self, k: f32, lim: f32) -> Lens {
        let lim = lim.max(0.0);
        let band = (self.edge_band * k).min(lim * 0.72).max(0.0);
        let bend = (self.refraction * k).min(band * MAX_BEND).min(lim * 0.25).max(0.0);
        let fringe = (self.dispersion * k).min(bend * 0.10).min(0.55 * k).max(0.0);
        Lens { band, bend, fringe }
    }

    /// The capture margin around a surface, in window pixels at `k` pixels
    /// per point: how far outside it the lens and the blur read. The blur's
    /// part uses the same kernel scale as the passes ([`kernel_scale`]), so
    /// a small preview with a clamped-up kernel still captures enough.
    pub fn reach_px(&self, k: f32) -> f32 {
        let blur = 4.0 * f32::from(1u8 << self.blur_levels.min(7)) * self.blur_offset * kernel_scale(k);
        (self.refraction + self.dispersion + 4.0) * k + blur
    }
}

/// The largest bend as a share of the lens band.
pub(super) const MAX_BEND: f32 = 0.32;

/// The lens of one surface, in window pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Lens {
    pub band: f32,
    pub bend: f32,
    pub fringe: f32,
}

/// How the blur kernel scales with the pixels per point: with them, within
/// limits (a tiny preview still blurs, a huge scale does not smear).
pub(super) fn kernel_scale(k: f32) -> f32 {
    k.clamp(0.75, 2.5)
}

/// How solid a surface is while it materializes (`formed` in the shaders):
/// there early, its blur, lens and light keep forming with the rest of the
/// way. One curve for the GPU and the fallback, so the opacity a caller
/// fades with is not squared by the materialization.
pub fn formed(mat: f32) -> f32 {
    let t = (mat / 0.35).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// The share of the rim's bend a point `t` pixels inside the rim gets
/// (`lens_profile` in the shaders).
#[cfg(test)]
pub fn lens_profile(t: f32, band: f32) -> f32 {
    let w = (1.0 - t / band.max(1.0)).clamp(0.0, 1.0);
    w * w
}

/// Along the normal through a surface whose centre is `half` pixels from
/// the rim: how deep (pixels from the rim) the point `t` pixels deep
/// samples the backdrop, for the colour channel `channel` (-1 red, 0 green,
/// 1 blue). The Liquid shader's mapping, in one dimension.
#[cfg(test)]
pub fn sample_depth(t: f32, half: f32, lens: Lens, magnify: f32, channel: f32) -> f32 {
    let f = lens_profile(t, lens.band);
    // Bent inward, then the whole surface magnified a hair towards its centre…
    let bent = t + lens.bend * f;
    let mut depth = half - (half - bent) * (1.0 - magnify);
    // …then red further in, blue further out.
    depth -= channel * lens.fringe * f;
    depth.clamp(0.5, (2.0 * half - 0.5).max(0.5))
}

/// sRGB, exactly (the shaders' `to_linear` / `to_gamma`).
pub fn to_linear(v: f32) -> f32 {
    let v = v.clamp(0.0, 1.0);
    if v <= 0.040_45 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
}

pub fn to_gamma(v: f32) -> f32 {
    let v = v.clamp(0.0, 1.0);
    if v <= 0.003_130_8 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 }
}

/// The shaders' `legible`: a gamma colour kept inside the linear luminance
/// range `(floor, ceiling)`.
#[cfg(test)]
pub fn legible(rgb: [f32; 3], range: (f32, f32)) -> [f32; 3] {
    let mut lin = rgb.map(to_linear);
    let l = 0.2126 * lin[0] + 0.7152 * lin[1] + 0.0722 * lin[2];
    if l > range.1 {
        lin = lin.map(|c| c * range.1 / l.max(1e-5));
    }
    if l < range.0 {
        let k = (range.0 - l) / (1.0 - l).max(1e-5);
        lin = lin.map(|c| c + (1.0 - c) * k);
    }
    lin.map(to_gamma)
}

/// The least opacity an opaque `body` needs over the worst content behind
/// it (white under a ceiling, black over a floor) to keep its composite
/// inside `range`: what the frosted fallback must cover, since it samples
/// nothing. `None` when the body itself is out of range.
pub fn covering_alpha(body: Color32, range: (f32, f32)) -> Option<f32> {
    let ok = |c: Color32| {
        let l = luminance(c);
        l >= range.0 - 1e-4 && l <= range.1 + 1e-4
    };
    if !ok(body) {
        return None;
    }
    let worst = if range.1 < 1.0 { Color32::WHITE } else { Color32::BLACK };
    let over = |a: f32| crate::lerp_color(worst, body, a);
    if ok(over(0.0)) {
        return Some(0.0);
    }
    let (mut lo, mut hi) = (0.0_f32, 1.0_f32);
    for _ in 0..14 {
        let mid = 0.5 * (lo + hi);
        if ok(over(mid)) { hi = mid } else { lo = mid }
    }
    Some(hi)
}
