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
    let v = f32::from(v) / 255.0;
    if v <= 0.040_45 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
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

    /// The capture margin around a surface: how far outside it the lens and
    /// the blur read (points).
    pub fn reach(&self) -> f32 {
        self.refraction + self.dispersion + 4.0 * f32::from(1u8 << self.blur_levels) * self.blur_offset + 4.0
    }
}
