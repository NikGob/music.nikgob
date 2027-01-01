//! Text laid out to a width: one line cut with «…», or a few centred.

use std::sync::Arc;
use std::time::Duration;

use egui::{Align, Color32, Galley, Id, Pos2, Ui, text::TextWrapping};
#[cfg(test)]
use nikgob_core::i18n::locale;
use nikgob_core::i18n::{Locale, mobile::fmt_total_in, tracks_count_in};
use nikgob_md3e::TypeStyle;

/// `text` on one line at most `max_w` wide, cut with «…».
pub fn line(ui: &Ui, text: impl Into<String>, style: TypeStyle, color: Color32, max_w: f32) -> Arc<Galley> {
    let raw = text.into();
    crate::fonts::ensure_cjk_for_text(ui.ctx(), &raw);
    nikgob_md3e::typography::layout_one_line(ui.painter(), &raw, style, color, Some(max_w.max(1.0)))
}

/// Paints `text` on one line with its top left at `at`; returns its width.
pub fn paint_line(ui: &Ui, at: Pos2, text: impl Into<String>, style: TypeStyle, color: Color32, max_w: f32) -> f32 {
    let g = line(ui, text, style, color, max_w);
    let w = g.size().x;
    ui.painter().galley(at, g, color);
    w
}

/// Horizontal scroll offset for a marquee line overflowing its viewport by `overflow` dp.
/// Holds at the start, glides smoothly to the end, holds briefly, then glides back to 0.
#[cfg(test)]
pub fn marquee_offset(elapsed: f64, overflow: f32) -> f32 {
    nikgob_md3e::components::marquee::offset(elapsed, overflow)
}

/// Paints `text` on one line inside `max_w`; when wider than `max_w` (and
/// reduced motion is off), smoothly scrolls it horizontally with soft alpha
/// fade at any clipped edge. Returns the painted visible width (capped at `max_w`).
#[allow(dead_code)]
pub fn paint_marquee(
    ui: &Ui,
    at: Pos2,
    id: Id,
    text: impl Into<String>,
    style: TypeStyle,
    color: Color32,
    max_w: f32,
) -> f32 {
    let raw = text.into();
    crate::fonts::ensure_cjk_for_text(ui.ctx(), &raw);
    nikgob_md3e::components::marquee::paint(ui, at, id, raw, style, color, max_w)
}

/// Like [`paint_marquee`], with an explicit horizontal clip range `(left, right)`
/// so sliding strips (such as the mini-player during a swipe) smoothly fade text
/// at the strip boundaries without shifting or reflowing `max_w`.
#[allow(dead_code, clippy::too_many_arguments)]
pub fn paint_marquee_clipped(
    ui: &Ui,
    at: Pos2,
    id: Id,
    text: impl Into<String>,
    style: TypeStyle,
    color: Color32,
    max_w: f32,
    clip_x: (f32, f32),
) -> f32 {
    let raw = text.into();
    crate::fonts::ensure_cjk_for_text(ui.ctx(), &raw);
    nikgob_md3e::components::marquee::paint_clipped(ui, at, id, raw, style, color, max_w, Some(clip_x))
}


/// `text` in at most `rows` lines centred on x = 0 (paint it at the
/// centre's x), cut with «…».
pub fn centred(ui: &Ui, text: impl Into<String>, style: TypeStyle, color: Color32, max_w: f32, rows: usize) -> Arc<Galley> {
    let raw = text.into();
    crate::fonts::ensure_cjk_for_text(ui.ctx(), &raw);
    let rtl = nikgob_md3e::typography::has_rtl(&raw);
    let max_rows = rows.max(1);
    let mut job = egui::text::LayoutJob::single_section(raw, style.text_format(color));
    job.halign = Align::Center;
    job.wrap = TextWrapping { max_width: max_w.max(1.0), max_rows, break_anywhere: false, overflow_character: Some('…') };
    let galley = nikgob_md3e::typography::layout(ui.painter(), job);
    if !rtl {
        return galley;
    }
    // Pass 1 wrapped in logical order and epaint's harfrust reversed glyphs
    // inside each RTL sub-run; `bidi_visual` flips word order to visual RTL
    // while restoring logical letters inside words for pass 2.
    let reordered = galley
        .rows
        .iter()
        .map(|r| {
            let row_text: String = r.row.glyphs.iter().map(|gl| gl.chr).collect();
            nikgob_md3e::typography::bidi_visual(&row_text).into_owned()
        })
        .collect::<Vec<_>>()
        .join("\n");
    let mut vjob = egui::text::LayoutJob::single_section(reordered, style.text_format(color));
    vjob.halign = Align::Center;
    vjob.wrap = TextWrapping { max_width: f32::INFINITY, max_rows, break_anywhere: false, overflow_character: Some('…') };
    nikgob_md3e::typography::layout(ui.painter(), vjob)
}

/// «3:42», «1:02:05».
pub fn duration(d: Duration) -> String {
    let s = d.as_secs();
    let (h, m, s) = (s / 3600, (s / 60) % 60, s % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// «52 мин», «1 ч 12 мин» in `loc` ("52 min", "1 hr 12 min").
pub fn total_in(loc: Locale, d: Duration) -> String {
    fmt_total_in(loc, d)
}

/// «52 мин», «1 ч 12 мин».
#[cfg(test)]
pub fn total(d: Duration) -> String {
    total_in(locale(), d)
}

/// «14 треков» in `loc` ("14 tracks").
pub fn tracks_in(loc: Locale, n: u64) -> String {
    tracks_count_in(loc, n)
}

/// «14 треков».
#[cfg(test)]
pub fn tracks(n: u64) -> String {
    tracks_in(locale(), n)
}

/// The first letters of up to two words, for an avatar without a photo.
pub fn initials(name: &str) -> String {
    name.split_whitespace().filter_map(|w| w.chars().next()).take(2).flat_map(char::to_uppercase).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_read_as_a_clock() {
        assert_eq!(duration(Duration::from_secs(222)), "3:42");
        assert_eq!(duration(Duration::from_secs(3725)), "1:02:05");
        assert_eq!(total(Duration::from_secs(52 * 60 + 10)), "52 мин");
        assert_eq!(total(Duration::from_secs(72 * 60)), "1 ч 12 мин");
    }

    #[test]
    fn russian_plurals() {
        assert_eq!(tracks(1), "1 трек");
        assert_eq!(tracks(3), "3 трека");
        assert_eq!(tracks(11), "11 треков");
        assert_eq!(tracks(21), "21 трек");
        assert_eq!(tracks(14), "14 треков");
        assert_eq!(initials("Massive Attack"), "MA");
        assert_eq!(initials("земфира"), "З");
    }

    #[test]
    fn marquee_holds_scrolls_and_wraps_back() {
        assert_eq!(marquee_offset(0.0, 80.0), 0.0);
        assert_eq!(marquee_offset(1.0, 80.0), 0.0);
        assert_eq!(marquee_offset(10.0, 0.0), 0.0);
        let mid = marquee_offset(2.6, 100.0);
        assert!(mid > 10.0 && mid < 100.0, "mid={mid}");
        assert_eq!(marquee_offset(5.0, 100.0), 100.0);
        let back = marquee_offset(6.4, 100.0);
        assert!(back < 100.0, "back={back}");
    }

    #[test]
    fn centred_hebrew_shapes_visual_rtl_without_double_reversal() {
        let ctx = egui::Context::default();
        let mut defs = egui::FontDefinitions::default();
        nikgob_md3e::typography::install_fonts(&mut defs);
        ctx.set_fonts(defs);
        let style = TypeStyle::new(16.0, 24.0, 400, 0.0);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let shaped = |input: &str| -> String {
                let g = centred(ui, input, style, Color32::WHITE, 400.0, 2);
                g.rows[0].row.glyphs.iter().map(|gl| gl.chr).collect()
            };
            assert_eq!(shaped("זדיין"), "ןיידז");
            assert_eq!(shaped("שלום עולם"), "םלוע םולש");
            assert_eq!(shaped("Группа крови — שלום עולם"), "Группа крови — םלוע םולש");
        });
        out.textures_delta.clear();
    }

    #[test]
    fn line_truncates_from_the_logical_end_in_both_paragraph_directions() {
        let ctx = egui::Context::default();
        let mut defs = egui::FontDefinitions::default();
        nikgob_md3e::typography::install_fonts(&mut defs);
        ctx.set_fonts(defs);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let style = TypeStyle::new(16.5, 24.0, 400, 0.5);
            for (text, prefix, rtl) in [
                ("גידי גוב ויהודית רביץ - רמיקס", "גידי גוב", true),
                ("Track: גידי גוב ויהודית רביץ", "Track: גידי", false),
            ] {
                let full = line(ui, text, style, Color32::WHITE, 1000.0);
                assert_eq!(full.rows[0].text(), text);
                assert!(!full.elided);
                let width = full.size().x * 0.6;
                let g = line(ui, text, style, Color32::WHITE, width);
                assert!(g.elided && g.rows.len() == 1 && g.size().x <= width);
                let row = &g.rows[0];
                assert!(row.text().starts_with(prefix));
                assert!(!row.text().contains("רמיקס"));
                let (mark, body) = row.glyphs.split_last().unwrap();
                assert_eq!(mark.chr, '…');
                assert!(body.iter().all(|gl| if rtl { mark.pos.x < gl.pos.x } else { mark.pos.x > gl.pos.x }));
                assert!(row.glyphs.windows(2).all(|p| p[0].first_vertex <= p[1].first_vertex));
            }
        });
        out.textures_delta.clear();
    }
}
