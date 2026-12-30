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

use std::borrow::Cow;
use std::ops::Range;
use std::sync::Arc;

use egui::{
    Align, Color32, FontData, FontDefinitions, FontFamily, FontId, RichText, TextFormat,
    WidgetText,
    epaint::text::{Glyph, Row, UnicodeSegmentation as _, VariationCoords},
    text::{LayoutJob, TextWrapping},
};

/// Roboto Flex variable font (SIL OFL, see `assets/fonts/OFL.txt`).
static ROBOTO_FLEX: &[u8] = include_bytes!("../../../assets/fonts/RobotoFlex-VF.ttf");
/// Cleanroom Hebrew UI font paired with Roboto Flex for consistent Hebrew lyrics & titles.
static CARMEL_HEBREW: &[u8] = include_bytes!("../../../assets/fonts/CarmelUIHebrew-Regular.ttf");

/// Font data key for the bundled Hebrew fallback face.
pub const HEBREW_FONT_KEY: &str = "carmel-ui-hebrew";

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
    defs.font_data
        .insert(HEBREW_FONT_KEY.to_owned(), Arc::new(FontData::from_static(CARMEL_HEBREW)));
    for weight in WEIGHTS {
        let key = font_key(weight);
        let mut data = FontData::from_static(ROBOTO_FLEX);
        data.tweak.coords = VariationCoords::new([(b"wght", f32::from(weight))]);
        defs.font_data.insert(key.clone(), Arc::new(data));

        let mut stack = vec![key.clone(), HEBREW_FONT_KEY.to_owned()];
        stack.extend(
            fallbacks
                .iter()
                .filter(|f| !f.starts_with("roboto-flex-") && f.as_str() != HEBREW_FONT_KEY)
                .cloned(),
        );
        defs.families
            .insert(FontFamily::Name(key.clone().into()), stack);
    }
    let proportional = defs.families.entry(FontFamily::Proportional).or_default();
    proportional.retain(|f| !f.starts_with("roboto-flex-") && f.as_str() != HEBREW_FONT_KEY);
    proportional.insert(0, HEBREW_FONT_KEY.to_owned());
    proportional.insert(0, font_key(400));

    let monospace = defs.families.entry(FontFamily::Monospace).or_default();
    monospace.retain(|f| f != &font_key(400) && f != HEBREW_FONT_KEY);
    monospace.push(font_key(400));
    monospace.push(HEBREW_FONT_KEY.to_owned());
}

/// Fast-path check for Hebrew/Arabic or explicit RTL directional codepoints.
pub fn has_rtl(text: &str) -> bool {
    text.chars().any(|c| {
        matches!(
            c as u32,
            0x0590..=0x05FF
                | 0x0600..=0x06FF
                | 0x0750..=0x077F
                | 0x08A0..=0x08FF
                | 0xFB1D..=0xFDFF
                | 0xFE70..=0xFEFF
                | 0x200F
                | 0x202B
                | 0x202E
                | 0x2067
        )
    })
}

/// Returns true when the text's first paragraph resolves to an RTL base level.
pub fn is_rtl_paragraph(text: &str) -> bool {
    if !has_rtl(text) {
        return false;
    }
    let info = unicode_bidi::BidiInfo::new(text, None);
    info.paragraphs.first().is_some_and(|p| p.level.is_rtl())
}

fn is_combining_mark(c: char) -> bool {
    matches!(
        c as u32,
        0x0300..=0x036F | 0x0591..=0x05BD | 0x05BF | 0x05C1..=0x05C2 | 0x05C4..=0x05C5 | 0x05C7 | 0x0610..=0x061A | 0x064B..=0x065F | 0x0670
    )
}

/// Coarse script/face bucket matching how `epaint::text::segment_into_runs`
/// splits an RTL run across bundled faces (`RobotoFlex` vs `CarmelUIHebrew` vs
/// other fallbacks). Within each contiguous bucket, `epaint`'s `harfrust`
/// shaper already reverses glyphs right-to-left; across buckets on the same
/// line, `epaint` lays runs out left-to-right in logical order.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RtlRunBucket {
    Hebrew,
    Arabic,
    Other,
}

fn rtl_run_bucket(c: char) -> RtlRunBucket {
    match c as u32 {
        0x0590..=0x05FF | 0xFB1D..=0xFB4F => RtlRunBucket::Hebrew,
        0x0600..=0x06FF
        | 0x0750..=0x077F
        | 0x08A0..=0x08FF
        | 0xFB50..=0xFDFF
        | 0xFE70..=0xFEFF => RtlRunBucket::Arabic,
        _ => RtlRunBucket::Other,
    }
}

/// Reorders bidirectional runs into visual left-to-right order for `epaint`,
/// preserving logical character order inside each contiguous same-script RTL
/// sub-run so `epaint`'s native `harfrust` RTL shaper does not double-reverse
/// letters while multi-word and mixed-script RTL lines still read in true
/// visual word order.
pub fn bidi_visual_runs(text: &str) -> Cow<'_, str> {
    if !has_rtl(text) {
        return Cow::Borrowed(text);
    }
    let info = unicode_bidi::BidiInfo::new(text, None);
    let mut out = String::with_capacity(text.len());
    for (pi, para) in info.paragraphs.iter().enumerate() {
        if pi > 0 {
            out.push('\n');
        }
        let mut line = para.range.clone();
        while line.end > line.start && matches!(text.as_bytes()[line.end - 1], b'\n' | b'\r') {
            line.end -= 1;
        }
        if line.is_empty() {
            continue;
        }
        let (levels, runs) = info.visual_runs(para, line);
        for run in runs {
            let rtl = levels[run.start].is_rtl();
            let slice = &text[run];
            if !rtl {
                out.push_str(slice);
            } else {
                let mut chunks: Vec<&str> = Vec::new();
                let mut start = 0usize;
                let mut prev_bucket: Option<RtlRunBucket> = None;
                for (idx, ch) in slice.char_indices() {
                    let bucket = rtl_run_bucket(ch);
                    if let Some(pb) = prev_bucket
                        && pb != bucket
                    {
                        chunks.push(&slice[start..idx]);
                        start = idx;
                    }
                    prev_bucket = Some(bucket);
                }
                if start < slice.len() {
                    chunks.push(&slice[start..]);
                }
                for chunk in chunks.into_iter().rev() {
                    out.push_str(chunk);
                }
            }
        }
    }
    Cow::Owned(out)
}

/// Post-pass row reorderer for text already extracted from `epaint`'s
/// `Row::glyphs` (where `harfrust` has already reversed glyphs inside each
/// RTL sub-run). Reversing each RTL run as grapheme clusters restores logical
/// character order inside every RTL word while flipping word order to visual
/// right-to-left for the second `epaint` shaping pass.
///
/// Do NOT call this directly on raw logical UTF-8 passed into `epaint` (that
/// would double-reverse RTL letters); use [`bidi_visual_runs`] instead.
pub fn bidi_visual(text: &str) -> Cow<'_, str> {
    if !has_rtl(text) {
        return Cow::Borrowed(text);
    }
    let info = unicode_bidi::BidiInfo::new(text, None);
    let mut out = String::with_capacity(text.len());
    for (pi, para) in info.paragraphs.iter().enumerate() {
        if pi > 0 {
            out.push('\n');
        }
        let mut line = para.range.clone();
        while line.end > line.start && matches!(text.as_bytes()[line.end - 1], b'\n' | b'\r') {
            line.end -= 1;
        }
        if line.is_empty() {
            continue;
        }
        let (levels, runs) = info.visual_runs(para, line);
        for run in runs {
            let rtl = levels[run.start].is_rtl();
            let slice = &text[run];
            if !rtl {
                out.push_str(slice);
            } else {
                // Group each base character with any trailing combining marks so
                // reversing the run keeps marks attached to their base letter.
                let mut clusters: Vec<&str> = Vec::new();
                let mut start = 0usize;
                for (idx, ch) in slice.char_indices() {
                    if idx > start && !is_combining_mark(ch) {
                        clusters.push(&slice[start..idx]);
                        start = idx;
                    }
                }
                if start < slice.len() {
                    clusters.push(&slice[start..]);
                }
                for cluster in clusters.into_iter().rev() {
                    out.push_str(cluster);
                }
            }
        }
    }
    Cow::Owned(out)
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
        let raw = text.into();
        self.line_job(bidi_visual_runs(&raw).into_owned(), color)
    }

    fn line_job(&self, text: String, color: Color32) -> LayoutJob {
        let mut job = LayoutJob::single_section(
            text,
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

struct Kept {
    galleys: std::collections::HashMap<u64, (Arc<egui::Galley>, f64)>,
    /// Monotonic font-atlas generation when these galleys were laid out:
    /// normal atlas growth keeps the same generation, whereas a recreated
    /// atlas bumps it so cached UVs are never reused against a new atlas.
    atlas_gen: u64,
    pass: u64,
    /// Pass timestamp cached once per pass to avoid locking `ctx.input` per string.
    now: f64,
    swept: f64,
}

impl Default for Kept {
    fn default() -> Self {
        Self {
            galleys: std::collections::HashMap::new(),
            atlas_gen: 0,
            pass: u64::MAX,
            now: 0.0,
            swept: 0.0,
        }
    }
}

/// How long a galley nobody laid out stays kept, and how many are.
const KEEP_S: f64 = 120.0;
const KEEP_MAX: usize = 4096;

fn kept_cache(ctx: &egui::Context) -> Arc<std::sync::Mutex<Kept>> {
    let id = egui::Id::new("md3e-kept-galleys");
    ctx.data(|d| d.get_temp::<Arc<std::sync::Mutex<Kept>>>(id))
        .unwrap_or_else(|| {
            ctx.data_mut(|d| {
                d.get_temp_mut_or_default::<Arc<std::sync::Mutex<Kept>>>(id)
                    .clone()
            })
        })
}

fn sync_kept_pass(ctx: &egui::Context, k: &mut Kept, pass: u64) -> f64 {
    if k.pass != pass {
        k.pass = pass;
        let now = ctx.input(|i| i.time);
        let atlas_gen = ctx.fonts(|f| f.font_atlas_generation());
        k.now = now;
        if k.atlas_gen != atlas_gen {
            k.galleys.clear();
            k.atlas_gen = atlas_gen;
        }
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
    k.now
}

/// Keep each glyph's mesh adjacent to it in logical order. TextEdit colors a
/// selection by slicing between the first vertices of its two logical ends.
fn pack_logical_glyphs(row: &Row, body_len: usize) -> Row {
    let mut out = row.clone();
    let glyphs = &row.glyphs;
    if glyphs[..body_len].is_sorted_by_key(|g| g.cluster) {
        return out;
    }
    let visuals = &mut out.visuals;
    let range = visuals.glyph_vertex_range.clone();
    let mesh = &mut visuals.mesh;
    let vertices = &row.visuals.mesh.vertices;
    let first_index = visuals.glyph_index_start;
    let indices = &row.visuals.mesh.indices;

    // Spaces and invisible continuations own empty slices and may share
    // their next vertex. Keep the synthetic ellipsis last even on a tie.
    let mut order: Vec<_> = (0..glyphs.len()).collect();
    order[..body_len].sort_unstable_by_key(|&i| (glyphs[i].cluster, i));
    let mut dst = range.start;
    let mut index = first_index;
    for (glyph, i) in out.glyphs.iter_mut().zip(order) {
        let old = glyphs[i];
        *glyph = old;
        glyph.first_vertex = dst as u32;
        let src = old.first_vertex as usize;
        let end = glyphs.get(i + 1).map_or(range.end, |g| g.first_vertex as usize);
        let count = end - src;
        mesh.vertices[dst..dst + count].copy_from_slice(&vertices[src..end]);
        let start = first_index + (src - range.start) / 4 * 6;
        for &v in &indices[start..start + count / 4 * 6] {
            mesh.indices[index] = glyph.first_vertex + (v - old.first_vertex);
            index += 1;
        }
        dst += count;
    }
    debug_assert_eq!(dst, range.end);
    debug_assert_eq!(index, first_index + range.len() / 4 * 6);
    out
}

struct Cluster {
    byte: usize,
    glyphs: Range<usize>,
}

/// A shaping cluster may contain multiple drawn glyphs, or a ligature
/// followed by invisible placeholders with their own source byte offsets.
fn logical_clusters(glyphs: &[Glyph]) -> Vec<Cluster> {
    let mut clusters = Vec::with_capacity(glyphs.len());
    let mut start = 0;
    for group in glyphs.chunk_by(|a, b| {
        a.cluster == b.cluster || (b.advance_width == 0.0 && b.uv_rect.is_nothing())
    }) {
        let end = start + group.len();
        clusters.push(Cluster { byte: group[0].cluster as usize, glyphs: start..end });
        start = end;
    }
    clusters
}

/// Runs from the Unicode bidi algorithm cover disjoint byte ranges. Select
/// whole clusters by their first byte, even when a mark crosses a run boundary.
fn reorder_row(
    row: &mut Row,
    job: &LayoutJob,
    bidi: &unicode_bidi::BidiInfo<'_>,
    para: &unicode_bidi::ParagraphInfo,
    elided: bool,
    ppp: f32,
) {
    let body_len = row.glyphs.len() - usize::from(elided);
    let clusters = logical_clusters(&row.glyphs[..body_len]);
    let rtl = para.level.is_rtl();
    let ellipsis = body_len..row.glyphs.len();
    let ellipsis_byte = row.glyphs[ellipsis.end - 1].cluster as usize;
    // The shaper reports the first scalar of the cluster for every mark.
    // Restore the logical scalars for Row::text without changing the quads.
    let mut row_end = para.range.start;
    for (idx, cluster) in clusters.iter().enumerate() {
        let next_byte = clusters
            .get(idx + 1)
            .map_or(para.range.end, |n| n.byte.min(para.range.end));
        let mut chars = job
            .text
            .get(cluster.byte..next_byte.max(cluster.byte))
            .unwrap_or_default()
            .chars();
        row_end = cluster.byte;
        for glyph in &mut row.glyphs[cluster.glyphs.clone()] {
            if let Some(ch) = chars.next() {
                glyph.chr = ch;
                row_end += ch.len_utf8();
            }
        }
    }

    let mut pen_x = 0.0;
    let mut first = true;
    let mut place = |range: Range<usize>, byte: usize, rtl: bool| {
        if !first {
            pen_x += job.format_at_byte(byte.into()).extra_letter_spacing;
        }
        first = false;
        let end = row.glyphs.get(range.end).map_or(row.visuals.glyph_vertex_range.end, |g| g.first_vertex as usize);
        let glyphs = &mut row.glyphs[range];
        let start = glyphs[0].first_vertex as usize;
        let origin = glyphs.iter().find(|g| g.advance_width > 0.0).unwrap_or(&glyphs[0]);
        let dx = ((pen_x - origin.pos.x) * ppp).round() / ppp;
        // Move base and marks together, preserving the shaper's GPOS offsets.
        for glyph in glyphs {
            glyph.rtl = rtl;
            glyph.pos.x += dx;
            pen_x += glyph.advance_width;
        }
        for vertex in &mut row.visuals.mesh.vertices[start..end] {
            vertex.pos.x += dx;
        }
    };
    if elided && rtl {
        place(ellipsis.clone(), ellipsis_byte, true);
    }
    let start = clusters.first().map_or(para.range.end, |c| c.byte);
    let last = row_end.min(para.range.end);
    let end = start + job.text.get(start..last).unwrap_or_default().trim_end_matches(['\r', '\n']).len();
    if start < end {
        let (levels, runs) = bidi.visual_runs(para, start..end);
        for run in runs {
            let from = clusters.partition_point(|c| c.byte < run.start);
            let to = clusters.partition_point(|c| c.byte < run.end);
            if levels[run.start].is_rtl() {
                for c in clusters[from..to].iter().rev() {
                    place(c.glyphs.clone(), c.byte, true);
                }
            } else {
                for c in &clusters[from..to] {
                    place(c.glyphs.clone(), c.byte, false);
                }
            }
        }
    }
    let covered = clusters.partition_point(|c| c.byte < end);
    // A CR or a paragraph separator retained by single-line shaping still
    // occupies a logical slot, even outside the trimmed bidi range.
    for c in &clusters[covered..] {
        place(c.glyphs.clone(), c.byte, rtl);
    }
    if elided && !rtl {
        place(ellipsis, ellipsis_byte, false);
    }
    row.size.x = pen_x;
    row.visuals.mesh_bounds = row.visuals.mesh.calc_bounds();
}

/// Resolve the visual order of a logically shaped galley, keeping its glyph
/// and selection indices in source order. The original font cache is shared.
pub fn reorder_galley_bidi(galley: Arc<egui::Galley>) -> Arc<egui::Galley> {
    layout_rows(galley, None)
}

/// With a paragraph box, anchor each row inside it according to the paragraph
/// level. Otherwise preserve the job's alignment about x = 0.
fn layout_rows(mut galley: Arc<egui::Galley>, paragraph: Option<(f32, bool)>) -> Arc<egui::Galley> {
    if galley.rows.is_empty() {
        return galley;
    }
    let job = Arc::clone(&galley.job);
    let bidi = has_rtl(&job.text).then(|| unicode_bidi::BidiInfo::new(&job.text, None)).filter(|b| b.has_rtl());
    if bidi.is_none() && !matches!(paragraph, Some((_, true))) {
        return galley;
    }
    let out = Arc::make_mut(&mut galley);
    let ppp = out.pixels_per_point;
    let num_rows = out.rows.len();
    out.rect = egui::Rect::NOTHING;
    out.mesh_bounds = egui::Rect::NOTHING;
    for (i, placed) in out.rows.iter_mut().enumerate() {
        let mut rtl = false;
        if let Some(bidi) = &bidi && !placed.glyphs.is_empty() {
            let elided = out.elided && i + 1 == num_rows && job.wrap.overflow_character.is_some();
            let body_len = placed.glyphs.len() - usize::from(elided);
            let mut row = pack_logical_glyphs(&placed.row, body_len);
            let start = row.glyphs[0].cluster as usize;
            let pi = bidi.paragraphs.partition_point(|p| p.range.end <= start);
            if let Some(para) = bidi.paragraphs.get(pi) {
                rtl = para.level.is_rtl();
                reorder_row(&mut row, &job, bidi, para, elided, ppp);
            }
            placed.row = Arc::new(row);
        }
        let x = match paragraph {
            Some((width, center)) => {
                let free = (width - placed.size.x).max(0.0);
                if center { free * 0.5 } else if rtl { free } else { 0.0 }
            }
            None => -job.halign.to_factor() * placed.size.x,
        };
        placed.pos.x = (x * ppp).round() / ppp;
        out.rect |= placed.rect();
        out.mesh_bounds |= placed.visuals.mesh_bounds.translate(placed.pos.to_vec2());
    }
    galley
}

/// Single-line TextEdit layout. Preserve trailing spaces as cursor positions.
pub fn layout_text_edit_bidi(
    ui: &egui::Ui,
    text: &dyn egui::TextBuffer,
    font_id: FontId,
    color: Color32,
    wrap_width: f32,
) -> Arc<egui::Galley> {
    let mut job = LayoutJob::simple_singleline(text.as_str().to_owned(), font_id, color);
    job.wrap.max_width = wrap_width;
    job.keep_trailing_whitespace = true;
    let galley = ui.fonts_mut(|f| {
        let format = &mut job.sections[0].format;
        format.line_height = Some(f.row_height(&format.font_id) + ui.spacing().extra_text_line_spacing);
        f.layout_job(job)
    });
    reorder_galley_bidi(galley)
}

/// Keep the final, aligned rows so scrolling does not repeat bidi resolution
/// or copy lyric meshes on every frame.
pub fn layout_bidi_paragraph(
    painter: &egui::Painter,
    text: &str,
    style: TypeStyle,
    color: Color32,
    max_width: f32,
    center_align: bool,
) -> Arc<egui::Galley> {
    let width = max_width.max(1.0);
    let format = style.text_format(color);
    let key = egui::util::hash(("paragraph", text, &format, width.to_bits(), center_align));
    kept_layout(painter, key, || {
        let mut job = LayoutJob::single_section(text.to_owned(), format);
        job.wrap = TextWrapping::wrap_at_width(width);
        let galley = painter.layout_job(job);
        let width = if width.is_finite() { width } else { galley.size().x };
        layout_rows(galley, Some((width, center_align)))
    })
}

pub fn paint_bidi_paragraph(
    ui: &mut egui::Ui,
    text: &str,
    style: TypeStyle,
    color: Color32,
    center_align: bool,
) {
    let width = ui.available_width().max(1.0);
    let galley = layout_bidi_paragraph(ui.painter(), text, style, color, width, center_align);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, galley.size().y), egui::Sense::hover());
    ui.painter().galley(rect.min, galley, color);
}

/// Reuse the same DPI and font-atlas invalidation for raw and post-processed text.
fn kept_layout(
    painter: &egui::Painter,
    key: u64,
    make: impl FnOnce() -> Arc<egui::Galley>,
) -> Arc<egui::Galley> {
    let ctx = painter.ctx();
    let kept = kept_cache(ctx);
    let pass = ctx.cumulative_pass_nr();
    let key = egui::util::hash((key, painter.pixels_per_point().to_bits()));
    let now = {
        let mut k = kept.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = sync_kept_pass(ctx, &mut k, pass);
        if let Some((g, used)) = k.galleys.get_mut(&key) {
            *used = now;
            return g.clone();
        }
        now
    };
    let g = make();
    let atlas_gen = ctx.fonts(|f| f.font_atlas_generation());
    let mut k = kept.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if k.atlas_gen != atlas_gen {
        k.galleys.clear();
        k.atlas_gen = atlas_gen;
    }
    k.galleys.insert(key, (g.clone(), now));
    g
}

/// The same galley as `painter.layout_job(job)`, kept across frames.
pub fn layout(painter: &egui::Painter, job: LayoutJob) -> Arc<egui::Galley> {
    kept_layout(painter, egui::util::hash(("layout", &job)), || painter.layout_job(job))
}

/// Shape in logical order. A truncated row keeps the original job so even a
/// prefix containing only numbers inherits the paragraph's base direction.
fn layout_rtl_line(
    painter: &egui::Painter,
    text: &str,
    style: TypeStyle,
    color: Color32,
    width: f32,
) -> Arc<egui::Galley> {
    let line = text.split('\n').next().unwrap_or_default();
    let shape = |value: String| {
        let mut job = style.line_job(value, color);
        job.wrap = TextWrapping::no_max_width();
        job.round_output_to_gui = false;
        painter.layout_job(job)
    };
    let full = shape(line.to_owned());
    if line.len() == text.len() && full.size().x <= width + 0.25 {
        return reorder_galley_bidi(full);
    }

    // Only cut at grapheme boundaries. Verify the shaped width because the
    // last character's kerning or contextual form can change at the cut.
    let ellipsis = shape("…".to_owned());
    let budget = width - ellipsis.size().x - style.tracking;
    let ends: Vec<_> = line.grapheme_indices(true)
        .filter(|(_, s)| !s.trim().is_empty())
        .map(|(i, s)| i + s.len())
        .collect();
    let count = ends.partition_point(|&end| shape(line[..end].to_owned()).size().x <= budget);
    let mut g = if count == 0 {
        ellipsis
    } else {
        let end = ends[count - 1];
        // An independent section prevents a trailing RTL punctuation run
        // in the same font from absorbing and reversing the ellipsis.
        let mut job = style.line_job(format!("{}…", &line[..end]), color);
        let mut tail = job.sections[0].clone();
        job.sections[0].byte_range.end = end.into();
        tail.byte_range.start = end.into();
        job.sections.push(tail);
        painter.layout_job(job)
    };
    let out = Arc::make_mut(&mut g);
    let mut original = style.line_job(text.to_owned(), color);
    original.wrap = TextWrapping::truncate_at_width(width);
    out.job = Arc::new(original);
    out.elided = true;
    reorder_galley_bidi(g)
}

fn layout_one_line_whole(
    painter: &egui::Painter,
    text: &str,
    style: TypeStyle,
    color: Color32,
    max_width: Option<f32>,
) -> Arc<egui::Galley> {
    let key = egui::util::hash((
        "line", text, style.size.to_bits(), style.line_height.to_bits(), style.weight,
        style.tracking.to_bits(), color, max_width.map(f32::to_bits),
    ));
    kept_layout(painter, key, || {
        if let Some(width) = max_width && has_rtl(text) {
            return layout_rtl_line(painter, text, style, color, width);
        }
        let mut job = style.job(text, color);
        if let Some(width) = max_width {
            job.wrap = TextWrapping::truncate_at_width(width);
        }
        painter.layout_job(job)
    })
}

/// Zero-allocation cache-hit single-line galley lookup (matches `style.job` +
/// optional `TextWrapping::truncate_at_width` and [`layout_sized`]).
pub fn layout_one_line(
    painter: &egui::Painter,
    text: &str,
    style: TypeStyle,
    color: Color32,
    max_width: Option<f32>,
) -> Arc<egui::Galley> {
    let base = style.size.round().max(1.0);
    if (style.size - base).abs() >= 1e-3 && style.size.is_finite() {
        let k = base / style.size;
        let at = TypeStyle {
            size: base,
            line_height: style.line_height * k,
            tracking: style.tracking * k,
            weight: style.weight,
        };
        let scaled_max = max_width.map(|w| (w * k).max(1.0));
        return scale_galley(&layout_one_line_whole(painter, text, at, color, scaled_max), 1.0 / k);
    }
    layout_one_line_whole(painter, text, style, color, max_width.map(|w| w.max(1.0)))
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
    use egui::text::CharIndex;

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
            assert_eq!(stack[1], HEBREW_FONT_KEY);
            assert_eq!(stack.len(), 2 + before.len());
            let data = &defs.font_data[&font_key(weight)];
            assert_eq!(
                data.tweak.coords,
                VariationCoords::new([(b"wght", f32::from(weight))])
            );
        }
        let prop = &defs.families[&FontFamily::Proportional];
        assert_eq!(prop[0], "roboto-flex-400");
        assert_eq!(prop[1], HEBREW_FONT_KEY);
        assert_eq!(prop.len(), 2 + before.len());
    }

    #[test]
    fn install_populates_monospace_fallback_stack() {
        let mut defs = FontDefinitions::empty();
        install_fonts(&mut defs);
        let stack = defs
            .families
            .get(&FontFamily::Monospace)
            .expect("monospace family");
        assert!(!stack.is_empty());
        assert!(stack.iter().any(|key| key == "roboto-flex-400"));
        assert!(stack.iter().any(|key| key == HEBREW_FONT_KEY));
    }

    #[test]
    fn bidi_visual_runs_preserves_word_letters_and_reorders_words_for_epaint() {
        assert_eq!(bidi_visual_runs("Hello Привет"), "Hello Привет");
        assert!(!has_rtl("Hello Привет"));
        assert!(has_rtl("שלום"));
        assert!(is_rtl_paragraph("שלום עולם"));
        assert!(!is_rtl_paragraph("Playing from \"שלום\""));
        // Single Hebrew word stays in logical UTF-8 so epaint shapes it RTL once.
        assert_eq!(bidi_visual_runs("זדיין"), "זדיין");
        assert_eq!(bidi_visual_runs("Playing from \"זדיין\""), "Playing from \"זדיין\"");
        // Multi-word and mixed RTL reorder words visually while keeping letters logical.
        assert_eq!(bidi_visual_runs("שלום עולם"), "עולם שלום");
        assert_eq!(
            bidi_visual_runs("Группа крови — שלום עולם"),
            "Группа крови — עולם שלום"
        );
        assert_eq!(bidi_visual_runs("שלום 2026"), "2026 שלום");
        // Combining niqqud stays intact in logical order for harfrust GPOS shaping.
        assert_eq!(
            bidi_visual_runs("\u{05D1}\u{05BC}\u{05B0}\u{05E8}\u{05B5}\u{05D0}"),
            "\u{05D1}\u{05BC}\u{05B0}\u{05E8}\u{05B5}\u{05D0}"
        );
        // Post-layout row helper (used after epaint's first pass) reverses clusters cleanly.
        assert_eq!(bidi_visual("ןיידז"), "זדיין");
        assert_eq!(bidi_visual("םולש םלוע"), "עולם שלום");
    }

    #[test]
    fn hebrew_job_shapes_visual_rtl_without_double_reversal() {
        let ctx = egui::Context::default();
        let mut defs = FontDefinitions::default();
        install_fonts(&mut defs);
        ctx.set_fonts(defs);
        let style = TypeRole::BodyLarge.style();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let shaped = |input: &str| -> String {
                let g = layout(ui.painter(), style.job(input, Color32::WHITE));
                g.rows[0].row.glyphs.iter().map(|gl| gl.chr).collect()
            };
            // Visual left-to-right glyph sequence reads right-to-left as the logical Hebrew.
            assert_eq!(shaped("זדיין"), "ןיידז");
            assert_eq!(shaped("שלום עולם"), "םלוע םולש");
            assert_eq!(
                shaped("Группа крови — שלום עולם"),
                "Группа крови — םלוע םולש"
            );
            assert_eq!(shaped("Playing from \"זדיין\""), "Playing from \"ןיידז\"");
            assert_eq!(shaped("שלום 2026"), "2026 םולש");
            assert_eq!(shaped("שלום, עולם!"), "!םלוע ,םולש");
        });
        out.textures_delta.clear();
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

    fn with_fonts(run: impl FnMut(&mut egui::Ui)) {
        let ctx = egui::Context::default();
        let mut defs = FontDefinitions::default();
        install_fonts(&mut defs);
        ctx.set_fonts(defs);
        let mut output = ctx.run_ui(egui::RawInput::default(), run);
        output.textures_delta.clear();
    }

    fn visual_text(row: &Row) -> String {
        let mut glyphs = row.glyphs.clone();
        glyphs.sort_by(|a, b| a.pos.x.total_cmp(&b.pos.x));
        glyphs.iter().map(|g| g.chr).collect()
    }

    fn edit(ui: &egui::Ui, text: &str) -> Arc<egui::Galley> {
        layout_text_edit_bidi(ui, &text, TypeRole::BodyLarge.font_id(), Color32::WHITE, f32::INFINITY)
    }

    #[test]
    fn text_edit_keeps_logical_indices_and_paints_hebrew_words_right_to_left() {
        with_fonts(|ui| {
            for text in ["באה מאהבה", "הלוואי שיכולנו לשמוח מכל הלב", "באה "] {
                let mut value = text.to_owned();
                let result = egui::TextEdit::singleline(&mut value)
                    .desired_width(80.0)
                    .layouter(&mut |ui, buffer, _| edit(ui, buffer.as_str()))
                    .show(ui);
                let g = result.galley;
                assert_eq!(g.rows.len(), 1);
                let row = &g.rows[0];
                assert_eq!(g.text(), text);
                assert_eq!(row.text(), text);
                assert_eq!(row.glyphs.len(), text.chars().count());
                assert!(row.glyphs.iter().all(|gl| gl.rtl));
                assert!(row.glyphs.windows(2).all(|p| p[0].pos.x > p[1].pos.x));
                assert!(row.glyphs.windows(2).all(|p| p[0].first_vertex <= p[1].first_vertex));
                assert_eq!(row.glyphs.last().unwrap().pos.x, 0.0);
                assert_eq!(g.pos_from_cursor(g.end()).min.x, 0.0);
                assert_eq!(row.char_at(0.0), g.end().index);
                assert_eq!(g.cursor_left_one_character(&g.begin()).index, CharIndex(1));
                assert_eq!(g.cursor_right_one_character(&g.end()).index, g.end().index - 1);
            }
        });
    }

    #[test]
    fn mixed_run_cursors_follow_visual_positions_and_hit_the_logical_end() {
        use egui::text::CCursor;
        with_fonts(|ui| {
            for (text, visual, column, left, right) in [
                ("באה 123", "123 האב", 5, 4, 6),
                ("Hello שלום עולם", "Hello םלוע םולש", 8, 9, 7),
            ] {
                let g = edit(ui, text);
                let row = &g.rows[0];
                assert_eq!(row.text(), text);
                assert_eq!(visual_text(row), visual);
                let last = row.glyphs.last().unwrap();
                let end = if last.rtl { last.pos.x } else { last.max_x() };
                assert!(end > 0.0 && end < row.size.x);
                assert_eq!(g.pos_from_cursor(g.end()).min.x, end);
                assert_eq!(row.char_at(end), g.end().index);
                let cursor = CCursor::new(column);
                assert_eq!(row.char_at(row.x_offset(cursor.index)), cursor.index);
                assert_eq!(g.cursor_left_one_character(&cursor).index, CharIndex(left));
                assert_eq!(g.cursor_right_one_character(&cursor).index, CharIndex(right));
            }
        });
    }

    #[test]
    fn logical_selection_recolors_only_its_glyph_quads_and_preserves_decorations() {
        use egui::text::{CCursor, CCursorRange};
        with_fonts(|ui| {
            let text = "באה מאהבה";
            let mut format = TypeRole::BodyLarge.style().text_format(Color32::WHITE);
            format.background = Color32::BLACK;
            format.underline = egui::Stroke::new(1.0, Color32::RED);
            format.strikethrough = format.underline;
            let raw = ui.painter().layout_job(LayoutJob::single_section(text.into(), format));
            let mut g = reorder_galley_bidi(raw.clone());
            let before = &raw.rows[0].visuals;
            let after = &g.rows[0].visuals;
            let range = after.glyph_vertex_range.clone();
            let indices = after.glyph_index_start..after.glyph_index_start + range.len() / 4 * 6;
            assert!(range.start > 0 && range.end < after.mesh.vertices.len());
            assert_eq!(before.mesh.vertices[..range.start], after.mesh.vertices[..range.start]);
            assert_eq!(before.mesh.vertices[range.end..], after.mesh.vertices[range.end..]);
            assert_eq!(before.mesh.indices[..indices.start], after.mesh.indices[..indices.start]);
            assert_eq!(before.mesh.indices[indices.end..], after.mesh.indices[indices.end..]);
            for (i, quad) in after.mesh.indices[indices].chunks_exact(6).enumerate() {
                let first = (range.start + 4 * i) as u32;
                assert!(quad.iter().all(|v| (first..first + 4).contains(v)));
            }
            for glyph in &g.rows[0].glyphs {
                if glyph.uv_rect.is_nothing() {
                    continue;
                }
                let old = raw.rows[0].glyphs.iter().find(|gl| gl.cluster == glyph.cluster).unwrap();
                let v0 = before.mesh.vertices[old.first_vertex as usize];
                let v1 = after.mesh.vertices[glyph.first_vertex as usize];
                assert_eq!(v0.uv, v1.uv);
                assert!(((v1.pos.x - v0.pos.x) - (glyph.pos.x - old.pos.x)).abs() < 0.001);
            }
            let selection = CCursorRange::two(CCursor::new(0), CCursor::new(3));
            assert_eq!(selection.slice_str(g.text()), "באה");
            let mut visuals = ui.visuals().clone();
            visuals.selection.stroke.color = Color32::GREEN;
            egui::text_selection::visuals::paint_text_selection(&mut g, &visuals, &selection, None);
            let mesh = &g.rows[0].visuals.mesh;
            assert!(mesh.is_valid());
            let split = g.rows[0].glyphs[3].first_vertex as usize;
            assert!(mesh.vertices[range.start..split].iter().all(|v| v.color == Color32::GREEN));
            assert!(mesh.vertices[split..range.end].iter().all(|v| v.color == Color32::WHITE));
        });
    }

    #[test]
    fn niqqud_keeps_shaped_offsets_and_continuations_keep_character_slots() {
        with_fonts(|ui| {
            let text = "בָּרֵךְ שלום";
            let format = TypeRole::BodyLarge.style().text_format(Color32::WHITE);
            let raw = ui.painter().layout_job(LayoutJob::single_section(text.into(), format));
            let g = reorder_galley_bidi(raw.clone());
            assert_eq!(g.rows[0].text(), text);
            let cluster = |row: &Row| row.glyphs.iter().filter(|g| g.cluster == 0).copied().collect::<Vec<_>>();
            let before = cluster(&raw.rows[0]);
            let after = cluster(&g.rows[0]);
            assert!(before.len() >= 2);
            assert_eq!(before.len(), after.len());
            let dx = after[0].pos.x - before[0].pos.x;
            assert!(dx > 0.0);
            for (a, b) in before.iter().zip(&after) {
                assert!((b.pos.x - a.pos.x - dx).abs() < 0.001);
                assert_eq!(a.pos.y, b.pos.y);
                assert_eq!(a.uv_rect, b.uv_rect);
            }
            for text in ["אב e\u{301}", "באה 👩‍👩‍👧‍👦", "באה 🇮🇱"] {
                let g = edit(ui, text);
                assert_eq!(g.rows[0].text(), text);
                assert_eq!(g.end().index.0, text.chars().count());
            }
        });
    }

    #[test]
    fn wrapped_lyrics_follow_the_paragraph_direction_and_cache_final_rows() {
        with_fonts(|ui| {
            let style = TypeRole::BodyLarge.style();
            let text = "הלוואי שיכולנו לשמוח מכל הלב\n\nHello שלום\nבאה מאהבה\n";
            let width = 128.0;
            let make = |center| layout_bidi_paragraph(ui.painter(), text, style, Color32::WHITE, width, center);
            let right = make(false);
            let centered = make(true);
            assert!(Arc::ptr_eq(&right, &make(false)));
            assert!(Arc::ptr_eq(&centered, &make(true)));
            assert!(right.rows[0].text().starts_with("הלוואי"));
            assert!(!right.rows[0].ends_with_newline);
            assert!(!right.rows[1].text().is_empty());
            assert_eq!(right.rows.len(), centered.rows.len());
            let mut logical = String::new();
            for (r, c) in right.rows.iter().zip(&centered.rows) {
                assert_eq!(r.text(), c.text());
                assert_eq!(r.pos.y, c.pos.y);
                let free = (width - r.size.x).max(0.0);
                if r.text().starts_with("Hello") || r.glyphs.is_empty() {
                    assert_eq!(r.pos.x, 0.0);
                } else {
                    assert!(r.glyphs.windows(2).all(|p| p[0].pos.x > p[1].pos.x));
                    assert_eq!(r.pos.x, free.round());
                }
                assert_eq!(c.pos.x, (free * 0.5).round());
                logical += &r.text();
                if r.ends_with_newline {
                    logical.push('\n');
                }
            }
            assert_eq!(logical, text);
            assert!(right.rows.last().unwrap().glyphs.is_empty());
            assert_eq!(right.end().index.0, text.chars().count());
        });
    }

    #[test]
    fn rtl_elision_keeps_the_longest_logical_prefix_at_the_correct_edge() {
        with_fonts(|ui| {
            let style = TypeRole::BodyLarge.style();
            let line = |text: &str, w| layout_one_line(ui.painter(), text, style, Color32::WHITE, Some(w));
            for (text, prefix, rtl) in [
                ("גידי גוב ויהודית רביץ - רמיקס", "גידי גוב", true),
                ("Track: גידי גוב ויהודית רביץ", "Track: גידי", false),
                ("שלום world music", "שלום wor", true),
                ("123 באה מאהבה", "123", true),
                ("בָּרֵךְ שלום", "בָּ", true),
                ("אב 👩‍👩‍👧‍👦 שלום", "אב 👩‍👩‍👧‍👦", true),
            ] {
                let width = line(&format!("{prefix}…"), 1000.0).size().x + 0.2;
                let g = line(text, width);
                assert!(g.elided && g.rows.len() == 1, "{text}");
                assert!(g.size().x <= width + 0.001, "{text}");
                assert_eq!(g.text(), text);
                let row = &g.rows[0];
                assert_eq!(row.text(), format!("{prefix}…"));
                let (ellipsis, body) = row.glyphs.split_last().unwrap();
                assert_eq!(ellipsis.chr, '…');
                assert_eq!(ellipsis.rtl, rtl);
                assert!(body.iter().all(|gl| if rtl { gl.pos.x > ellipsis.pos.x } else { gl.pos.x < ellipsis.pos.x }));
                if !rtl {
                    assert!(visual_text(row).starts_with("Track: "));
                }
            }
            let tiny = line("באה מאהבה", 1.0);
            assert_eq!(tiny.rows[0].text(), "…");
            assert!(tiny.elided && tiny.rows[0].glyphs[0].rtl);
            let full = line("באה מאהבה", 1000.0);
            assert!(!full.elided);
            assert_eq!(full.rows[0].text(), "באה מאהבה");
        });
    }

    #[test]
    fn rtl_arrow_keys_clamp_at_visual_edges_without_wrapping() {
        with_fonts(|ui| {
            let text = "שלום עולם";
            let g = layout_text_edit_bidi(
                ui,
                &text,
                TypeRole::BodyLarge.font_id(),
                Color32::WHITE,
                f32::INFINITY,
            );
            let start = egui::text::CCursor::new(0); // visual right edge on pure RTL
            let end = g.end(); // visual left edge on pure RTL
            assert_eq!(
                g.cursor_right_one_character(&start).index,
                start.index,
                "pressing Right at the visual right edge must not wrap to the left edge"
            );
            assert_eq!(
                g.cursor_left_one_character(&end).index,
                end.index,
                "pressing Left at the visual left edge must not wrap to the right edge"
            );
            assert_ne!(
                g.cursor_left_one_character(&start).index,
                start.index,
                "pressing Left from visual right edge advances into the RTL word"
            );
            assert_ne!(
                g.cursor_right_one_character(&end).index,
                end.index,
                "pressing Right from visual left edge moves back into the RTL word"
            );
        });
    }
}
