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

    // Both glass shaders bend inward and clamp inside u_rect (never outward),
    // with the shared non-folding profile.
    for src in [&sea_src, &liq_src] {
        assert!(src.contains("frag - nrm * bend"));
        assert!(!src.contains("frag + nrm * bend"));
        assert!(src.contains("lens_profile(t, band)"));
        assert!(!src.contains("sqrt(max(1.0 - (1.0 - edge)"), "the dome profile folds the image");
        // Every uniform the callback sets is declared.
        for u in [
            "u_blur", "u_sharp", "u_screen", "u_clamp", "u_rect", "u_radii", "u_smooth", "u_fill", "u_optics", "u_light", "u_tone",
            "u_pointer", "u_shadow", "u_scale", "u_extra", "u_tint",
        ] {
            assert!(src.contains(&format!(" {u};")), "{u}");
        }
    }

    // Exact sRGB, not a 2.2 power, wherever luminance is reasoned about.
    for src in [&sea_src, &liq_src, &edge_src] {
        assert!(src.contains("0.04045") && src.contains("0.0031308"));
        assert!(!src.contains("vec3(2.2)"));
    }

    // The contrast guard comes last, after every light the glass adds.
    let after = |src: &str, guard: &str, light: &str| src.find(guard).unwrap() > src.rfind(light).unwrap();
    assert!(after(&liq_src, "legible(col, u_tone.yz)", "crisp_rim"));
    assert!(after(&liq_src, "legible(col, u_tone.yz)", "glow"));
    assert!(after(&sea_src, "legible(col, u_tone.yz)", "grain(frag)"));
    assert!(after(&sea_src, "legible(col, u_tone.yz)", "glow"));

    // Sea Glass keeps uniform frosted blur to the rim with no chrome rim, no
    // caustic bloom and no sine hash.
    assert!(sea_src.contains("float mix_blur = u_optics.w * mat;"));
    assert!(!sea_src.contains("satin_rim"));
    assert!(!sea_src.contains("caustic_col"));
    assert!(!sea_src.contains("43758.5453"));

    // Liquid Glass keeps a moderated bezel blur floor; the edge shader its cap.
    assert!(liq_src.contains("1.0 - 0.22 * edge * edge"));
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
fn the_lens_never_folds_the_backdrop() {
    // Capsules from a small icon button to a sidebar, at 100 %–200 %.
    for style in [GlassStyle::Liquid, GlassStyle::Sea] {
        for dark in [false, true] {
            for v in GlassVariant::ALL {
                for large in [false, true] {
                    let t = Theme::new(ColorScheme::baseline(dark), dark).with_glass(Some(GlassLook::new(style, v, false)));
                    let p = Params::new(&t, v, large, label_variant(&t), t.scheme.primary_container, true);
                    let magnify = if style == GlassStyle::Liquid { p.extra[1] * 0.05 } else { 0.0 };
                    for size in [32.0_f32, 36.0, 40.0, 58.0, 64.0, 120.0] {
                        for k in [1.0_f32, 1.25, 1.5, 1.75, 2.0] {
                            let half = size * 0.5 * k;
                            let lens = p.lens_px(k, half);
                            let tag = format!("{style:?} dark={dark} {v:?} large={large} {size}pt x{k}");
                            assert!(lens.bend <= lens.band * optics::MAX_BEND + 1e-4, "{tag}: {lens:?}");
                            assert!(lens.fringe <= lens.bend * 0.1 + 1e-5, "{tag}: {lens:?}");
                            for channel in [-1.0_f32, 0.0, 1.0] {
                                let mut prev = optics::sample_depth(1.0, half, lens, magnify, channel);
                                let mut t_px = 1.25;
                                while t_px <= half {
                                    let next = optics::sample_depth(t_px, half, lens, magnify, channel);
                                    assert!(next > prev, "{tag} channel {channel}: folds at {t_px}px ({prev} -> {next})");
                                    prev = next;
                                    t_px += 0.25;
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn liquid_glass_still_visibly_refracts() {
    for dark in [false, true] {
        let t = liquid(dark, GlassVariant::Regular);
        let p = Params::new(&t, GlassVariant::Regular, false, label_variant(&t), t.scheme.primary_container, true);
        // A 36 pt button and a 58 pt player at 100 %: a few pixels of bend, a
        // sub-pixel fringe.
        for size in [36.0_f32, 58.0] {
            let lens = p.lens_px(1.0, size * 0.5);
            assert!(lens.bend >= 3.0, "{size}: {lens:?}");
            assert!(lens.fringe > 0.1 && lens.fringe < 1.0, "{size}: {lens:?}");
        }
        // The lens is a rim effect: nothing bends past the band.
        assert_eq!(optics::lens_profile(14.0, 14.0), 0.0);
        assert_eq!(optics::lens_profile(0.0, 14.0), 1.0);
    }
}

#[test]
fn the_guard_keeps_labels_legible_over_any_backdrop() {
    let backdrops: [[f32; 3]; 12] = [
        [1.0, 1.0, 1.0],
        [0.0, 0.0, 0.0],
        [0.5, 0.5, 0.5],
        [0.22, 0.22, 0.22],
        [0.75, 0.75, 0.75],
        [1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, 0.0, 1.0],
        [1.0, 0.92, 0.23],
        [0.0, 0.9, 1.0],
        [1.0, 0.0, 1.0],
        [0.98, 0.18, 0.28],
    ];
    for style in [GlassStyle::Sea, GlassStyle::Liquid] {
        for dark in [false, true] {
            for v in GlassVariant::ALL {
                let t = Theme::new(ColorScheme::baseline(dark), dark).with_glass(Some(GlassLook::new(style, v, false)));
                let quiet = label_variant(&t);
                let range = legible_range(quiet, optics::LEGIBLE);
                for bg in backdrops {
                    let [r, g, b] = optics::legible(bg, range).map(|c| (c * 255.0).round() as u8);
                    let guarded = Color32::from_rgb(r, g, b);
                    let tag = format!("{style:?} dark={dark} {v:?} over {bg:?} -> {guarded:?}");
                    assert!(contrast_ratio(quiet, guarded) >= 4.45, "{tag}: {}", contrast_ratio(quiet, guarded));
                    assert!(contrast_ratio(label(&t), guarded) >= 4.45, "{tag}: label");
                }
            }
        }
    }
}

#[test]
fn srgb_transfer_round_trips() {
    for i in 0..=255u8 {
        let v = f32::from(i) / 255.0;
        assert!((optics::to_gamma(optics::to_linear(v)) - v).abs() < 1e-4, "{i}");
    }
    // The 2.2 power the shaders used to have differs where it matters.
    let g = 0.216_f32;
    assert!((optics::to_linear(g) - g.powf(2.2)).abs() > 1e-3);
}

#[test]
fn tinted_secondary_labels_are_opaque() {
    for style in [GlassStyle::Sea, GlassStyle::Liquid] {
        for dark in [false, true] {
            let t = Theme::new(ColorScheme::baseline(dark), dark).with_glass(Some(GlassLook::new(style, GlassVariant::Tinted, false)));
            let c = label_variant(&t);
            assert_eq!(c.a(), 255, "{style:?} dark={dark}");
            assert!(contrast_ratio(c, t.scheme.primary_container) >= 4.5);
        }
    }
}

#[test]
fn the_accent_on_glass_keeps_three_to_one() {
    for style in [GlassStyle::Sea, GlassStyle::Liquid] {
        for dark in [false, true] {
            for v in GlassVariant::ALL {
                let t = Theme::new(ColorScheme::baseline(dark), dark).with_glass(Some(GlassLook::new(style, v, false)));
                let (floor, ceiling) = legible_range(label_variant(&t), optics::LEGIBLE);
                let worst = if ceiling < 1.0 { ceiling } else { floor };
                let grey = Color32::from_gray((optics::to_gamma(worst) * 255.0).round() as u8);
                let a = accent(&t);
                assert!(contrast_ratio(a, grey) >= 2.95, "{style:?} dark={dark} {v:?}: {a:?} on {grey:?}");
                if style == GlassStyle::Liquid {
                    // Still Liquid Glass's red.
                    assert!(a.r() > a.g() && a.r() > a.b(), "{a:?}");
                }
            }
        }
    }
    // Material keeps its primary.
    let m = Theme::new(ColorScheme::baseline(false), false);
    assert_eq!(accent(&m), m.scheme.primary);
}

#[test]
fn materialization_and_opacity_do_not_compound() {
    assert_eq!(optics::formed(0.0), 0.0);
    assert_eq!(optics::formed(0.35), 1.0);
    assert_eq!(optics::formed(1.0), 1.0);
    let mut prev = 0.0;
    for i in 1..=20 {
        let f = optics::formed(i as f32 / 20.0);
        assert!(f >= prev);
        prev = f;
    }
    // Halfway through, a surface is already all there: a caller fading it
    // with the same factor does not get the square.
    assert_eq!(optics::formed(0.5), 1.0);
}

#[test]
fn the_fallback_covers_the_worst_content_behind_it() {
    for style in [GlassStyle::Sea, GlassStyle::Liquid] {
        for dark in [false, true] {
            for v in GlassVariant::ALL {
                for large in [false, true] {
                    let t = Theme::new(ColorScheme::baseline(dark), dark).with_glass(Some(GlassLook::new(style, v, false)));
                    let quiet = label_variant(&t);
                    let p = Params::new(&t, v, large, quiet, t.scheme.primary_container, true);
                    let tag = format!("{style:?} dark={dark} {v:?} large={large}");
                    let Some(need) = optics::covering_alpha(p.body, p.lum) else {
                        assert_eq!(v, GlassVariant::Tinted, "{tag}: the body itself is out of range");
                        continue;
                    };
                    let a = fallback::body_alpha(&p, p.body, false);
                    assert!(a >= need && a < 1.0, "{tag}: {a} < {need}");
                    assert_eq!(fallback::body_alpha(&p, p.body, true), 1.0);
                    let worst = if p.lum.1 < 1.0 { Color32::WHITE } else { Color32::BLACK };
                    let seen = crate::lerp_color(worst, p.body, a);
                    assert!(contrast_ratio(quiet, seen) >= 4.45, "{tag}: {}", contrast_ratio(quiet, seen));
                }
            }
        }
    }
}

#[test]
fn the_fallback_squircle_is_the_shaders_outline() {
    // The shaders' `sd`, on the CPU (y down or up does not matter: it is
    // symmetric).
    fn sd(p: egui::Vec2, half: egui::Vec2, r: f32, smooth: f32) -> f32 {
        let lim = half.x.min(half.y);
        let rr = (r.min(lim) * (1.0 + 0.32 * smooth)).min(lim);
        let n = 2.0 + 1.6 * smooth;
        let q = vec2(p.x.abs() - half.x + rr, p.y.abs() - half.y + rr);
        let m = vec2(q.x.max(0.0), q.y.max(0.0));
        let corner = if m.x + m.y > 1e-5 { (m.x.powf(n) + m.y.powf(n)).powf(1.0 / n) } else { 0.0 };
        q.x.max(q.y).min(0.0) + corner - rr
    }
    for (size, r) in [(vec2(300.0, 64.0), 22.0), (vec2(240.0, 320.0), 32.0), (vec2(80.0, 80.0), 40.0)] {
        let rect = Rect::from_min_size(pos2(10.0, 20.0), size);
        let shape = optics::Shape { rect, radii: Radii::all(r), smooth: 1.0 };
        let pts = fallback::outline_points(&shape);
        assert!(pts.len() > 16);
        for p in &pts {
            let d = sd(*p - rect.center(), size * 0.5, r, 1.0);
            assert!(d.abs() < 0.02, "{size:?} r={r}: {p:?} is {d} off");
        }
    }
}

#[test]
fn the_pyramid_levels_nest_exactly() {
    for screen in [[1u32, 1u32], [1001, 777], [1920, 1080], [2561, 1441], [3840, 2160]] {
        let base = gpu::base_size(screen);
        let ext = gpu::extent(base);
        for a in 0..2 {
            assert!(ext[a] >= screen[a] && ext[a] < screen[a] + 16, "{screen:?} -> {ext:?}");
        }
        for i in 0..4 {
            let [w, h] = gpu::level_size(base, i);
            assert_eq!([w << (i + 1), h << (i + 1)], [ext[0] as i32, ext[1] as i32], "{screen:?} level {i}");
        }
    }
}

#[test]
fn a_clipped_surface_only_captures_what_shows() {
    let screen = [1000, 500];
    let rect = Rect::from_min_max(pos2(0.0, 100.0), pos2(800.0, 160.0));
    let everything = Rect::from_min_max(pos2(0.0, 0.0), pos2(1000.0, 500.0));
    let full = Px::capture(rect, everything, 20.0, 1.0, screen);
    assert_eq!(full, Px::of(rect, 20.0, 1.0, screen));
    // Only its left eighth shows: the capture ends the reach past that.
    let left = Rect::from_min_max(pos2(0.0, 0.0), pos2(100.0, 500.0));
    let part = Px::capture(rect, left, 20.0, 1.0, screen);
    assert_eq!(part.x1, 120);
    assert_eq!((part.y0, part.y1), (full.y0, full.y1));
    // Nothing shows: nothing to capture.
    let away = Rect::from_min_max(pos2(0.0, 300.0), pos2(1000.0, 500.0));
    assert!(Px::capture(rect, away, 20.0, 1.0, screen).is_empty());
    // A fractional scale captures the reach in pixels, not points.
    let small = Rect::from_min_max(pos2(0.0, 100.0), pos2(500.0, 160.0));
    let r = Px::capture(small, everything, 30.0, 1.5, screen);
    assert_eq!(r.x1, ((500.0_f32 + 20.0) * 1.5).ceil() as i32);
}

#[test]
fn the_capture_reaches_as_far_as_the_blur_at_small_scales() {
    let t = liquid(true, GlassVariant::Regular);
    let p = Params::new(&t, GlassVariant::Regular, false, label_variant(&t), t.scheme.primary_container, true);
    // A tiny settings preview (0.5 px per point) still blurs with the
    // clamped-up kernel; the capture must cover it.
    let kernel_px = 4.0 * f32::from(1u8 << p.blur_levels) * p.blur_offset * 0.75;
    assert!(p.reach_px(0.5) >= kernel_px);
    assert!(p.reach_px(2.0) > p.reach_px(1.0));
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
