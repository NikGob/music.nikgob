//! Unified tonal surface and control tokens for Sea Glass and Apple Liquid
//! Glass.
//!
//! Every token helper takes `&Theme` and returns `Option<...>`, returning
//! `None` immediately when `theme.glass.is_none()` so Material 3 Expressive
//! stays completely untouched. Content surfaces and inline controls paint with
//! lightweight tonal shapes (zero GPU blur passes), while floating glass
//! containers wrap their child UI in [`with_glass_scope`] so inner widgets
//! adapt cleanly with zero nested glass.

use egui::{Color32, Context, Id, Mesh, Painter, Pos2, Rect, Shape, Stroke, epaint::Vertex, pos2};
use material_colors::{color::Argb, hct::Hct};

use super::{GlassLook, GlassStyle, GlassVariant, inner_fill, label, label_variant, sea, tone};
use crate::{
    Theme,
    color::contrast_ratio,
    components::button::{Colors as ButtonColors, Style as ButtonStyle},
    lerp_color, over,
    tokens::shape,
};

fn scope_id() -> Id {
    Id::new("md3e-glass-scope-depth")
}

struct ScopeGuard<'a>(&'a Context);

impl Drop for ScopeGuard<'_> {
    fn drop(&mut self) {
        self.0.data_mut(|d| {
            let depth = d.get_temp::<usize>(scope_id()).unwrap_or(0);
            if depth <= 1 {
                d.remove::<usize>(scope_id());
            } else {
                d.insert_temp(scope_id(), depth - 1);
            }
        });
    }
}

/// Marks that child widgets are being rendered inside a Tier-2 GPU glass surface.
/// Re-entrant (depth-counted) via egui context temp data.
pub fn with_glass_scope<R>(ctx: &Context, f: impl FnOnce() -> R) -> R {
    ctx.data_mut(|d| {
        let depth = d.get_temp::<usize>(scope_id()).unwrap_or(0);
        d.insert_temp(scope_id(), depth.saturating_add(1));
    });
    let _guard = ScopeGuard(ctx);
    f()
}

/// Whether the current UI scope is inside a Tier-2 GPU glass surface.
pub fn in_glass(ctx: &Context) -> bool {
    ctx.data(|d| d.get_temp::<usize>(scope_id())).unwrap_or(0) > 0
}

fn from_hct(hue: f64, chroma: f64, tone: f64) -> Color32 {
    let a: Argb = Hct::from(hue.rem_euclid(360.0), chroma.max(0.0), tone.clamp(0.0, 100.0)).into();
    Color32::from_rgb(a.red, a.green, a.blue)
}

/// Composites premultiplied `fg` over opaque `bg` for contrast verification.
pub(super) fn composite_over(bg: Color32, fg: Color32) -> Color32 {
    let a = f32::from(fg.a()) / 255.0;
    let inv = 1.0 - a;
    let ch = |f: u8, b: u8| (f32::from(f) + f32::from(b) * inv).round().clamp(0.0, 255.0) as u8;
    Color32::from_rgb(ch(fg.r(), bg.r()), ch(fg.g(), bg.g()), ch(fg.b(), bg.b()))
}

fn best_ink(bg: Color32, light_ink: Color32, dark_ink: Color32) -> Color32 {
    if contrast_ratio(light_ink, bg) >= contrast_ratio(dark_ink, bg) { light_ink } else { dark_ink }
}

/// Sea-washed dynamic mineral palette derived from `theme.scheme` (Sea Glass)
/// or Apple neutral + crimson accent (Liquid Glass).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlassPalette {
    pub mist_bg: Color32,
    pub accent_fill: Color32,
    pub on_accent_fill: Color32,
    pub accent_soft: Color32,
    pub on_accent_soft: Color32,
    pub accent_stroke: Color32,
    pub hairline: Color32,
    pub hairline_hover: Color32,
    pub hairline_strong: Color32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct PaletteCacheKey {
    style: GlassStyle,
    variant: GlassVariant,
    reduce_transparency: bool,
    dark: bool,
    primary: Color32,
    surface: Color32,
    surface_container: Color32,
    surface_container_high: Color32,
    on_surface: Color32,
}

thread_local! {
    static PALETTE_CACHE: std::cell::Cell<Option<(PaletteCacheKey, GlassPalette)>> = const { std::cell::Cell::new(None) };
}

pub fn palette(theme: &Theme) -> Option<GlassPalette> {
    let look = theme.glass?;
    let s = &theme.scheme;
    let key = PaletteCacheKey {
        style: look.style,
        variant: look.variant,
        reduce_transparency: look.reduce_transparency,
        dark: theme.dark,
        primary: s.primary,
        surface: s.surface,
        surface_container: s.surface_container,
        surface_container_high: s.surface_container_high,
        on_surface: s.on_surface,
    };
    if let Some((cached_key, cached)) = PALETTE_CACHE.with(std::cell::Cell::get)
        && cached_key == key
    {
        return Some(cached);
    }
    let computed = compute_palette(theme, look);
    PALETTE_CACHE.with(|c| c.set(Some((key, computed))));
    Some(computed)
}

fn compute_palette(theme: &Theme, look: GlassLook) -> GlassPalette {
    let s = &theme.scheme;
    let dark = theme.dark;
    let boost = if look.reduce_transparency { 0.03 } else { 0.0 };

    if look.style == GlassStyle::Liquid {
        let mist_bg = s.surface;
        // Restrained Apple Music crimson tuned for >= 4.5:1 white ink contrast.
        let accent_fill = Color32::from_rgb(0xD7, 0x1E, 0x43);
        let on_accent_fill = Color32::WHITE;
        let accent_stroke = if dark {
            Color32::from_rgb(0xFF, 0x37, 0x5F)
        } else {
            Color32::from_rgb(0xD7, 0x00, 0x2B)
        };
        let accent_soft = if dark {
            over(s.surface_container, Color32::from_rgb(0xFF, 0x37, 0x5F), 0.18)
        } else {
            over(Color32::WHITE, Color32::from_rgb(0xFA, 0x2D, 0x48), 0.12)
        };
        let on_accent_soft = sea::ensure_contrast(
            if dark { Color32::from_rgb(0xFF, 0x6B, 0x87) } else { Color32::from_rgb(0xC8, 0x10, 0x2E) },
            accent_soft,
            4.6,
        );
        let edge_base = if dark { Color32::WHITE } else { Color32::BLACK };
        return GlassPalette {
            mist_bg,
            accent_fill,
            on_accent_fill,
            accent_soft,
            on_accent_soft,
            accent_stroke,
            hairline: edge_base.gamma_multiply(0.07 + boost),
            hairline_hover: edge_base.gamma_multiply(0.13 + boost),
            hairline_strong: edge_base.gamma_multiply((if dark { 0.18 } else { 0.16 }) + boost),
        };
    }

    // Sea Glass: coastal mineral palette derived softly from `theme.scheme`.
    let mist_bg = s.surface;
    let tinted = look.variant == GlassVariant::Tinted;
    let p_hct = Hct::new(Argb::new(255, s.primary.r(), s.primary.g(), s.primary.b()));
    let (accent_fill, raw_stroke, accent_soft) = if p_hct.get_chroma() < 8.0 {
        if dark {
            (
                sea::CELADON_DARK,
                sea::CELADON_STROKE_DARK,
                if tinted { Color32::from_rgb(0x2A, 0x45, 0x45) } else { Color32::from_rgb(0x26, 0x3D, 0x3D) },
            )
        } else {
            (
                sea::CELADON_LIGHT,
                sea::CELADON_LIGHT,
                if tinted { Color32::from_rgb(0xC4, 0xDC, 0xD8) } else { Color32::from_rgb(0xCF, 0xE3, 0xE0) },
            )
        }
    } else {
        let hue = p_hct.get_hue();
        let fill_c = p_hct.get_chroma().min(if dark { 28.0 } else { 34.0 });
        let fill_t = if dark { 58.0 } else { 40.0 };
        let anchor_fill = if dark { sea::CELADON_DARK } else { sea::CELADON_LIGHT };
        let fill = lerp_color(from_hct(hue, fill_c, fill_t), anchor_fill, 0.16);

        let stroke_c = p_hct.get_chroma().min(if dark { 30.0 } else { 34.0 });
        let stroke_t = if dark { 68.0 } else { 40.0 };
        let anchor_stroke = if dark { sea::CELADON_STROKE_DARK } else { sea::CELADON_LIGHT };
        let stroke = lerp_color(from_hct(hue, stroke_c, stroke_t), anchor_stroke, 0.16);

        let soft = if dark {
            lerp_color(s.surface_container_high, fill, if tinted { 0.28 } else { 0.22 })
        } else {
            lerp_color(sea::MIST_LIGHT, fill, if tinted { 0.24 } else { 0.18 })
        };
        (fill, stroke, soft)
    };

    let card_ref = if dark { s.surface_container_high } else { s.surface_container };
    let accent_stroke = sea::ensure_contrast(sea::ensure_contrast(raw_stroke, card_ref, 4.6), mist_bg, 4.6);
    let on_accent_fill = sea::ensure_contrast(
        best_ink(accent_fill, Color32::from_rgb(0xF5, 0xFA, 0xFA), Color32::from_rgb(0x0D, 0x18, 0x19)),
        accent_fill,
        4.6,
    );
    let on_accent_soft = sea::ensure_contrast(
        if dark {
            lerp_color(s.on_surface, accent_stroke, 0.20)
        } else {
            lerp_color(sea::INK_LIGHT_MIST, accent_fill, 0.28)
        },
        accent_soft,
        4.6,
    );
    let edge_base = if dark { sea::INK_DARK_MIST } else { sea::INK_LIGHT_MIST };
    GlassPalette {
        mist_bg,
        accent_fill,
        on_accent_fill,
        accent_soft,
        on_accent_soft,
        accent_stroke,
        hairline: edge_base.gamma_multiply((if dark { 0.075 } else { 0.08 }) + boost),
        hairline_hover: edge_base.gamma_multiply((if dark { 0.13 } else { 0.14 }) + boost),
        hairline_strong: edge_base.gamma_multiply((if dark { 0.16 } else { 0.17 }) + boost),
    }
}

fn sea_card_base(theme: &Theme, look: GlassLook) -> Color32 {
    let s = &theme.scheme;
    let tinted = look.variant == GlassVariant::Tinted;
    if theme.dark {
        let m = lerp_color(s.surface_container_low, sea::MIST_DARK, if tinted { 0.24 } else { 0.18 });
        over(m, sea::INK_DARK_MIST, 0.03)
    } else {
        lerp_color(s.surface_bright, sea::MIST_LIGHT, if tinted { 0.34 } else { 0.24 })
    }
}

/// Card surface tokens for Tier-1 content (zero GPU blur!).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CardTokens {
    pub fill: Color32,
    pub fill_hover: Color32,
    pub stroke: Stroke,
    pub stroke_hover: Stroke,
    pub radius: f32,
    pub cover_radius: f32,
    pub cover_rim: Stroke,
    pub shadow_alpha: f32,
}

/// `kind`: 0 = filled/default, 1 = elevated, 2 = outlined
pub fn card(theme: &Theme, kind: u8, in_glass: bool) -> Option<CardTokens> {
    let look = theme.glass?;
    let pal = palette(theme)?;
    let s = &theme.scheme;
    let dark = theme.dark;
    let reduce = look.reduce_transparency;

    if look.style == GlassStyle::Liquid {
        let cover_rim = Stroke::new(
            0.5,
            if dark { Color32::WHITE.gamma_multiply(0.08) } else { Color32::BLACK.gamma_multiply(0.06) },
        );
        if in_glass {
            return Some(CardTokens {
                fill: inner_fill(theme, if kind == 1 { 1.0 } else { 0.80 }),
                fill_hover: inner_fill(theme, if kind == 1 { 1.35 } else { 1.15 }),
                stroke: Stroke::new(0.5, pal.hairline),
                stroke_hover: Stroke::new(0.5, pal.hairline_hover),
                radius: 12.0,
                cover_radius: 8.0,
                cover_rim,
                shadow_alpha: 0.0,
            });
        }
        let (fill, fill_hover, stroke, stroke_hover, shadow_alpha) = match kind {
            1 => {
                let f = if dark { Color32::from_rgb(0x24, 0x24, 0x26) } else { Color32::WHITE };
                (
                    f,
                    over(f, s.on_surface, 0.04),
                    Stroke::new(0.5, pal.hairline),
                    Stroke::new(0.5, pal.hairline_hover),
                    if dark { 0.08 } else { 0.05 },
                )
            }
            2 => {
                let f = if reduce { s.surface_container_low } else { Color32::TRANSPARENT };
                let fh = if reduce {
                    over(s.surface_container_low, s.on_surface, 0.04)
                } else if dark {
                    Color32::WHITE.gamma_multiply(0.04)
                } else {
                    Color32::BLACK.gamma_multiply(0.03)
                };
                (
                    f,
                    fh,
                    Stroke::new(0.75, pal.hairline_strong),
                    Stroke::new(0.75, if dark { Color32::WHITE.gamma_multiply(0.24) } else { Color32::BLACK.gamma_multiply(0.22) }),
                    0.0,
                )
            }
            _ => {
                let f = if dark { Color32::from_rgb(0x1C, 0x1C, 0x1E) } else { Color32::from_rgb(0xF5, 0xF5, 0xF7) };
                (
                    f,
                    over(f, s.on_surface, 0.04),
                    Stroke::new(0.5, pal.hairline),
                    Stroke::new(0.5, pal.hairline_hover),
                    if dark { 0.06 } else { 0.04 },
                )
            }
        };
        return Some(CardTokens {
            fill,
            fill_hover,
            stroke,
            stroke_hover,
            radius: 12.0,
            cover_radius: 8.0,
            cover_rim,
            shadow_alpha,
        });
    }

    // Sea Glass: Dry-Frosted Sea-Salt tonal cards (zero GPU blur).
    let ink = if dark { sea::INK_DARK_MIST } else { sea::INK_LIGHT_MIST };
    let cover_rim = Stroke::new(0.5, ink.gamma_multiply(if dark { 0.10 } else { 0.08 }));
    if in_glass {
        return Some(CardTokens {
            fill: inner_fill(theme, if kind == 1 { 1.0 } else { 0.80 }),
            fill_hover: inner_fill(theme, if kind == 1 { 1.35 } else { 1.15 }),
            stroke: Stroke::new(0.75, pal.hairline),
            stroke_hover: Stroke::new(0.75, pal.hairline_hover),
            radius: 16.0,
            cover_radius: 10.0,
            cover_rim,
            shadow_alpha: 0.0,
        });
    }
    let base = sea_card_base(theme, look);
    let clear_alpha = if look.variant == GlassVariant::Clear && !reduce { 0.92 } else { 1.0 };
    let (fill, fill_hover, stroke, stroke_hover, shadow_alpha) = match kind {
        1 => {
            let f = if dark { over(base, ink, 0.04) } else { lerp_color(base, Color32::WHITE, 0.40) };
            let fh = if dark { over(f, ink, 0.05) } else { over(f, ink, 0.03) };
            (
                f.gamma_multiply(clear_alpha),
                fh.gamma_multiply(clear_alpha),
                Stroke::new(1.0, pal.hairline),
                Stroke::new(1.0, pal.hairline_hover),
                if dark { 0.10 } else { 0.05 },
            )
        }
        2 => {
            let f = if reduce { base } else { ink.gamma_multiply(if dark { 0.035 } else { 0.03 }) };
            let fh = if reduce { over(base, ink, 0.05) } else { ink.gamma_multiply(if dark { 0.065 } else { 0.055 }) };
            (
                f,
                fh,
                Stroke::new(1.0, pal.hairline_strong),
                Stroke::new(1.0, ink.gamma_multiply(0.22)),
                0.0,
            )
        }
        _ => {
            let fh = over(base, ink, if dark { 0.045 } else { 0.035 });
            (
                base.gamma_multiply(clear_alpha),
                fh.gamma_multiply(clear_alpha),
                Stroke::new(1.0, pal.hairline),
                Stroke::new(1.0, pal.hairline_hover),
                if dark { 0.08 } else { 0.04 },
            )
        }
    };
    Some(CardTokens {
        fill,
        fill_hover,
        stroke,
        stroke_hover,
        radius: 16.0,
        cover_radius: 10.0,
        cover_rim,
        shadow_alpha,
    })
}

/// Harmonized wash for colorful feature tiles (`mix`, `liked_playlist`, `wave`, `worlds` stage).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TileTokens {
    pub fill: Color32,
    pub fg: Color32,
    pub stroke: Stroke,
    pub radius: f32,
}

pub fn tile_wash(theme: &Theme, raw_accent: Color32, is_liked: bool, is_wave: bool) -> Option<TileTokens> {
    let look = theme.glass?;
    let pal = palette(theme)?;
    let s = &theme.scheme;
    let dark = theme.dark;

    if look.style == GlassStyle::Liquid {
        let fill = if is_liked {
            if dark { Color32::from_rgb(0x8C, 0x1B, 0x34) } else { Color32::from_rgb(0xD7, 0x1E, 0x43) }
        } else if is_wave {
            if dark { Color32::from_rgb(0x28, 0x26, 0x36) } else { Color32::from_rgb(0xE8, 0xE7, 0xF0) }
        } else {
            lerp_color(raw_accent, s.surface_container, if dark { 0.22 } else { 0.14 })
        };
        let fg = sea::ensure_contrast(
            best_ink(fill, Color32::from_rgb(0xF5, 0xF5, 0xF7), Color32::from_rgb(0x1D, 0x1D, 0x1F)),
            fill,
            4.6,
        );
        return Some(TileTokens {
            fill,
            fg,
            stroke: Stroke::new(0.5, pal.hairline),
            radius: 12.0,
        });
    }

    // Sea Glass: temper feature tile colours into calm sea-washed mineral washes.
    let src = if is_liked {
        s.primary_container
    } else if is_wave {
        s.tertiary_container
    } else {
        raw_accent
    };
    let card_base = sea_card_base(theme, look);
    let tempered = sea::temper_mineral(src, if dark { 24.0 } else { 28.0 }, 0.22);
    let fill = lerp_color(tempered, card_base, if is_liked || is_wave { 0.22 } else { 0.28 });
    let fg = sea::ensure_contrast(best_ink(fill, sea::INK_DARK_MIST, sea::INK_LIGHT_MIST), fill, 4.6);
    Some(TileTokens {
        fill,
        fg,
        stroke: Stroke::new(1.0, pal.hairline_hover.gamma_multiply(0.80)),
        radius: 16.0,
    })
}

/// Track row / ListItem tokens.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RowTokens {
    pub fill: Color32,
    pub hover_fill: Color32,
    pub active_fill: Color32,
    pub active_fg: Color32,
    pub stroke: Stroke,
    pub radius: f32,
    pub cover_scrim: Color32,
}

pub fn row(theme: &Theme, in_glass: bool) -> Option<RowTokens> {
    let look = theme.glass?;
    let pal = palette(theme)?;
    let dark = theme.dark;
    let backdrop = if in_glass { tone(theme) } else { pal.mist_bg };

    if look.style == GlassStyle::Liquid {
        let hover_fill = if in_glass {
            inner_fill(theme, 0.90)
        } else if dark {
            Color32::WHITE.gamma_multiply(0.06)
        } else {
            Color32::BLACK.gamma_multiply(0.045)
        };
        let active_fill = if in_glass {
            inner_fill(theme, 0.95)
        } else {
            pal.accent_stroke.gamma_multiply(if dark { 0.14 } else { 0.10 })
        };
        let eff_bg = composite_over(backdrop, active_fill);
        let active_fg = sea::ensure_contrast(pal.accent_stroke, eff_bg, 4.6);
        return Some(RowTokens {
            fill: Color32::TRANSPARENT,
            hover_fill,
            active_fill,
            active_fg,
            stroke: Stroke::new(0.5, pal.hairline),
            radius: 10.0,
            cover_scrim: Color32::from_black_alpha(96),
        });
    }

    let ink = if dark { sea::INK_DARK_MIST } else { sea::INK_LIGHT_MIST };
    let hover_fill = if in_glass {
        inner_fill(theme, 0.85)
    } else {
        ink.gamma_multiply(if dark { 0.06 } else { 0.05 })
    };
    let active_fill = if in_glass {
        pal.accent_fill.gamma_multiply(if dark { 0.22 } else { 0.16 })
    } else {
        pal.accent_fill.gamma_multiply(if dark { 0.15 } else { 0.12 })
    };
    let eff_bg = composite_over(backdrop, active_fill);
    let active_fg = sea::ensure_contrast(pal.accent_stroke, eff_bg, 4.6);
    Some(RowTokens {
        fill: Color32::TRANSPARENT,
        hover_fill,
        active_fill,
        active_fg,
        stroke: Stroke::new(0.75, pal.hairline),
        radius: 12.0,
        cover_scrim: Color32::from_rgb(18, 26, 28).gamma_multiply(0.38),
    })
}

/// Filter/Assist/Input chip tokens (capsule, zero GPU blur!).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ChipTokens {
    pub fill: Color32,
    pub fg: Color32,
    pub stroke: Stroke,
    pub radius: f32,
}

pub fn chip(theme: &Theme, selected: bool, enabled: bool, in_glass: bool) -> Option<ChipTokens> {
    let look = theme.glass?;
    let pal = palette(theme)?;
    let s = &theme.scheme;
    let dark = theme.dark;

    if !enabled {
        return Some(ChipTokens {
            fill: s.on_surface.gamma_multiply(0.06),
            fg: s.on_surface.gamma_multiply(0.38),
            stroke: Stroke::new(0.75, pal.hairline.gamma_multiply(0.60)),
            radius: shape::FULL,
        });
    }

    let stroke_w = if look.style == GlassStyle::Liquid { 0.5 } else { 0.75 };
    if selected {
        return Some(ChipTokens {
            fill: pal.accent_soft,
            fg: pal.on_accent_soft,
            stroke: Stroke::new(stroke_w, pal.accent_stroke.gamma_multiply(0.28)),
            radius: shape::FULL,
        });
    }

    let fill = if in_glass {
        inner_fill(theme, if look.style == GlassStyle::Liquid { 0.80 } else { 0.75 })
    } else if look.style == GlassStyle::Liquid {
        if dark { Color32::WHITE.gamma_multiply(0.08) } else { Color32::BLACK.gamma_multiply(0.05) }
    } else if dark {
        sea::INK_DARK_MIST.gamma_multiply(0.065)
    } else {
        sea::INK_LIGHT_MIST.gamma_multiply(0.055)
    };
    let fg = if in_glass { label(theme) } else { s.on_surface };
    let stroke = if look.style == GlassStyle::Liquid {
        Stroke::new(0.5, pal.hairline)
    } else {
        Stroke::new(0.75, pal.hairline_hover.gamma_multiply(0.85))
    };
    Some(ChipTokens { fill, fg, stroke, radius: shape::FULL })
}

/// Segmented control (`ConnectedGroup` & `connected_shown`) tokens (zero GPU blur!).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SegmentedTokens {
    pub track_fill: Color32,
    pub track_stroke: Stroke,
    pub thumb_fill: Color32,
    pub thumb_stroke: Stroke,
    pub active_fg: Color32,
    pub inactive_fg: Color32,
    pub thumb_shadow_alpha: f32,
}

pub fn segmented(theme: &Theme, in_glass: bool) -> Option<SegmentedTokens> {
    let look = theme.glass?;
    let pal = palette(theme)?;
    let s = &theme.scheme;
    let dark = theme.dark;

    if look.style == GlassStyle::Liquid {
        let track_fill = if in_glass {
            inner_fill(theme, 0.95)
        } else if dark {
            Color32::WHITE.gamma_multiply(0.08)
        } else {
            Color32::BLACK.gamma_multiply(0.06)
        };
        let thumb_fill = if dark { Color32::from_rgb(0x3A, 0x3A, 0x3C) } else { Color32::WHITE };
        let active_fg = if dark { Color32::from_rgb(0xF5, 0xF5, 0xF7) } else { Color32::from_rgb(0x1D, 0x1D, 0x1F) };
        return Some(SegmentedTokens {
            track_fill,
            track_stroke: Stroke::new(0.5, pal.hairline),
            thumb_fill,
            thumb_stroke: Stroke::new(
                0.5,
                if dark { Color32::WHITE.gamma_multiply(0.10) } else { Color32::BLACK.gamma_multiply(0.06) },
            ),
            active_fg,
            inactive_fg: if in_glass { label_variant(theme) } else { s.on_surface_variant },
            thumb_shadow_alpha: if dark { 0.10 } else { 0.12 },
        });
    }

    let track_fill = if in_glass {
        inner_fill(theme, 0.85)
    } else if dark {
        sea::INK_DARK_MIST.gamma_multiply(0.055)
    } else {
        sea::INK_LIGHT_MIST.gamma_multiply(0.05)
    };
    Some(SegmentedTokens {
        track_fill,
        track_stroke: Stroke::new(0.75, pal.hairline),
        thumb_fill: pal.accent_soft,
        thumb_stroke: Stroke::new(0.75, pal.accent_stroke.gamma_multiply(0.22)),
        active_fg: pal.on_accent_soft,
        inactive_fg: if in_glass { label_variant(theme) } else { s.on_surface_variant },
        thumb_shadow_alpha: if dark { 0.06 } else { 0.04 },
    })
}

/// Button / IconButton / SplitButton colors when caller didn't override `.colors(...)`.
pub fn button(
    theme: &Theme,
    style: ButtonStyle,
    toggle: Option<bool>,
    enabled: bool,
    in_glass: bool,
) -> Option<ButtonColors> {
    let look = theme.glass?;
    let pal = palette(theme)?;
    let s = &theme.scheme;
    let dark = theme.dark;

    if !enabled {
        let has_container = !matches!(style, ButtonStyle::Outlined | ButtonStyle::Text | ButtonStyle::Standard);
        return Some(ButtonColors {
            container: if has_container { s.on_surface.gamma_multiply(0.10) } else { Color32::TRANSPARENT },
            content: s.on_surface.gamma_multiply(0.38),
            border: if style == ButtonStyle::Outlined { s.on_surface.gamma_multiply(0.12) } else { Color32::TRANSPARENT },
        });
    }

    let c = |container, content, border| ButtonColors { container, content, border };
    let elevated_fill = card(theme, 1, in_glass).map_or(s.surface_container_low, |ct| ct.fill);

    if look.style == GlassStyle::Liquid {
        let out = match (style, toggle) {
            (ButtonStyle::Filled, None) => c(
                if in_glass { inner_fill(theme, 1.05) } else { s.secondary_container },
                pal.accent_stroke,
                Color32::TRANSPARENT,
            ),
            (ButtonStyle::Filled, Some(true)) => c(pal.accent_fill, pal.on_accent_fill, Color32::TRANSPARENT),
            (ButtonStyle::Filled, Some(false)) => c(
                if in_glass { inner_fill(theme, 0.90) } else { s.secondary_container },
                if in_glass { label(theme) } else { s.on_surface },
                Color32::TRANSPARENT,
            ),
            (ButtonStyle::Tonal, Some(true)) => c(pal.accent_soft, pal.on_accent_soft, Color32::TRANSPARENT),
            (ButtonStyle::Tonal, _) => c(
                if in_glass {
                    inner_fill(theme, 1.0)
                } else if dark {
                    Color32::WHITE.gamma_multiply(0.10)
                } else {
                    Color32::BLACK.gamma_multiply(0.06)
                },
                if in_glass { label(theme) } else { s.on_surface },
                Color32::TRANSPARENT,
            ),
            (ButtonStyle::Elevated, Some(true)) => c(pal.accent_fill, pal.on_accent_fill, Color32::TRANSPARENT),
            (ButtonStyle::Elevated, _) => c(elevated_fill, pal.accent_stroke, pal.hairline),
            (ButtonStyle::Outlined, Some(true)) => c(pal.accent_soft, pal.on_accent_soft, pal.accent_stroke.gamma_multiply(0.30)),
            (ButtonStyle::Outlined, _) => c(
                Color32::TRANSPARENT,
                if in_glass { label(theme) } else { s.on_surface },
                pal.hairline_strong,
            ),
            (ButtonStyle::Text, _) => c(Color32::TRANSPARENT, pal.accent_stroke, Color32::TRANSPARENT),
            (ButtonStyle::Standard, Some(true)) => c(Color32::TRANSPARENT, pal.accent_stroke, Color32::TRANSPARENT),
            (ButtonStyle::Standard, _) => c(
                Color32::TRANSPARENT,
                if in_glass { label_variant(theme) } else { s.on_surface_variant },
                Color32::TRANSPARENT,
            ),
        };
        return Some(out);
    }

    // Sea Glass: matte mineral tonal buttons (zero GPU glass-on-glass).
    let rest_fill = if in_glass {
        inner_fill(theme, 0.95)
    } else if dark {
        sea::INK_DARK_MIST.gamma_multiply(0.07)
    } else {
        sea::INK_LIGHT_MIST.gamma_multiply(0.06)
    };
    let out = match (style, toggle) {
        (ButtonStyle::Filled, Some(false)) => c(rest_fill, if in_glass { label(theme) } else { s.on_surface }, pal.hairline),
        (ButtonStyle::Filled, _) => c(
            pal.accent_fill,
            pal.on_accent_fill,
            if dark { Color32::WHITE.gamma_multiply(0.08) } else { Color32::TRANSPARENT },
        ),
        (ButtonStyle::Tonal, Some(true)) => c(pal.accent_fill, pal.on_accent_fill, Color32::TRANSPARENT),
        (ButtonStyle::Tonal, _) => c(
            if in_glass { inner_fill(theme, 1.05) } else { pal.accent_soft },
            if in_glass { label(theme) } else { pal.on_accent_soft },
            pal.hairline,
        ),
        (ButtonStyle::Elevated, Some(true)) => c(pal.accent_fill, pal.on_accent_fill, Color32::TRANSPARENT),
        (ButtonStyle::Elevated, _) => c(elevated_fill, pal.accent_stroke, pal.hairline),
        (ButtonStyle::Outlined, Some(true)) => c(pal.accent_soft, pal.on_accent_soft, pal.accent_stroke.gamma_multiply(0.28)),
        (ButtonStyle::Outlined, _) => c(
            Color32::TRANSPARENT,
            if in_glass { label(theme) } else { s.on_surface },
            pal.hairline_strong,
        ),
        (ButtonStyle::Text, _) => c(Color32::TRANSPARENT, pal.accent_stroke, Color32::TRANSPARENT),
        (ButtonStyle::Standard, Some(true)) => c(Color32::TRANSPARENT, pal.accent_stroke, Color32::TRANSPARENT),
        (ButtonStyle::Standard, _) => c(
            Color32::TRANSPARENT,
            if in_glass { label_variant(theme) } else { s.on_surface_variant },
            Color32::TRANSPARENT,
        ),
    };
    Some(out)
}

/// Hero Play/Pause button colors inside floating player / Now Playing (matte mineral in Sea, zero glass-on-glass).
pub fn hero_button(theme: &Theme) -> Option<ButtonColors> {
    let look = theme.glass?;
    let pal = palette(theme)?;
    if look.style == GlassStyle::Liquid {
        return Some(ButtonColors {
            container: inner_fill(theme, 1.30),
            content: label(theme),
            border: Color32::TRANSPARENT,
        });
    }
    let container = pal.accent_fill;
    let content = pal.on_accent_fill;
    let border = if theme.dark {
        Color32::WHITE.gamma_multiply(0.10)
    } else {
        Color32::BLACK.gamma_multiply(0.06)
    };
    Some(ButtonColors { container, content, border })
}

/// Toggle icon button inside floating glass (Shuffle, Repeat, Lyrics, Queue).
pub fn toggle_in_glass(theme: &Theme, selected: bool) -> Option<ButtonColors> {
    let look = theme.glass?;
    let pal = palette(theme)?;
    if !selected {
        return Some(ButtonColors {
            container: Color32::TRANSPARENT,
            content: label(theme).gamma_multiply(if look.style == GlassStyle::Liquid { 0.82 } else { 0.80 }),
            border: Color32::TRANSPARENT,
        });
    }
    let container = if look.style == GlassStyle::Liquid {
        inner_fill(theme, 1.05)
    } else {
        pal.accent_fill.gamma_multiply(if theme.dark { 0.22 } else { 0.16 })
    };
    let eff = composite_over(tone(theme), container);
    let content = sea::ensure_contrast(pal.accent_stroke, eff, 4.6);
    Some(ButtonColors { container, content, border: Color32::TRANSPARENT })
}

/// Switch tokens (zero GPU blur!).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SwitchTokens {
    pub track_off: Color32,
    pub track_on: Color32,
    pub track_off_stroke: Stroke,
    pub thumb_off: Color32,
    pub thumb_on: Color32,
    pub icon_off: Color32,
    pub icon_on: Color32,
}

pub fn switch(theme: &Theme, in_glass: bool) -> Option<SwitchTokens> {
    let look = theme.glass?;
    let pal = palette(theme)?;
    let dark = theme.dark;

    if look.style == GlassStyle::Liquid {
        let track_off = if in_glass {
            inner_fill(theme, 1.0)
        } else if dark {
            Color32::WHITE.gamma_multiply(0.16)
        } else {
            Color32::BLACK.gamma_multiply(0.12)
        };
        return Some(SwitchTokens {
            track_off,
            track_on: if dark { Color32::from_rgb(0x30, 0xB4, 0x52) } else { Color32::from_rgb(0x28, 0xA7, 0x45) },
            track_off_stroke: Stroke::new(0.5, pal.hairline),
            thumb_off: Color32::WHITE,
            thumb_on: Color32::WHITE,
            icon_off: Color32::from_rgb(0x6E, 0x6E, 0x73),
            icon_on: Color32::from_rgb(0x1B, 0x7E, 0x34),
        });
    }

    let track_off = if in_glass {
        inner_fill(theme, 0.90)
    } else if dark {
        sea::INK_DARK_MIST.gamma_multiply(0.10)
    } else {
        sea::INK_LIGHT_MIST.gamma_multiply(0.10)
    };
    let thumb_on = if dark { Color32::from_rgb(0xEE, 0xF5, 0xF4) } else { Color32::WHITE };
    let icon_on = sea::ensure_contrast(
        if dark { Color32::from_rgb(0x14, 0x22, 0x23) } else { pal.accent_fill },
        thumb_on,
        4.6,
    );
    Some(SwitchTokens {
        track_off,
        track_on: pal.accent_fill,
        track_off_stroke: Stroke::new(1.0, pal.hairline_strong),
        thumb_off: if dark { Color32::from_rgb(0x8F, 0xA2, 0xA4) } else { Color32::from_rgb(0x6E, 0x82, 0x84) },
        thumb_on,
        icon_off: if dark { Color32::from_rgb(0x16, 0x20, 0x22) } else { Color32::WHITE },
        icon_on,
    })
}

/// Checkbox tokens.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CheckboxTokens {
    pub fill_on: Color32,
    pub check_fg: Color32,
    pub stroke_off: Stroke,
    pub radius: f32,
}

pub fn checkbox(theme: &Theme) -> Option<CheckboxTokens> {
    let look = theme.glass?;
    let pal = palette(theme)?;
    let stroke_base = if look.style == GlassStyle::Liquid {
        if theme.dark { Color32::WHITE } else { Color32::BLACK }
    } else if theme.dark {
        sea::INK_DARK_MIST
    } else {
        sea::INK_LIGHT_MIST
    };
    Some(CheckboxTokens {
        fill_on: pal.accent_fill,
        check_fg: pal.on_accent_fill,
        stroke_off: Stroke::new(1.5, stroke_base.gamma_multiply(0.34)),
        radius: 5.0,
    })
}

/// TextField tokens (eliminates opaque notch box inside glass dialogs!).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextFieldTokens {
    pub fill: Color32,
    pub stroke: Stroke,
    pub stroke_focus: Stroke,
    pub fg: Color32,
    pub placeholder: Color32,
    pub radius: f32,
}

pub fn text_field(theme: &Theme, focused: bool, error: bool, in_glass: bool) -> Option<TextFieldTokens> {
    let look = theme.glass?;
    let pal = palette(theme)?;
    let s = &theme.scheme;
    let dark = theme.dark;

    let fill = if in_glass {
        inner_fill(theme, if focused { 1.10 } else { 0.90 })
    } else if look.style == GlassStyle::Liquid {
        if dark { Color32::from_rgb(0x1C, 0x1C, 0x1E) } else { Color32::from_rgb(0xF2, 0xF2, 0xF5) }
    } else if look.reduce_transparency {
        s.surface_container_low
    } else if dark {
        sea::INK_DARK_MIST.gamma_multiply(if focused { 0.08 } else { 0.055 })
    } else {
        Color32::WHITE.gamma_multiply(0.80)
    };

    Some(TextFieldTokens {
        fill,
        stroke: Stroke::new(1.0, if error { s.error } else { pal.hairline_strong }),
        stroke_focus: Stroke::new(1.5, if error { s.error } else { pal.accent_stroke }),
        fg: if in_glass { label(theme) } else { s.on_surface },
        placeholder: if in_glass { label_variant(theme) } else { s.on_surface_variant },
        radius: 12.0,
    })
}

/// Unified Slider tokens (zero GPU blur!).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SliderTokens {
    pub active: Color32,
    pub inactive: Color32,
    pub inactive_stroke: Stroke,
    pub handle: Color32,
    pub stop_dot: Color32,
    pub track_height: f32,
    pub wave_amplitude: f32,
    pub handle_w_rest: f32,
    pub handle_w_press: f32,
    pub handle_h_rest: f32,
    pub handle_h_hover: f32,
    pub tooltip_fill: Color32,
    pub tooltip_stroke: Stroke,
    pub tooltip_fg: Color32,
    pub linear_apple: bool,
}

pub fn slider(theme: &Theme, in_glass: bool) -> Option<SliderTokens> {
    let look = theme.glass?;
    let pal = palette(theme)?;
    let (tooltip_fill, tooltip_fg, tooltip_stroke) = tooltip(theme)?;
    let dark = theme.dark;

    if look.style == GlassStyle::Liquid {
        let lbl = label(theme);
        return Some(SliderTokens {
            active: lbl.gamma_multiply(if dark { 0.90 } else { 0.86 }),
            inactive: lbl.gamma_multiply(if dark { 0.22 } else { 0.16 }),
            inactive_stroke: Stroke::NONE,
            handle: Color32::WHITE,
            stop_dot: Color32::TRANSPARENT,
            track_height: 4.0,
            wave_amplitude: 0.0,
            handle_w_rest: 10.0,
            handle_w_press: 18.0,
            handle_h_rest: 10.0,
            handle_h_hover: 12.0,
            tooltip_fill,
            tooltip_stroke,
            tooltip_fg,
            linear_apple: true,
        });
    }

    let lbl = label(theme);
    let inactive = if in_glass {
        lbl.gamma_multiply(if dark { 0.16 } else { 0.14 })
    } else if dark {
        sea::INK_DARK_MIST.gamma_multiply(0.15)
    } else {
        sea::INK_LIGHT_MIST.gamma_multiply(0.13)
    };
    let handle = if dark {
        lerp_color(pal.accent_stroke, Color32::WHITE, 0.44)
    } else {
        lerp_color(pal.accent_stroke, theme.scheme.on_surface, 0.25)
    };
    Some(SliderTokens {
        active: pal.accent_stroke,
        inactive,
        inactive_stroke: Stroke::new(0.5, lbl.gamma_multiply(if dark { 0.07 } else { 0.06 })),
        handle,
        stop_dot: pal.accent_stroke.gamma_multiply(0.42),
        track_height: 6.0,
        wave_amplitude: 2.6,
        handle_w_rest: 3.5,
        handle_w_press: 2.5,
        handle_h_rest: 18.0,
        handle_h_hover: 22.0,
        tooltip_fill,
        tooltip_stroke,
        tooltip_fg,
        linear_apple: false,
    })
}

/// NavRail active destination capsule inside glass rail (zero glass-on-glass!).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RailTokens {
    pub active_fill: Color32,
    pub active_stroke: Stroke,
    pub active_fg: Color32,
    pub inactive_fg: Color32,
    pub fab_fill: Color32,
    pub fab_stroke: Stroke,
    pub fab_fg: Color32,
}

pub fn rail(theme: &Theme) -> Option<RailTokens> {
    let look = theme.glass?;
    let pal = palette(theme)?;

    if look.style == GlassStyle::Liquid {
        let active_fill = inner_fill(theme, 0.90);
        let eff = composite_over(tone(theme), active_fill);
        let active_fg = sea::ensure_contrast(pal.accent_stroke, eff, 4.6);
        return Some(RailTokens {
            active_fill,
            active_stroke: Stroke::NONE,
            active_fg,
            inactive_fg: label_variant(theme),
            fab_fill: inner_fill(theme, 1.15),
            fab_stroke: Stroke::new(0.5, pal.hairline),
            fab_fg: label(theme),
        });
    }

    let active_fill = if look.reduce_transparency {
        pal.accent_soft
    } else {
        pal.accent_soft.gamma_multiply(0.88)
    };
    let eff = composite_over(tone(theme), active_fill);
    let active_fg = sea::ensure_contrast(pal.on_accent_soft, eff, 4.6);
    Some(RailTokens {
        active_fill,
        active_stroke: Stroke::new(0.75, pal.accent_stroke.gamma_multiply(0.22)),
        active_fg,
        inactive_fg: label_variant(theme),
        fab_fill: pal.accent_fill,
        fab_stroke: Stroke::new(
            0.75,
            if theme.dark { Color32::WHITE.gamma_multiply(0.10) } else { Color32::BLACK.gamma_multiply(0.06) },
        ),
        fab_fg: pal.on_accent_fill,
    })
}

/// AppBar / sticky table header backing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AppBarTokens {
    pub fill: Color32,
    pub bottom_stroke: Stroke,
}

pub fn app_bar(theme: &Theme, scrolled: bool) -> Option<AppBarTokens> {
    let look = theme.glass?;
    let pal = palette(theme)?;
    if !scrolled {
        return Some(AppBarTokens { fill: Color32::TRANSPARENT, bottom_stroke: Stroke::NONE });
    }
    let alpha = if look.reduce_transparency { 1.0 } else { 0.93 };
    let fill = if look.style == GlassStyle::Liquid {
        theme.scheme.surface.gamma_multiply(alpha)
    } else {
        sea_card_base(theme, look).gamma_multiply(alpha)
    };
    Some(AppBarTokens { fill, bottom_stroke: Stroke::new(0.5, pal.hairline) })
}

/// Divider hairline (`0.5px` translucent).
pub fn divider(theme: &Theme, in_glass: bool) -> Option<Stroke> {
    let pal = palette(theme)?;
    let color = if in_glass {
        label_variant(theme).gamma_multiply(0.22)
    } else {
        pal.hairline_hover.gamma_multiply(0.90)
    };
    Some(Stroke::new(0.5, color))
}

/// Modal scrim (airy coastal mist in light Sea Glass, airy white in light Liquid Glass, deep slate/black in dark).
pub fn scrim(theme: &Theme, alpha: f32) -> Option<Color32> {
    let look = theme.glass?;
    let a = alpha.clamp(0.0, 1.0);
    let col = if look.style == GlassStyle::Liquid {
        if theme.dark {
            Color32::BLACK.gamma_multiply(0.42 * a)
        } else {
            Color32::WHITE.gamma_multiply(0.38 * a)
        }
    } else if theme.dark {
        Color32::from_rgb(0x09, 0x0F, 0x11).gamma_multiply(0.46 * a)
    } else {
        Color32::from_rgb(0xE6, 0xEF, 0xEE).gamma_multiply(0.46 * a)
    };
    Some(col)
}

/// Small overlay pill button over artwork (`more_button` on cards).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OverlayPillTokens {
    pub fill: Color32,
    pub fg: Color32,
    pub stroke: Stroke,
}

pub fn overlay_pill(theme: &Theme) -> Option<OverlayPillTokens> {
    let look = theme.glass?;
    let pal = palette(theme)?;
    let reduce = look.reduce_transparency;

    if look.style == GlassStyle::Liquid {
        return Some(if theme.dark {
            OverlayPillTokens {
                fill: Color32::BLACK.gamma_multiply(if reduce { 0.92 } else { 0.62 }),
                fg: Color32::WHITE,
                stroke: Stroke::new(0.5, Color32::WHITE.gamma_multiply(0.14)),
            }
        } else {
            OverlayPillTokens {
                fill: Color32::WHITE.gamma_multiply(if reduce { 0.96 } else { 0.86 }),
                fg: Color32::from_rgb(0x1D, 0x1D, 0x1F),
                stroke: Stroke::new(0.5, Color32::BLACK.gamma_multiply(0.10)),
            }
        });
    }

    Some(if theme.dark {
        OverlayPillTokens {
            fill: Color32::from_rgb(0x1E, 0x2B, 0x2E).gamma_multiply(if reduce { 0.96 } else { 0.82 }),
            fg: sea::INK_DARK_MIST,
            stroke: Stroke::new(0.75, pal.hairline_hover),
        }
    } else {
        OverlayPillTokens {
            fill: Color32::from_rgb(0xF4, 0xF8, 0xF8).gamma_multiply(if reduce { 0.96 } else { 0.86 }),
            fg: sea::INK_LIGHT_MIST,
            stroke: Stroke::new(0.75, pal.hairline_hover),
        }
    })
}

/// Small metadata/quality badge pill (`library.rs` meta/stream/temp badges).
pub fn badge_pill(theme: &Theme, accent: bool) -> Option<(Color32, Color32, Stroke)> {
    let look = theme.glass?;
    let pal = palette(theme)?;
    if accent {
        return Some((pal.accent_soft, pal.on_accent_soft, Stroke::new(0.5, pal.accent_stroke.gamma_multiply(0.24))));
    }
    let fill = if look.style == GlassStyle::Liquid {
        if theme.dark { Color32::WHITE.gamma_multiply(0.09) } else { Color32::BLACK.gamma_multiply(0.06) }
    } else if theme.dark {
        sea::INK_DARK_MIST.gamma_multiply(0.08)
    } else {
        sea::INK_LIGHT_MIST.gamma_multiply(0.07)
    };
    Some((fill, theme.scheme.on_surface_variant, Stroke::new(0.5, pal.hairline)))
}

/// Tooltip / chart callout bubble tokens.
pub fn tooltip(theme: &Theme) -> Option<(Color32, Color32, Stroke)> {
    let look = theme.glass?;
    let pal = palette(theme)?;
    let s = &theme.scheme;
    let alpha = if look.reduce_transparency { 1.0 } else { 0.95 };

    if look.style == GlassStyle::Liquid {
        let opaque = if theme.dark { Color32::from_rgb(0x28, 0x28, 0x2B) } else { Color32::from_rgb(0xFA, 0xFA, 0xFC) };
        let fg = if theme.dark { Color32::from_rgb(0xF5, 0xF5, 0xF7) } else { Color32::from_rgb(0x1D, 0x1D, 0x1F) };
        let stroke = Stroke::new(
            0.5,
            if theme.dark { Color32::WHITE.gamma_multiply(0.12) } else { Color32::BLACK.gamma_multiply(0.10) },
        );
        return Some((opaque.gamma_multiply(alpha), fg, stroke));
    }

    let opaque = if theme.dark {
        lerp_color(s.surface_container_highest, sea::MIST_DARK, 0.40)
    } else {
        lerp_color(s.surface_bright, sea::MIST_LIGHT, 0.45)
    };
    let fg = sea::ensure_contrast(if theme.dark { sea::INK_DARK_MIST } else { sea::INK_LIGHT_MIST }, opaque, 4.6);
    Some((opaque.gamma_multiply(alpha), fg, Stroke::new(0.75, pal.hairline_hover)))
}

/// Settled frosted glass tone for smooth Now Playing container-transform origin.
pub fn transition_origin(theme: &Theme) -> Option<Color32> {
    theme.glass?;
    Some(tone(theme))
}

fn radial_mist_mesh(center: Pos2, radius: f32, color: Color32, peak_alpha: f32) -> Mesh {
    const SEGMENTS: usize = 24;
    let mut mesh = Mesh::default();
    if radius <= 1.0 || peak_alpha <= 0.001 {
        return mesh;
    }
    let c0 = color.gamma_multiply(peak_alpha);
    let c1 = color.gamma_multiply(peak_alpha * 0.36);
    let c2 = Color32::TRANSPARENT;
    mesh.vertices.push(Vertex { pos: center, uv: egui::epaint::WHITE_UV, color: c0 });
    for i in 0..SEGMENTS {
        let a = std::f32::consts::TAU * (i as f32) / (SEGMENTS as f32);
        let (sa, ca) = a.sin_cos();
        mesh.vertices.push(Vertex {
            pos: pos2(center.x + ca * radius * 0.52, center.y + sa * radius * 0.52),
            uv: egui::epaint::WHITE_UV,
            color: c1,
        });
    }
    for i in 0..SEGMENTS {
        let a = std::f32::consts::TAU * (i as f32) / (SEGMENTS as f32);
        let (sa, ca) = a.sin_cos();
        mesh.vertices.push(Vertex {
            pos: pos2(center.x + ca * radius, center.y + sa * radius),
            uv: egui::epaint::WHITE_UV,
            color: c2,
        });
    }
    let mid_start = 1u32;
    let out_start = 1u32 + SEGMENTS as u32;
    for i in 0..SEGMENTS as u32 {
        let next = (i + 1) % (SEGMENTS as u32);
        mesh.add_triangle(0, mid_start + i, mid_start + next);
        mesh.add_triangle(mid_start + i, out_start + i, out_start + next);
        mesh.add_triangle(mid_start + i, out_start + next, mid_start + next);
    }
    mesh
}

/// Paints the subtle Tier-0 Sea Glass ambient mist wash over `full` on CentralPanel
/// (no-op when not Sea Glass or when `reduce_transparency` is true).
pub fn paint_canvas_mist(painter: &Painter, full: Rect, theme: &Theme) {
    if !theme.glass.is_some_and(|g| g.style == GlassStyle::Sea && !g.reduce_transparency) || !full.is_positive() {
        return;
    }
    let s = &theme.scheme;
    let (w, h) = (full.width(), full.height());
    let span = w.max(h);
    // Enough low-frequency colour for the frosted rail and bars to have
    // something to diffuse (a flat page makes any glass read as a grey
    // panel), still calm: the containers are the tempered mineral ones.
    let (a_primary, a_tertiary) = if theme.dark { (0.10, 0.08) } else { (0.085, 0.07) };
    let tl = pos2(full.left() + w * 0.18, full.top() + h * 0.16);
    let br = pos2(full.left() + w * 0.82, full.top() + h * 0.84);
    painter.add(Shape::mesh(radial_mist_mesh(tl, span * 0.62, s.primary_container, a_primary)));
    painter.add(Shape::mesh(radial_mist_mesh(br, span * 0.58, s.tertiary_container, a_tertiary)));
}
