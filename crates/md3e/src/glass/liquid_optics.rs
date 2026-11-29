//! Apple Liquid Glass optics: pure colourless crystal-clear glass over a
//! neutral canvas, shaped by inward curved meniscus lensing, restrained prism
//! dispersion, crisp dual-lobe Fresnel specular edges, and interactive fluid
//! sheen.

use egui::Color32;

use super::{
    GlassStyle, GlassVariant,
    optics::{Params, premul},
};
use crate::Theme;

/// Computes GPU and fallback optical parameters for an Apple Liquid Glass surface.
///
/// `extra`:
/// - `x`: meniscus dome curvature power (higher = sharper curved rim lens)
/// - `y`: center clarity magnification boost (subtle convex glass dome feel)
/// - `z`: specular lobe sharpness / crystalline sheen
/// - `w`: adaptive dark/light glass flag (`1.0` dark mode, `0.0` light mode)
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
            saturation: if dark { 1.24 } else { 1.18 },
            blur_levels: 3,
            blur_offset: 1.28,
            blur_mix: if dark { 0.86 } else { 0.84 },
            edge_band: 22.0,
            refraction: 12.0,
            dispersion: 1.2,
            specular: if dark { 0.62 } else { 0.90 },
            counter: if dark { 0.22 } else { 0.34 },
            rim_dark: if dark { 0.13 } else { 0.09 },
            depth: if dark { 0.07 } else { 0.06 },
            dim_bright: 0.0,
            lum: (0.0, 1.0),
            shadow_alpha: if dark { 0.38 } else { 0.12 },
            extra: [2.2, 0.18, 0.95, dark_flag],
            tint_rgb: [1.0, 1.0, 1.0, 0.0],
        },
        GlassVariant::Clear => Params {
            style: GlassStyle::Liquid,
            fill: premul(veil, if dark { 0.03 } else { 0.06 }),
            body,
            saturation: 1.20,
            blur_levels: 1,
            blur_offset: 0.90,
            blur_mix: 0.20,
            edge_band: 24.0,
            refraction: 14.0,
            dispersion: 1.4,
            specular: if dark { 0.68 } else { 0.92 },
            counter: if dark { 0.24 } else { 0.36 },
            rim_dark: if dark { 0.13 } else { 0.07 },
            depth: 0.07,
            dim_bright: 0.35,
            lum: (0.0, 1.0),
            shadow_alpha: if dark { 0.34 } else { 0.09 },
            extra: [2.5, 0.22, 1.0, dark_flag],
            tint_rgb: [1.0, 1.0, 1.0, 0.0],
        },
        GlassVariant::Tinted => Params {
            style: GlassStyle::Liquid,
            fill: if dark { premul(Color32::from_gray(0x1C), 0.56) } else { premul(Color32::WHITE, 0.64) },
            body,
            saturation: 1.12,
            blur_levels: 3,
            blur_offset: 1.15,
            blur_mix: 0.96,
            edge_band: 18.0,
            refraction: 9.0,
            dispersion: 0.8,
            specular: if dark { 0.56 } else { 0.80 },
            counter: if dark { 0.20 } else { 0.28 },
            rim_dark: if dark { 0.14 } else { 0.07 },
            depth: 0.05,
            dim_bright: 0.0,
            lum: (0.0, 1.0),
            shadow_alpha: if dark { 0.42 } else { 0.16 },
            extra: [1.9, 0.12, 0.78, dark_flag],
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
        p.blur_offset = 1.45;
        p.shadow_alpha = (p.shadow_alpha * 1.18).min(0.54);
    }
    p
}
