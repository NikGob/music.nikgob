//! Sea Glass («Морское стекло») optics and harmonized coastal mineral palette:
//! ocean-tumbled, sandblasted, milky frosted glass derived gently from the
//! active dynamic colour scheme, with isotropic matte diffusion, calm mineral
//! chroma, whisper edges, and soft grounded shadows.

use egui::Color32;
use material_colors::{color::Argb, hct::Hct};

use super::{
    GlassStyle, GlassVariant,
    optics::{Params, premul},
};
use crate::{ColorScheme, Theme, color::contrast_ratio, lerp_color};

/// Deep coastal mineral slate mist anchor (dark mode).
pub(super) const MIST_DARK: Color32 = Color32::from_rgb(0x1D, 0x28, 0x2B);
/// Airy overcast sea-salt mist anchor (light mode).
pub(super) const MIST_LIGHT: Color32 = Color32::from_rgb(0xEE, 0xF4, 0xF3);
/// Tier-0 canvas mist anchors.
pub(super) const CANVAS_DARK: Color32 = Color32::from_rgb(0x12, 0x18, 0x1A);
pub(super) const CANVAS_LIGHT: Color32 = Color32::from_rgb(0xF2, 0xF6, 0xF5);
/// Pale / deep coastal mineral ink anchors for whisper edges and tonal fills.
pub(super) const INK_DARK_MIST: Color32 = Color32::from_rgb(0xDC, 0xEA, 0xE8);
pub(super) const INK_LIGHT_MIST: Color32 = Color32::from_rgb(0x1D, 0x31, 0x33);
/// Neutral sea-celadon mineral fallbacks when a seed has very low chroma.
pub(super) const CELADON_DARK: Color32 = Color32::from_rgb(0x5F, 0x8F, 0x8B);
pub(super) const CELADON_STROKE_DARK: Color32 = Color32::from_rgb(0x76, 0xA8, 0xA3);
pub(super) const CELADON_LIGHT: Color32 = Color32::from_rgb(0x3D, 0x70, 0x6B);

fn from_argb(a: Argb) -> Color32 {
    Color32::from_rgb(a.red, a.green, a.blue)
}

fn to_hct(c: Color32) -> Hct {
    Hct::new(Argb::new(255, c.r(), c.g(), c.b()))
}

/// Ensures `fg` achieves at least `min_ratio` WCAG contrast against opaque `bg`
/// by nudging `fg` as little as necessary toward the higher-contrast pole.
pub(super) fn ensure_contrast(fg: Color32, bg: Color32, min_ratio: f32) -> Color32 {
    let fg = Color32::from_rgb(fg.r(), fg.g(), fg.b());
    let bg = Color32::from_rgb(bg.r(), bg.g(), bg.b());
    if contrast_ratio(fg, bg) >= min_ratio {
        return fg;
    }
    let white_r = contrast_ratio(Color32::WHITE, bg);
    let black_r = contrast_ratio(Color32::BLACK, bg);
    let pole = if white_r >= black_r { Color32::WHITE } else { Color32::BLACK };
    if contrast_ratio(pole, bg) < min_ratio {
        return pole;
    }
    let (mut lo, mut hi) = (0.0_f32, 1.0_f32);
    for _ in 0..12 {
        let mid = 0.5 * (lo + hi);
        if contrast_ratio(lerp_color(fg, pole, mid), bg) >= min_ratio {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    lerp_color(fg, pole, hi)
}

/// Tempers a colour's perceptual HCT chroma into calm weathered mineral glass
/// while preserving its dynamic hue and tone.
pub(super) fn temper_mineral(c: Color32, max_chroma: f64, mist_mix: f32) -> Color32 {
    let hct = to_hct(c);
    let tone = hct.get_tone();
    let chroma = hct.get_chroma();
    let base = if chroma < 5.0 {
        let argb: Argb = Hct::from(178.0, (chroma + 5.0).min(10.0), tone).into();
        from_argb(argb)
    } else {
        let target_c = (chroma * 0.80).min(max_chroma);
        let argb: Argb = Hct::from(hct.get_hue(), target_c, tone).into();
        from_argb(argb)
    };
    let mist_tone: Argb = Hct::from(182.0, 7.0, tone).into();
    lerp_color(base, from_argb(mist_tone), mist_mix)
}

/// Harmonizes a dynamic Material 3 `ColorScheme` into calm ocean-tumbled
/// coastal mineral tones for Sea Glass while preserving dynamic cover hue and
/// WCAG AA contrast across every foreground/background pair.
pub fn scheme(base: &ColorScheme, dark: bool) -> ColorScheme {
    let (surface, surface_dim, surface_bright, lowest, low, mid, high, highest) = if dark {
        (
            lerp_color(base.surface, CANVAS_DARK, 0.34),
            lerp_color(base.surface_dim, CANVAS_DARK, 0.34),
            lerp_color(base.surface_bright, MIST_DARK, 0.30),
            lerp_color(base.surface_container_lowest, Color32::from_rgb(0x0D, 0x12, 0x14), 0.34),
            lerp_color(base.surface_container_low, Color32::from_rgb(0x16, 0x1E, 0x20), 0.34),
            lerp_color(base.surface_container, Color32::from_rgb(0x1B, 0x24, 0x27), 0.36),
            lerp_color(base.surface_container_high, Color32::from_rgb(0x22, 0x2D, 0x30), 0.36),
            lerp_color(base.surface_container_highest, Color32::from_rgb(0x2A, 0x36, 0x3A), 0.36),
        )
    } else {
        (
            lerp_color(base.surface, CANVAS_LIGHT, 0.42),
            lerp_color(base.surface_dim, Color32::from_rgb(0xDC, 0xE4, 0xE3), 0.38),
            lerp_color(base.surface_bright, Color32::from_rgb(0xF6, 0xFA, 0xF9), 0.42),
            lerp_color(base.surface_container_lowest, Color32::from_rgb(0xFA, 0xFD, 0xFC), 0.45),
            lerp_color(base.surface_container_low, Color32::from_rgb(0xEE, 0xF4, 0xF3), 0.42),
            lerp_color(base.surface_container, Color32::from_rgb(0xE8, 0xF0, 0xEE), 0.42),
            lerp_color(base.surface_container_high, Color32::from_rgb(0xE1, 0xEA, 0xE8), 0.42),
            lerp_color(base.surface_container_highest, Color32::from_rgb(0xDA, 0xE4, 0xE2), 0.42),
        )
    };

    let on_surface = ensure_contrast(
        lerp_color(base.on_surface, if dark { INK_DARK_MIST } else { INK_LIGHT_MIST }, 0.16),
        if dark { high } else { mid },
        7.0,
    );
    let on_surface = ensure_contrast(on_surface, surface, 7.0);
    let on_surface_variant = ensure_contrast(
        lerp_color(
            base.on_surface_variant,
            if dark { Color32::from_rgb(0xB8, 0xC8, 0xC6) } else { Color32::from_rgb(0x3F, 0x52, 0x54) },
            0.18,
        ),
        if dark { high } else { mid },
        4.6,
    );
    let on_surface_variant = ensure_contrast(on_surface_variant, surface, 4.6);

    let outline = lerp_color(
        base.outline,
        if dark { Color32::from_rgb(0x7E, 0x90, 0x92) } else { Color32::from_rgb(0x6C, 0x7E, 0x80) },
        0.28,
    );
    let outline_variant = lerp_color(
        base.outline_variant,
        if dark { Color32::from_rgb(0x3A, 0x4A, 0x4D) } else { Color32::from_rgb(0xC2, 0xCE, 0xCD) },
        0.30,
    );

    let primary = temper_mineral(base.primary, if dark { 30.0 } else { 34.0 }, 0.14);
    let on_primary = ensure_contrast(temper_mineral(base.on_primary, 20.0, 0.08), primary, 4.6);
    let primary_container = temper_mineral(base.primary_container, if dark { 24.0 } else { 26.0 }, 0.16);
    let on_primary_container = ensure_contrast(temper_mineral(base.on_primary_container, 20.0, 0.10), primary_container, 4.6);

    let secondary = temper_mineral(base.secondary, 20.0, 0.16);
    let on_secondary = ensure_contrast(temper_mineral(base.on_secondary, 16.0, 0.10), secondary, 4.6);
    let secondary_container = temper_mineral(base.secondary_container, 18.0, 0.18);
    let on_secondary_container = ensure_contrast(temper_mineral(base.on_secondary_container, 16.0, 0.10), secondary_container, 4.6);

    let tertiary = temper_mineral(base.tertiary, 26.0, 0.14);
    let on_tertiary = ensure_contrast(temper_mineral(base.on_tertiary, 18.0, 0.08), tertiary, 4.6);
    let tertiary_container = temper_mineral(base.tertiary_container, 22.0, 0.16);
    let on_tertiary_container = ensure_contrast(temper_mineral(base.on_tertiary_container, 18.0, 0.10), tertiary_container, 4.6);

    let inverse_surface = lerp_color(base.inverse_surface, if dark { MIST_LIGHT } else { MIST_DARK }, 0.20);
    let inverse_on_surface = ensure_contrast(base.inverse_on_surface, inverse_surface, 4.6);
    let inverse_primary = temper_mineral(base.inverse_primary, 30.0, 0.14);

    ColorScheme {
        primary,
        on_primary,
        primary_container,
        on_primary_container,
        secondary,
        on_secondary,
        secondary_container,
        on_secondary_container,
        tertiary,
        on_tertiary,
        tertiary_container,
        on_tertiary_container,
        surface,
        surface_dim,
        surface_bright,
        surface_container_lowest: lowest,
        surface_container_low: low,
        surface_container: mid,
        surface_container_high: high,
        surface_container_highest: highest,
        on_surface,
        on_surface_variant,
        outline,
        outline_variant,
        inverse_surface,
        inverse_on_surface,
        inverse_primary,
        ..*base
    }
}

/// Computes the calm milky frosted neutral body tone for a Sea Glass surface.
pub(super) fn neutral_body(theme: &Theme) -> Color32 {
    let s = &theme.scheme;
    if theme.dark {
        let base = lerp_color(s.surface_container_high, MIST_DARK, 0.28);
        let tinted = lerp_color(base, s.primary_container, 0.24);
        lerp_color(tinted, INK_DARK_MIST, 0.06)
    } else {
        let base = lerp_color(s.surface_bright, MIST_LIGHT, 0.34);
        lerp_color(base, s.primary_container, 0.14)
    }
}

/// Computes GPU and fallback optical parameters for a matte frosted Sea Glass surface.
///
/// `extra`:
/// - `x`: velvety sandblasted mineral micro-grain strength
/// - `y`: isotropic subsurface milky diffusion strength
/// - `z`: reserved (zero caustic hotspot)
/// - `w`: subtle shadow tint mix (quiet neutral shadow)
///
/// `tint_rgb`:
/// - `rgb`: pale mist-tinted edge & overcast diffusion colour (gamma space)
/// - `a`: dark mode flag (`1.0` dark, `0.0` light)
pub(super) fn params(theme: &Theme, variant: GlassVariant, large: bool, tint: Color32) -> Params {
    let dark = theme.dark;
    let neutral = neutral_body(theme);
    let mist_edge = if dark {
        lerp_color(lerp_color(INK_DARK_MIST, theme.scheme.primary, 0.22), neutral, 0.18)
    } else {
        lerp_color(Color32::WHITE, MIST_LIGHT, 0.35)
    };
    let [mr, mg, mb, _] = mist_edge.to_normalized_gamma_f32();
    let dark_flag = if dark { 1.0 } else { 0.0 };

    let mut p = match variant {
        GlassVariant::Regular => Params {
            style: GlassStyle::Sea,
            fill: premul(neutral, if dark { 0.42 } else { 0.62 }),
            body: neutral,
            saturation: if dark { 1.24 } else { 1.12 },
            blur_levels: 3,
            blur_offset: 1.75,
            blur_mix: 1.0,
            edge_band: 16.0,
            refraction: 1.2,
            dispersion: 0.0,
            specular: if dark { 0.10 } else { 0.14 },
            counter: 0.0,
            rim_dark: if dark { 0.14 } else { 0.06 },
            depth: if dark { 0.065 } else { 0.04 },
            dim_bright: 0.0,
            lum: (0.0, 1.0),
            shadow_alpha: if dark { 0.30 } else { 0.12 },
            extra: [
                if dark { 0.017 } else { 0.014 },
                if dark { 0.36 } else { 0.32 },
                0.0,
                0.10,
            ],
            tint_rgb: [mr, mg, mb, dark_flag],
        },
        GlassVariant::Clear => Params {
            style: GlassStyle::Sea,
            fill: premul(neutral, if dark { 0.24 } else { 0.32 }),
            body: neutral,
            saturation: 1.22,
            blur_levels: 3,
            blur_offset: 1.50,
            blur_mix: 0.65,
            edge_band: 16.0,
            refraction: 1.8,
            dispersion: 0.0,
            specular: if dark { 0.10 } else { 0.14 },
            counter: 0.0,
            rim_dark: if dark { 0.14 } else { 0.06 },
            depth: 0.045,
            dim_bright: 0.30,
            lum: (0.0, 1.0),
            shadow_alpha: if dark { 0.24 } else { 0.10 },
            extra: [
                if dark { 0.014 } else { 0.012 },
                if dark { 0.24 } else { 0.22 },
                0.0,
                0.08,
            ],
            tint_rgb: [mr, mg, mb, dark_flag],
        },
        GlassVariant::Tinted => Params {
            style: GlassStyle::Sea,
            fill: premul(tint, if dark { 0.58 } else { 0.70 }),
            body: tint,
            saturation: 1.18,
            blur_levels: 3,
            blur_offset: 1.75,
            blur_mix: 1.0,
            edge_band: 14.0,
            refraction: 0.9,
            dispersion: 0.0,
            specular: if dark { 0.09 } else { 0.12 },
            counter: 0.0,
            rim_dark: if dark { 0.14 } else { 0.07 },
            depth: 0.045,
            dim_bright: 0.0,
            lum: (0.0, 1.0),
            shadow_alpha: if dark { 0.34 } else { 0.14 },
            extra: [
                if dark { 0.016 } else { 0.013 },
                if dark { 0.26 } else { 0.24 },
                0.0,
                0.12,
            ],
            tint_rgb: [mr, mg, mb, dark_flag],
        },
    };
    if large {
        let a = (p.fill[3] + 0.08).min(0.84);
        let fill_color = if variant == GlassVariant::Tinted { tint } else { neutral };
        p.fill = premul(fill_color, a);
        p.refraction *= 1.15;
        p.edge_band *= 1.15;
        p.blur_offset = 1.85;
        p.shadow_alpha = (p.shadow_alpha * 1.15).min(0.46);
    }
    p
}
