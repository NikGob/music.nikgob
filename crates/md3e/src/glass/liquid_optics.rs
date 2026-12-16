//! Apple Liquid Glass optics: colourless clear glass over a neutral canvas.
//! A narrow lens band at the rim bends the backdrop inward by a few points
//! (capped per surface in `Params::lens_px`, so even a small button never
//! folds the image), the colour splits by a fraction of a point right at the
//! rim, the interior stays quiet, and the specular light sits in the
//! outermost couple of points.

use egui::Color32;

use super::{
    GlassStyle, GlassVariant,
    optics::{Params, premul},
};
use crate::Theme;

/// Computes GPU and fallback optical parameters for an Apple Liquid Glass surface.
///
/// `extra`:
/// - `x`: unused
/// - `y`: the centre's magnification (a hair of a convex dome)
/// - `z`: the rim's sharpness and brilliance
/// - `w`: `1.0` in dark mode, `0.0` in light mode
pub(super) fn params(theme: &Theme, variant: GlassVariant, large: bool) -> Params {
    let dark = theme.dark;
    let veil = Color32::WHITE;
    let body = if dark { Color32::from_gray(0x26) } else { Color32::from_gray(0xF8) };
    let dark_flag = if dark { 1.0 } else { 0.0 };
    let mut p = match variant {
        GlassVariant::Regular => Params {
            style: GlassStyle::Liquid,
            fill: premul(veil, if dark { 0.09 } else { 0.26 }),
            body,
            saturation: if dark { 1.22 } else { 1.16 },
            blur_levels: 3,
            blur_offset: 1.12,
            blur_mix: if dark { 0.88 } else { 0.86 },
            edge_band: 14.0,
            refraction: 4.5,
            dispersion: 0.30,
            specular: if dark { 0.55 } else { 0.68 },
            counter: if dark { 0.20 } else { 0.28 },
            rim_dark: if dark { 0.13 } else { 0.09 },
            depth: if dark { 0.07 } else { 0.06 },
            dim_bright: 0.0,
            lum: (0.0, 1.0),
            shadow_alpha: if dark { 0.38 } else { 0.12 },
            extra: [0.0, 0.18, 0.95, dark_flag],
            tint_rgb: [1.0, 1.0, 1.0, 0.0],
        },
        GlassVariant::Clear => Params {
            style: GlassStyle::Liquid,
            fill: premul(veil, if dark { 0.03 } else { 0.06 }),
            body,
            saturation: 1.20,
            blur_levels: 1,
            blur_offset: 0.85,
            blur_mix: 0.28,
            edge_band: 16.0,
            refraction: 5.5,
            dispersion: 0.45,
            specular: if dark { 0.62 } else { 0.74 },
            counter: if dark { 0.22 } else { 0.30 },
            rim_dark: if dark { 0.13 } else { 0.07 },
            depth: 0.07,
            dim_bright: 0.35,
            lum: (0.0, 1.0),
            shadow_alpha: if dark { 0.34 } else { 0.09 },
            extra: [0.0, 0.22, 1.0, dark_flag],
            tint_rgb: [1.0, 1.0, 1.0, 0.0],
        },
        GlassVariant::Tinted => Params {
            style: GlassStyle::Liquid,
            fill: if dark { premul(Color32::from_gray(0x1C), 0.56) } else { premul(Color32::WHITE, 0.64) },
            body,
            saturation: 1.12,
            blur_levels: 3,
            blur_offset: 1.10,
            blur_mix: 0.96,
            edge_band: 12.0,
            refraction: 3.5,
            dispersion: 0.22,
            specular: if dark { 0.50 } else { 0.62 },
            counter: if dark { 0.18 } else { 0.24 },
            rim_dark: if dark { 0.14 } else { 0.07 },
            depth: 0.05,
            dim_bright: 0.0,
            lum: (0.0, 1.0),
            shadow_alpha: if dark { 0.42 } else { 0.16 },
            extra: [0.0, 0.12, 0.85, dark_flag],
            tint_rgb: [1.0, 1.0, 1.0, 0.0],
        },
    };
    if large {
        let [r, g, b, a] = p.fill;
        let next_a = (a + if dark { 0.12 } else { 0.24 }).min(0.84);
        let k = next_a / a.max(1e-3);
        p.fill = [r * k, g * k, b * k, next_a];
        p.refraction *= 1.15;
        p.edge_band *= 1.15;
        p.blur_levels = p.blur_levels.max(3);
        p.blur_mix = (p.blur_mix + 0.22).min(0.96);
        p.blur_offset = 1.30;
        p.shadow_alpha = (p.shadow_alpha * 1.18).min(0.54);
    }
    p
}
