use egui::{Color32, Context, Rect, pos2, vec2};

use super::{gpu::Px, optics::Params, *};
use crate::{ColorScheme, Contrast, SchemeVariant, color::contrast_ratio, components::button::Style as ButtonStyle};

fn theme(dark: bool, variant: GlassVariant, reduce: bool) -> Theme {
    Theme::new(ColorScheme::baseline(dark), dark).with_glass(Some(GlassLook::new(GlassStyle::Sea, variant, reduce)))
}

fn liquid(dark: bool, variant: GlassVariant) -> Theme {
    Theme::new(ColorScheme::baseline(dark), dark).with_glass(Some(GlassLook::new(GlassStyle::Liquid, variant, false)))
}

#[test]
fn legible_range_keeps_aa_for_dark_and_light_labels() {
    // Dark labels need a light enough glass…
    let (floor, ceiling) = legible_range(Color32::from_gray(20), 4.5);
    assert_eq!(ceiling, 1.0);
    assert!(floor > 0.15 && floor < 0.35, "{floor}");
    // …light ones a dark enough glass.
    let (floor, ceiling) = legible_range(Color32::from_gray(235), 4.5);
    assert_eq!(floor, 0.0);
    assert!(ceiling > 0.05 && ceiling < 0.2, "{ceiling}");
}

#[test]
fn the_tone_at_the_range_edge_still_passes() {
    for dark in [false, true] {
        let t = Theme::new(ColorScheme::baseline(dark), dark);
        let label = t.scheme.on_surface;
        let (floor, ceiling) = legible_range(label, optics::LEGIBLE);
        // The grey at the limit of the range.
        let l = if dark { ceiling } else { floor };
        let v = if l <= 0.003_130_8 { l * 12.92 } else { 1.055 * l.powf(1.0 / 2.4) - 0.055 };
        let grey = Color32::from_gray((v * 255.0).round() as u8);
        assert!(contrast_ratio(label, grey) >= 4.45, "dark {dark}: {}", contrast_ratio(label, grey));
    }
}

#[test]
fn concentric_radii_shrink_by_the_inset_with_a_floor() {
    assert_eq!(concentric(32.0, 8.0, 12.0), 24.0);
    assert_eq!(concentric(16.0, 8.0, 12.0), 12.0);
    let r = concentric_radii(Radii([28.0, 28.0, 4.0, 4.0]), 8.0, 6.0);
    assert_eq!(r.0, [20.0, 20.0, 6.0, 6.0]);
}

#[test]
fn large_surfaces_are_thicker_than_bars() {
    for dark in [false, true] {
        for v in GlassVariant::ALL {
            let t = theme(dark, v, false);
            let c = label(&t);
            let bar = Params::new(&t, v, false, c, t.scheme.primary_container, true);
            let big = Params::new(&t, v, true, c, t.scheme.primary_container, true);
            assert!(big.fill[3] > bar.fill[3], "{v:?} dark {dark}");
            assert!(big.refraction > bar.refraction);
            assert!(big.shadow_alpha >= bar.shadow_alpha);
        }
    }
}

#[test]
fn variants_differ_in_the_expected_direction() {
    let t = theme(false, GlassVariant::Regular, false);
    let c = label(&t);
    let tint = t.scheme.primary_container;
    let regular = Params::new(&t, GlassVariant::Regular, false, c, tint, true);
    let clear = Params::new(&t, GlassVariant::Clear, false, c, tint, true);
    let tinted = Params::new(&t, GlassVariant::Tinted, false, c, tint, true);
    // Clear lets more through and lenses more; it dims bright content.
    assert!(clear.fill[3] < regular.fill[3]);
    assert!(clear.blur_mix < regular.blur_mix);
    assert!(clear.refraction > regular.refraction);
    assert!(clear.dim_bright > 0.0 && regular.dim_bright == 0.0);
    // Tinted is the accent, more opaque.
    assert!(tinted.fill[3] > regular.fill[3]);
    assert_eq!(tinted.body, tint);
    // No shadow when asked.
    assert_eq!(Params::new(&t, GlassVariant::Regular, false, c, tint, false).shadow_alpha, 0.0);
}

#[test]
fn every_surface_keeps_its_labels_in_range() {
    for dark in [false, true] {
        for v in GlassVariant::ALL {
            let t = theme(dark, v, false);
            let p = Params::new(&t, v, false, label(&t), t.scheme.primary_container, true);
            assert!(p.lum.0 < p.lum.1);
            if dark && v != GlassVariant::Tinted {
                assert!(p.lum.1 < 0.25, "a light label wants a dark glass: {:?}", p.lum);
            }
            if !dark && v != GlassVariant::Tinted {
                assert!(p.lum.0 > 0.1, "a dark label wants a light glass: {:?}", p.lum);
            }
        }
    }
}

#[test]
fn regions_map_points_to_gl_pixels() {
    let screen = [1000, 500];
    let r = Px::of(Rect::from_min_max(pos2(10.0, 20.0), pos2(110.0, 70.0)), 0.0, 1.0, screen);
    assert_eq!(r, Px { x0: 10, y0: 430, x1: 110, y1: 480 });
    // Grown and scaled by 1.5, clamped to the window.
    let r = Px::of(Rect::from_min_max(pos2(0.0, 0.0), pos2(100.0, 100.0)), 10.0, 1.5, screen);
    assert_eq!(r, Px { x0: 0, y0: 335, x1: 165, y1: 500 });
    // In a half-size level, a texel of room on each side.
    let half = Px { x0: 10, y0: 430, x1: 110, y1: 480 }.scaled(screen, 500, 250);
    assert_eq!(half, Px { x0: 4, y0: 214, x1: 56, y1: 241 });
    let uv = half.uv(500, 250);
    assert!((uv[0] - 4.5 / 500.0).abs() < 1e-6 && (uv[3] - 240.5 / 250.0).abs() < 1e-6);
}

fn shapes_of(ctx: &Context, paint: impl Fn(&egui::Painter)) -> Vec<egui::epaint::ClippedShape> {
    let mut out = ctx.run_ui(egui::RawInput::default(), |ui| paint(ui.painter()));
    out.textures_delta.clear();
    std::mem::take(&mut out.shapes)
}

#[test]
fn the_fallback_paints_meshes_and_reduce_transparency_is_opaque() {
    force_fallback(true);
    let ctx = Context::default();
    for reduce in [false, true] {
        theme(true, GlassVariant::Regular, reduce).install(&ctx);
        let rect = Rect::from_min_size(pos2(40.0, 40.0), vec2(300.0, 64.0));
        let shapes = shapes_of(&ctx, |p| Glass::new(rect).paint(p));
        assert!(shapes.iter().all(|s| !matches!(s.shape, egui::Shape::Callback(_))));
        let body = shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Mesh(m) if m.vertices.len() > 8 => Some(m.clone()),
                _ => None,
            })
            .expect("a body mesh");
        let alpha = body.vertices.iter().map(|v| v.color.a()).min().unwrap_or(0);
        if reduce {
            assert_eq!(alpha, 255);
        } else {
            assert!(alpha > 190 && alpha < 255, "{alpha}");
        }
    }
    force_fallback(false);
}

#[test]
fn the_press_swells_the_surface_unless_motion_is_reduced() {
    let touch = Touch { hover: 1.0, press: 1.0, pointer: None };
    assert!(touch.scale(false) > 1.0);
    assert_eq!(touch.scale(true), 1.0);
}

#[test]
fn inner_fills_are_tonal_not_glass() {
    let t = theme(false, GlassVariant::Regular, false);
    let f = inner_fill(&t, 1.0);
    assert!(f.a() > 0 && f.a() < 64);
}

#[test]
fn liquid_glass_has_no_colour_of_its_own() {
    for dark in [false, true] {
        for v in GlassVariant::ALL {
            let t = liquid(dark, v);
            let p = Params::new(&t, v, false, label(&t), t.scheme.primary_container, true);
            let [r, g, b, _] = p.fill;
            assert!((r - g).abs() < 0.02 && (g - b).abs() < 0.02, "{v:?} dark {dark}: {:?}", p.fill);
            assert!(p.lum.0 < p.lum.1);
        }
    }
}

#[test]
fn m3e_surface_tokens_return_none_and_mist_is_noop() {
    let ctx = Context::default();
    let full = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0));
    for dark in [false, true] {
        let t = Theme::new(ColorScheme::baseline(dark), dark);
        assert_eq!(t.glass, None);
        assert!(surface::palette(&t).is_none());
        assert!(surface::card(&t, 0, false).is_none());
        assert!(surface::card(&t, 1, true).is_none());
        assert!(surface::tile_wash(&t, Color32::from_rgb(0x40, 0x80, 0xC0), false, false).is_none());
        assert!(surface::row(&t, false).is_none());
        assert!(surface::chip(&t, true, true, false).is_none());
        assert!(surface::segmented(&t, false).is_none());
        assert!(surface::button(&t, ButtonStyle::Filled, None, true, false).is_none());
        assert!(surface::hero_button(&t).is_none());
        assert!(surface::toggle_in_glass(&t, true).is_none());
        assert!(surface::switch(&t, false).is_none());
        assert!(surface::checkbox(&t).is_none());
        assert!(surface::text_field(&t, false, false, false).is_none());
        assert!(surface::slider(&t, false).is_none());
        assert!(surface::rail(&t).is_none());
        assert!(surface::app_bar(&t, true).is_none());
        assert!(surface::divider(&t, false).is_none());
        assert!(surface::scrim(&t, 1.0).is_none());
        assert!(surface::overlay_pill(&t).is_none());
        assert!(surface::badge_pill(&t, true).is_none());
        assert!(surface::tooltip(&t).is_none());
        assert!(surface::transition_origin(&t).is_none());
        let shapes = shapes_of(&ctx, |p| surface::paint_canvas_mist(p, full, &t));
        assert!(shapes.is_empty());
    }
}

#[test]
fn glass_scope_is_reentrant_and_balanced() {
    let ctx = Context::default();
    assert!(!in_glass(&ctx));
    let out = with_glass_scope(&ctx, || {
        assert!(in_glass(&ctx));
        with_glass_scope(&ctx, || {
            assert!(in_glass(&ctx));
            42
        })
    });
    assert_eq!(out, 42);
    assert!(!in_glass(&ctx));
}

#[test]
fn contrast_matrix_passes_wcag_aa_across_styles_variants_and_palettes() {
    let seeds: [(&str, Option<(u32, SchemeVariant)>); 7] = [
        ("baseline", None),
        ("monochrome", Some((0xFF80_8080, SchemeVariant::Monochrome))),
        ("amber", Some((0xFFFF_9800, SchemeVariant::Content))),
        ("magenta", Some((0xFFFF_00FF, SchemeVariant::Vibrant))),
        ("cobalt", Some((0xFF00_44CC, SchemeVariant::Content))),
        ("cyan", Some((0xFF00_E5FF, SchemeVariant::Vibrant))),
        ("yellow", Some((0xFFFF_EB3B, SchemeVariant::Content))),
    ];
    let looks = [
        (GlassVariant::Regular, false),
        (GlassVariant::Clear, false),
        (GlassVariant::Tinted, false),
        (GlassVariant::Regular, true),
    ];

    for style in [GlassStyle::Sea, GlassStyle::Liquid] {
        for dark in [false, true] {
            for (name, seed) in seeds {
                let base = match seed {
                    Some((argb, var)) => ColorScheme::from_seed(argb, var, dark, Contrast::Standard),
                    None => ColorScheme::baseline(dark),
                };
                for (variant, reduce) in looks {
                    let t = Theme::new(base, dark).with_glass(Some(GlassLook::new(style, variant, reduce)));
                    let ctx_tag = format!("{style:?} dark={dark} seed={name} {variant:?} reduce={reduce}");

                    // Scheme core pairs
                    assert!(contrast_ratio(t.scheme.on_surface, t.scheme.surface) >= 4.5, "{ctx_tag} on_surface/surface");
                    if style == GlassStyle::Sea {
                        assert!(contrast_ratio(t.scheme.on_primary, t.scheme.primary) >= 4.5, "{ctx_tag} on_primary/primary");
                    }
                    assert!(
                        contrast_ratio(t.scheme.on_primary_container, t.scheme.primary_container) >= 4.5,
                        "{ctx_tag} primary_container"
                    );
                    assert!(
                        contrast_ratio(t.scheme.on_secondary_container, t.scheme.secondary_container) >= 4.5,
                        "{ctx_tag} secondary_container"
                    );

                    // Palette pairs
                    let pal = surface::palette(&t).expect("palette");
                    assert!(contrast_ratio(pal.on_accent_fill, pal.accent_fill) >= 4.5, "{ctx_tag} on_accent_fill");
                    assert!(contrast_ratio(pal.on_accent_soft, pal.accent_soft) >= 4.5, "{ctx_tag} on_accent_soft");
                    assert!(contrast_ratio(pal.accent_stroke, pal.mist_bg) >= 4.5, "{ctx_tag} accent_stroke/mist_bg");
                    assert!(contrast_ratio(pal.accent_fill, pal.mist_bg) >= 3.0, "{ctx_tag} accent_fill/mist_bg");

                    // Selected chip & segmented thumb
                    let ch = surface::chip(&t, true, true, false).expect("chip");
                    assert!(contrast_ratio(ch.fg, ch.fill) >= 4.5, "{ctx_tag} chip");
                    let seg = surface::segmented(&t, false).expect("segmented");
                    assert!(contrast_ratio(seg.active_fg, seg.thumb_fill) >= 4.5, "{ctx_tag} segmented");

                    // Feature tiles (mix, liked, wave)
                    for (raw, liked, wave) in [
                        (Color32::from_rgb(0xFF, 0x55, 0x22), false, false),
                        (t.scheme.primary_container, true, false),
                        (t.scheme.tertiary_container, false, true),
                    ] {
                        let tw = surface::tile_wash(&t, raw, liked, wave).expect("tile");
                        assert!(contrast_ratio(tw.fg, tw.fill) >= 4.5, "{ctx_tag} tile liked={liked} wave={wave}");
                    }

                    // Checkbox, tooltip, overlay pill, rail, hero button
                    let cb = surface::checkbox(&t).expect("checkbox");
                    assert!(contrast_ratio(cb.check_fg, cb.fill_on) >= 4.5, "{ctx_tag} checkbox");

                    let (tt_fill, tt_fg, _) = surface::tooltip(&t).expect("tooltip");
                    let tt_bg = surface::composite_over(pal.mist_bg, tt_fill);
                    assert!(contrast_ratio(tt_fg, tt_bg) >= 4.5, "{ctx_tag} tooltip");

                    let ov = surface::overlay_pill(&t).expect("overlay_pill");
                    let ov_bg = surface::composite_over(Color32::from_gray(128), ov.fill);
                    assert!(contrast_ratio(ov.fg, ov_bg) >= 4.5, "{ctx_tag} overlay_pill");

                    let rl = surface::rail(&t).expect("rail");
                    let rl_bg = surface::composite_over(tone(&t), rl.active_fill);
                    assert!(contrast_ratio(rl.active_fg, rl_bg) >= 4.5, "{ctx_tag} rail active");

                    if style == GlassStyle::Sea {
                        let hero = surface::hero_button(&t).expect("hero");
                        assert!(contrast_ratio(hero.content, hero.container) >= 4.5, "{ctx_tag} sea hero");
                        assert!(contrast_ratio(rl.fab_fg, rl.fab_fill) >= 4.5, "{ctx_tag} sea rail fab");
                    }
                }
            }
        }
    }
}

#[test]
fn shaders_refract_inward_clamped_and_sea_glass_is_matte() {
    let sea_src = sea_shader::surface();
    let liq_src = liquid_shader::surface();
    let edge_src = shaders::edge();

    // Both glass shaders bend inward and clamp inside u_rect (never outward).
    assert!(sea_src.contains("frag - nrm * bend"));
    assert!(sea_src.contains("clamp("));
    assert!(!sea_src.contains("frag + nrm * bend"));
    assert!(liq_src.contains("frag - nrm * bend"));
    assert!(liq_src.contains("clamp("));
    assert!(!liq_src.contains("frag + nrm * bend"));

    // Sea Glass keeps uniform frosted blur to the rim with zero satin chrome rim or caustic bloom.
    assert!(sea_src.contains("float mix_blur = u_optics.w * mat;"));
    assert!(!sea_src.contains("1.0 - 0.30 * edge * edge"));
    assert!(!sea_src.contains("satin_rim"));
    assert!(!sea_src.contains("caustic_col"));

    // Liquid Glass keeps moderated bezel blur floor; edge shader supports u_cap.
    assert!(liq_src.contains("1.0 - 0.22 * edge * edge"));
    assert!(!liq_src.contains("1.0 - 0.82 * edge * edge"));
    assert!(edge_src.contains("uniform float u_cap;"));

    // Sea Glass optics stay matte with zero dispersion/counter glare.
    for dark in [false, true] {
        let t = theme(dark, GlassVariant::Regular, false);
        let p = Params::new(&t, GlassVariant::Regular, false, label(&t), t.scheme.primary_container, true);
        assert_eq!(p.dispersion, 0.0);
        assert_eq!(p.counter, 0.0);
        assert_eq!(p.blur_mix, 1.0);
        assert!(p.specular <= 0.15, "dark={dark} specular={}", p.specular);
        assert!(p.refraction <= 2.0, "dark={dark} refraction={}", p.refraction);
    }
}

#[test]
fn scroll_edge_strength_skips_zero_and_honors_top_cap() {
    force_fallback(true);
    let ctx = Context::default();
    liquid(true, GlassVariant::Regular).install(&ctx);
    let band = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 80.0));
    let surface_col = Color32::from_rgb(0x10, 0x10, 0x11);

    let none = shapes_of(&ctx, |p| scroll_edge_strength(p, band, EdgeSide::Top, surface_col, 0.0, 15.0));
    assert!(none.is_empty());

    let capped = shapes_of(&ctx, |p| scroll_edge_strength(p, band, EdgeSide::Top, surface_col, 1.0, 15.0));
    let mesh = capped
        .iter()
        .find_map(|s| match &s.shape {
            egui::Shape::Mesh(m) => Some(m),
            _ => None,
        })
        .expect("fallback scroll edge mesh");
    let top_alpha = mesh.vertices.first().map(|v| v.color.a()).unwrap_or(0);
    assert!(top_alpha >= 235, "expected capped top alpha >= 235, got {top_alpha}");
    force_fallback(false);
}
