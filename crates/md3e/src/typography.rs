//! The M3 type scale on Roboto Flex.
//!
//! One variable font file is registered once per weight we use, each as its
//! own `FontFamily::Name("roboto-flex-<weight>")` with the `wght` axis pinned
//! through `FontData::tweak.coords`. egui has no per-text weight selection
//! except through such families (or `TextFormat::coords`).
//!
//! Tabular figures: Roboto Flex's default digits are already tabular (all ten
//! share one advance; the font's only figure feature is the opt-in `pnum`),
//! so time labels do not jitter. egui cannot select OpenType features anyway.
//!
//! Only `wght` is varied. `opsz` stays at the font's default (14), so large
//! display text is not optically adjusted.

use std::sync::Arc;

use egui::{
    Align, Color32, FontData, FontDefinitions, FontFamily, FontId, RichText, TextFormat,
    WidgetText,
    epaint::text::VariationCoords,
    text::LayoutJob,
};

/// Roboto Flex variable font (SIL OFL, see `assets/fonts/OFL.txt`).
static ROBOTO_FLEX: &[u8] = include_bytes!("../../../assets/fonts/RobotoFlex-VF.ttf");

/// The weights registered as families.
pub const WEIGHTS: [u16; 4] = [400, 500, 600, 700];

fn font_key(weight: u16) -> String {
    format!("roboto-flex-{weight}")
}

/// The registered weight closest to `weight`.
pub fn snap_weight(weight: u16) -> u16 {
    *WEIGHTS
        .iter()
        .min_by_key(|w| w.abs_diff(weight))
        .unwrap_or(&400)
}

/// The font family for `weight` (snapped to 400/500/600/700). It exists once
/// [`install_fonts`] has run.
pub fn family(weight: u16) -> FontFamily {
    FontFamily::Name(font_key(snap_weight(weight)).into())
}

/// Registers Roboto Flex: one family per weight, each falling back to the
/// fonts egui already had for `Proportional` (symbols, emoji, CJK...), and
/// the 400 face as the first proportional font.
pub fn install_fonts(defs: &mut FontDefinitions) {
    let fallbacks = defs
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    for weight in WEIGHTS {
        let key = font_key(weight);
        let mut data = FontData::from_static(ROBOTO_FLEX);
        data.tweak.coords = VariationCoords::new([(b"wght", f32::from(weight))]);
        defs.font_data.insert(key.clone(), Arc::new(data));

        let mut stack = vec![key.clone()];
        stack.extend(
            fallbacks
                .iter()
                .filter(|f| !f.starts_with("roboto-flex-"))
                .cloned(),
        );
        defs.families
            .insert(FontFamily::Name(key.clone().into()), stack);
    }
    let proportional = defs.families.entry(FontFamily::Proportional).or_default();
    proportional.retain(|f| !f.starts_with("roboto-flex-"));
    proportional.insert(0, font_key(400));
}

/// One entry of the type scale: size, line height and tracking in points
/// (1 dp = 1 point), weight on the 100..=900 scale.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TypeStyle {
    pub size: f32,
    pub line_height: f32,
    pub weight: u16,
    pub tracking: f32,
}

impl TypeStyle {
    pub const fn new(size: f32, line_height: f32, weight: u16, tracking: f32) -> Self {
        Self {
            size,
            line_height,
            weight,
            tracking,
        }
    }

    pub fn with_weight(self, weight: u16) -> Self {
        Self { weight, ..self }
    }

    pub fn font_id(&self) -> FontId {
        FontId::new(self.size, family(self.weight))
    }

    /// For `LayoutJob`s: font, tracking as letter spacing, line height.
    pub fn text_format(&self, color: Color32) -> TextFormat {
        TextFormat {
            font_id: self.font_id(),
            extra_letter_spacing: self.tracking,
            line_height: Some(self.line_height),
            color,
            ..TextFormat::default()
        }
    }

    /// A one-line job with the text centred in its line box.
    ///
    /// egui puts glyphs at the top of a row and all extra line height below
    /// them, so a `line_height` line centred by its galley sits 2-3 px high.
    /// Here the text keeps its natural height inside a row forced to
    /// `line_height` (`first_row_min_height`) with centre valign, which
    /// splits the extra evenly. Only the first row gets it: wrapping
    /// paragraphs use [`Self::text_format`] / [`Self::rich_para`].
    pub fn job(&self, text: impl Into<String>, color: Color32) -> LayoutJob {
        let mut job = LayoutJob::single_section(
            text.into(),
            TextFormat {
                line_height: None,
                valign: Align::Center,
                ..self.text_format(color)
            },
        );
        job.first_row_min_height = self.line_height;
        job
    }

    /// For one-line `Label`s and buttons (see [`Self::job`]).
    pub fn rich(&self, text: impl Into<String>, color: Color32) -> WidgetText {
        WidgetText::from(self.job(text, color))
    }

    /// For `Label`s that wrap into paragraphs: every row `line_height` tall.
    /// Paint such a galley [`para_shift`] lower to centre its glyphs.
    pub fn rich_para(&self, text: impl Into<String>, color: Color32) -> RichText {
        RichText::new(text)
            .font(self.font_id())
            .extra_letter_spacing(self.tracking)
            .line_height(Some(self.line_height))
            .color(color)
    }
}

/// How much lower to paint a galley laid out with `format` so the glyphs of
/// each row sit in the middle of its `line_height` box, like a one-line
/// [`TypeStyle::job`] next to it: egui puts them at the top of every row
/// and all the extra height below. Every row has the same extra, so one
/// shift centres them all.
pub fn para_shift(ctx: &egui::Context, format: &TextFormat) -> f32 {
    let Some(line_height) = format.line_height else { return 0.0 };
    let natural = ctx.fonts_mut(|f| f.row_height(&format.font_id));
    ((line_height - natural) * 0.5).max(0.0).round()
}

/// Galleys laid out through [`layout`], kept across frames. egui keeps a
/// galley only while it is used every pass, so text that leaves the screen
/// for a moment (the page under Now Playing, the lyrics while the player is
/// closed) was laid out again, all of it in the frame an animation starts.
/// The font atlas's generation and DPI at the time a galley was laid out:
/// external galley caches compare this token so DPI, zoom, font, or atlas
/// changes invalidate stale glyph UVs reliably.
pub fn render_epoch(painter: &egui::Painter) -> (u32, u64) {
    (
        painter.pixels_per_point().to_bits(),
        painter.ctx().fonts(|f| f.font_atlas_generation()),
    )
}

#[derive(Default)]
struct Kept {
    galleys: std::collections::HashMap<u64, (Arc<egui::Galley>, f64)>,
    /// Monotonic font-atlas generation when these galleys were laid out:
    /// normal atlas growth keeps the same generation, whereas a recreated
    /// atlas bumps it so cached UVs are never reused against a new atlas.
    atlas_gen: u64,
    pass: u64,
    swept: f64,
}

/// How long a galley nobody laid out stays kept, and how many are.
const KEEP_S: f64 = 120.0;
const KEEP_MAX: usize = 4096;

/// `painter.layout_job(job)`, from the galleys kept across frames when the
/// same job was laid out lately (the same galley egui would make).
pub fn layout(painter: &egui::Painter, job: LayoutJob) -> Arc<egui::Galley> {
    use std::hash::{Hash, Hasher};
    let ctx = painter.ctx();
    let id = egui::Id::new("md3e-kept-galleys");
    let kept = ctx
        .data(|d| d.get_temp::<Arc<std::sync::Mutex<Kept>>>(id))
        .unwrap_or_else(|| {
            ctx.data_mut(|d| {
                d.get_temp_mut_or_default::<Arc<std::sync::Mutex<Kept>>>(id)
                    .clone()
            })
        });
    let (now, pass) = (ctx.input(|i| i.time), ctx.cumulative_pass_nr());
    let key = {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        job.hash(&mut h);
        painter.pixels_per_point().to_bits().hash(&mut h);
        h.finish()
    };
    let atlas_gen = ctx.fonts(|f| f.font_atlas_generation());
    {
        let mut k = kept.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if k.atlas_gen != atlas_gen {
            k.galleys.clear();
            k.atlas_gen = atlas_gen;
        }
        if k.pass != pass {
            k.pass = pass;
            if now - k.swept > 1.0 {
                k.swept = now;
                k.galleys.retain(|_, (_, used)| now - *used < KEEP_S);
                if k.galleys.len() > KEEP_MAX {
                    let mut ages: Vec<f64> = k.galleys.values().map(|(_, used)| *used).collect();
                    ages.sort_by(|a, b| b.total_cmp(a));
                    let oldest_kept = ages[KEEP_MAX - 1];
                    k.galleys.retain(|_, (_, used)| *used >= oldest_kept);
                }
            }
        }
        if let Some((g, used)) = k.galleys.get_mut(&key) {
            *used = now;
            return g.clone();
        }
    }
    let g = painter.layout_job(job);
    kept.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .galleys
        .insert(key, (g.clone(), now));
    g
}

/// Lays out text whose size animates (a collapsing title, a floating label,
/// a lyric line coming into focus) at the nearest whole size and scales the
/// result to the exact one.
///
/// egui rasterizes every glyph again for every font size it meets and keeps
/// them all in the font atlas: a size that moves every frame filled the
/// atlas with glyphs drawn once (hundreds of megabytes over a session, a
/// stall each time it doubled) and rasterized the line anew each frame.
/// Whole sizes are few, so after the first animation nothing is drawn into
/// the atlas, and the scale (a few percent at most) keeps the motion
/// continuous.
///
/// `job` gets the style to lay out and how much narrower than the real
/// size it is (for wrap widths); whole sizes are laid out as they are.
pub fn layout_sized(
    painter: &egui::Painter,
    style: TypeStyle,
    job: impl FnOnce(TypeStyle, f32) -> LayoutJob,
) -> Arc<egui::Galley> {
    let base = style.size.round().max(1.0);
    if (style.size - base).abs() < 1e-3 || !style.size.is_finite() {
        return layout(painter, job(style, 1.0));
    }
    let k = base / style.size;
    let at = TypeStyle {
        size: base,
        line_height: style.line_height * k,
        tracking: style.tracking * k,
        weight: style.weight,
    };
    scale_galley(&layout(painter, job(at, k)), 1.0 / k)
}

/// `g` scaled by `s` around its origin: the glyphs keep their place in the
/// font atlas and only their quads (and every measure) grow or shrink.
pub fn scale_galley(g: &egui::Galley, s: f32) -> Arc<egui::Galley> {
    use egui::{Pos2, Rect};
    let p = |v: Pos2| Pos2::new(v.x * s, v.y * s);
    let r = |v: Rect| Rect::from_min_max(p(v.min), p(v.max));
    let mut out = g.clone();
    for placed in &mut out.rows {
        placed.pos = p(placed.pos);
        let mut row = (*placed.row).clone();
        row.size *= s;
        for gl in &mut row.glyphs {
            gl.pos = p(gl.pos);
            gl.advance_width *= s;
            gl.line_height *= s;
            gl.font_ascent *= s;
            gl.font_height *= s;
            gl.font_face_ascent *= s;
            gl.font_face_height *= s;
        }
        for v in &mut row.visuals.mesh.vertices {
            v.pos = p(v.pos);
        }
        row.visuals.mesh_bounds = r(row.visuals.mesh_bounds);
        placed.row = Arc::new(row);
    }
    out.rect = r(out.rect);
    out.mesh_bounds = r(out.mesh_bounds);
    Arc::new(out)
}

/// The 15 baseline styles.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum TypeRole {
    DisplayLarge,
    DisplayMedium,
    DisplaySmall,
    HeadlineLarge,
    HeadlineMedium,
    HeadlineSmall,
    TitleLarge,
    TitleMedium,
    TitleSmall,
    BodyLarge,
    BodyMedium,
    BodySmall,
    LabelLarge,
    LabelMedium,
    LabelSmall,
}

impl TypeRole {
    pub const ALL: [Self; 15] = [
        Self::DisplayLarge,
        Self::DisplayMedium,
        Self::DisplaySmall,
        Self::HeadlineLarge,
        Self::HeadlineMedium,
        Self::HeadlineSmall,
        Self::TitleLarge,
        Self::TitleMedium,
        Self::TitleSmall,
        Self::BodyLarge,
        Self::BodyMedium,
        Self::BodySmall,
        Self::LabelLarge,
        Self::LabelMedium,
        Self::LabelSmall,
    ];

    /// The baseline style.
    pub const fn style(self) -> TypeStyle {
        match self {
            Self::DisplayLarge => TypeStyle::new(57.0, 64.0, 400, -0.25),
            Self::DisplayMedium => TypeStyle::new(45.0, 52.0, 400, 0.0),
            Self::DisplaySmall => TypeStyle::new(36.0, 44.0, 400, 0.0),
            Self::HeadlineLarge => TypeStyle::new(32.0, 40.0, 400, 0.0),
            Self::HeadlineMedium => TypeStyle::new(28.0, 36.0, 400, 0.0),
            Self::HeadlineSmall => TypeStyle::new(24.0, 32.0, 400, 0.0),
            Self::TitleLarge => TypeStyle::new(22.0, 28.0, 400, 0.0),
            Self::TitleMedium => TypeStyle::new(16.0, 24.0, 500, 0.15),
            Self::TitleSmall => TypeStyle::new(14.0, 20.0, 500, 0.1),
            Self::BodyLarge => TypeStyle::new(16.0, 24.0, 400, 0.5),
            Self::BodyMedium => TypeStyle::new(14.0, 20.0, 400, 0.25),
            Self::BodySmall => TypeStyle::new(12.0, 16.0, 400, 0.4),
            Self::LabelLarge => TypeStyle::new(14.0, 20.0, 500, 0.1),
            Self::LabelMedium => TypeStyle::new(12.0, 16.0, 500, 0.5),
            Self::LabelSmall => TypeStyle::new(11.0, 16.0, 500, 0.5),
        }
    }

    /// The Expressive emphasized style: same metrics, heavier weight. 500 for
    /// display, headline, title-large and body; 600 for title-medium/small
    /// and labels (we have a variable font, so 600 rather than Compose's 700).
    pub const fn emphasized(self) -> TypeStyle {
        let base = self.style();
        let weight = match self {
            Self::DisplayLarge
            | Self::DisplayMedium
            | Self::DisplaySmall
            | Self::HeadlineLarge
            | Self::HeadlineMedium
            | Self::HeadlineSmall
            | Self::TitleLarge
            | Self::BodyLarge
            | Self::BodyMedium
            | Self::BodySmall => 500,
            Self::TitleMedium
            | Self::TitleSmall
            | Self::LabelLarge
            | Self::LabelMedium
            | Self::LabelSmall => 600,
        };
        TypeStyle { weight, ..base }
    }

    pub fn font_id(self) -> FontId {
        self.style().font_id()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_matches_tokens_md() {
        let s = TypeRole::DisplayLarge.style();
        assert_eq!(
            (s.size, s.line_height, s.weight, s.tracking),
            (57.0, 64.0, 400, -0.25)
        );
        let s = TypeRole::TitleMedium.style();
        assert_eq!(
            (s.size, s.line_height, s.weight, s.tracking),
            (16.0, 24.0, 500, 0.15)
        );
        let s = TypeRole::LabelSmall.style();
        assert_eq!(
            (s.size, s.line_height, s.weight, s.tracking),
            (11.0, 16.0, 500, 0.5)
        );
        assert_eq!(TypeRole::ALL.len(), 15);
    }

    #[test]
    fn emphasized_changes_only_weight() {
        for role in TypeRole::ALL {
            let (b, e) = (role.style(), role.emphasized());
            assert_eq!(
                (b.size, b.line_height, b.tracking),
                (e.size, e.line_height, e.tracking)
            );
            assert!(e.weight > b.weight, "{role:?}");
        }
        assert_eq!(TypeRole::BodyLarge.emphasized().weight, 500);
        assert_eq!(TypeRole::LabelLarge.emphasized().weight, 600);
    }

    #[test]
    fn animated_sizes_use_whole_sizes_scaled_to_the_exact_one() {
        let ctx = egui::Context::default();
        let mut defs = FontDefinitions::default();
        install_fonts(&mut defs);
        ctx.set_fonts(defs);
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let painter = ui.painter();
            let layout = |size: f32| {
                layout_sized(painter, TypeStyle::new(size, size * 1.25, 600, 0.0), |s, _| {
                    LayoutJob::single_section("Свет из окна".into(), s.text_format(Color32::WHITE))
                })
            };
            let mut sizes = Vec::new();
            for step in 0..=40 {
                let size = 32.0 + step as f32 * 0.3;
                let g = layout(size);
                let font = g.job.sections[0].format.font_id.size;
                assert_eq!(font, font.round(), "laid out at {font} for {size}");
                sizes.push(font as u32);
                let native = painter.layout_job(LayoutJob::single_section(
                    "Свет из окна".into(),
                    TypeStyle::new(size, size * 1.25, 600, 0.0).text_format(Color32::WHITE),
                ));
                assert!((g.size().x - native.size().x).abs() <= native.size().x * 0.02, "{size}");
                assert!((g.size().y - native.size().y).abs() <= 1.0, "{size}: {} {}", g.size().y, native.size().y);
            }
            sizes.dedup();
            assert_eq!(sizes.len(), 13);
            // A whole size is the plain layout.
            let g = layout(40.0);
            assert_eq!(g.job.sections[0].format.font_id.size, 40.0);
        });
        output.textures_delta.clear();
    }

    #[test]
    fn weights_snap_to_registered_faces() {
        assert_eq!(snap_weight(300), 400);
        assert_eq!(snap_weight(450), 400);
        assert_eq!(snap_weight(550), 500);
        assert_eq!(snap_weight(700), 700);
        assert_eq!(snap_weight(900), 700);
    }

    #[test]
    fn install_registers_every_weight_with_fallbacks() {
        let mut defs = FontDefinitions::default();
        let before = defs.families[&FontFamily::Proportional].clone();
        install_fonts(&mut defs);
        install_fonts(&mut defs); // idempotent
        for weight in WEIGHTS {
            let stack = &defs.families[&family(weight)];
            assert_eq!(stack[0], font_key(weight));
            assert_eq!(stack.len(), 1 + before.len());
            let data = &defs.font_data[&font_key(weight)];
            assert_eq!(
                data.tweak.coords,
                VariationCoords::new([(b"wght", f32::from(weight))])
            );
        }
        let prop = &defs.families[&FontFamily::Proportional];
        assert_eq!(prop[0], "roboto-flex-400");
        assert_eq!(prop.len(), 1 + before.len());
    }

    #[test]
    fn text_format_carries_tracking_and_line_height() {
        let f = TypeRole::BodyLarge.style().text_format(Color32::WHITE);
        assert_eq!(f.extra_letter_spacing, 0.5);
        assert_eq!(f.line_height, Some(24.0));
        assert_eq!(f.font_id.size, 16.0);
    }

    #[test]
    fn galleys_stay_kept_across_passes_they_are_not_drawn_in() {
        let ctx = egui::Context::default();
        let mut defs = FontDefinitions::default();
        install_fonts(&mut defs);
        ctx.set_fonts(defs);
        let job = || LayoutJob::single_section("Группа крови".into(), TypeRole::BodyLarge.style().text_format(Color32::WHITE));
        let mut kept = Vec::new();
        for i in 0..4 {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                // Laid out in the first and the last pass only.
                if i == 0 || i == 3 {
                    kept.push(layout(ui.painter(), job()));
                }
            });
            out.textures_delta.clear();
        }
        assert!(Arc::ptr_eq(&kept[0], &kept[1]));
        // A new font atlas (here for another scale) lays them out again.
        ctx.set_pixels_per_point(2.0);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| kept.push(layout(ui.painter(), job())));
        out.textures_delta.clear();
        assert!(!Arc::ptr_eq(&kept[1], &kept[2]));
    }

    #[test]
    fn text_lays_out_with_the_registered_fonts() {
        let ctx = egui::Context::default();
        let mut defs = FontDefinitions::default();
        install_fonts(&mut defs);
        ctx.set_fonts(defs);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let thin = ui.painter().layout_no_wrap(
                "Привет 0:42".into(),
                TypeRole::BodyLarge.font_id(),
                Color32::WHITE,
            );
            let bold = ui.painter().layout_no_wrap(
                "Привет 0:42".into(),
                TypeRole::BodyLarge.emphasized().with_weight(700).font_id(),
                Color32::WHITE,
            );
            assert!(thin.size().x > 10.0);
            assert!(bold.size().x > thin.size().x);
        });
        out.textures_delta.clear();
    }
}
