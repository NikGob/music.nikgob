//! Building blocks shared by pages: section headers, horizontal card rows,
//! cards with their context menus, track lists, shape-cropped avatars.

use egui::{
    Color32, Id, Rect, Response, Sense, Stroke, Ui, UiBuilder, pos2, vec2,
};
use nikgob_core::i18n;
use nikgob_shapes::MaterialShape;
use std::collections::HashMap;

use nikgob_view::{
    AlbumMark, ArtistCard, Command, LIKED_PLAYLIST, LikeTarget, PlaylistCard, PlaylistId, ReleaseCard, ReleaseId,
    ReleaseLine, Route, SourceKind, Status, TrackId, TrackRow, ViewState, WishlistScope, WishlistStatus, WishlistView,
};

use super::{Ask, PageState};
use crate::{
    Icon, Theme, TypeRole,
    components::{
        Equalizer, IconButton, Leading, ListItem, MediaCard, Menu, MenuItem, Radii, Size, Style,
        anim, paint,
    },
    screens::{artist_links, common},
    tokens::shape,
};
mod cards;
mod menu;
mod track_list;

pub use cards::*;
pub use menu::{Row, SubId, menu_of, sub_rows_mut};
pub use track_list::*;

#[cfg(test)]
pub use menu::{row_acts, row_items, shown_rows, sub_rows};

#[cfg(test)]
mod tests;
#[cfg(test)]
mod menu_tests;


pub const CARD_W: f32 = 160.0;
pub const CARD_GAP: f32 = 12.0;
pub const SECTION_GAP: f32 = 32.0;

/// A quiet line of text with one button after it, centred on the line;
/// under it when the line is long for the width. `button`: its label, icon,
/// style and id. True when the button was clicked.
pub fn quiet_line(ui: &mut Ui, text: &str, button: Option<(&str, Option<Icon>, Style, &str)>) -> bool {
    let s = Theme::get(ui.ctx()).scheme;
    let text_w = ui
        .painter()
        .layout_no_wrap(text.to_owned(), TypeRole::BodyMedium.font_id(), s.on_surface_variant)
        .size()
        .x;
    // The button: its label, an icon and the padding.
    let button_w = button.map_or(0.0, |(label, icon, ..)| {
        let label_w = ui.painter().layout_no_wrap(label.to_owned(), TypeRole::LabelLarge.font_id(), s.primary).size().x;
        label_w + if icon.is_some() { 64.0 } else { 48.0 }
    });
    let mut clicked = false;
    let mut add_button = |ui: &mut Ui| {
        if let Some((label, icon, style, salt)) = button {
            let mut b = crate::components::Button::new(label).style(style).id_salt(salt);
            if let Some(i) = icon {
                b = b.icon(i);
            }
            clicked = ui.add(b).clicked();
        }
    };
    if text_w + button_w + 8.0 <= ui.available_width() {
        ui.allocate_ui_with_layout(vec2(ui.available_width(), 40.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.label(TypeRole::BodyMedium.style().rich(text, s.on_surface_variant));
            add_button(ui);
        });
    } else {
        ui.label(TypeRole::BodyMedium.style().rich_para(text, s.on_surface_variant));
        add_button(ui);
    }
    clicked
}

/// «Перемешать» of a page's action row: a button, or in a narrow page an
/// icon button, so the row keeps to one line.
pub fn shuffle_member(ui: &Ui) -> crate::components::Member {
    if ui.available_width() < 640.0 {
        IconButton::new(Icon::Shuffle).size(Size::M).style(Style::Tonal).tooltip(i18n::common().shuffle).into()
    } else {
        crate::components::Button::new(i18n::common().shuffle).icon(Icon::Shuffle).size(Size::M).style(Style::Tonal).into()
    }
}

/// Title-large section header with an optional "Все →" text button.
/// Returns true when "Все" is clicked.
pub fn section_header(ui: &mut Ui, title: &str, all: bool) -> bool {
    section_header_with(ui, title, all.then_some((i18n::common().all, Icon::ArrowForward)))
}

/// [`section_header`] with its own text button on the right («Слушать
/// всё» with ▶). True when it is clicked.
pub fn section_header_with(ui: &mut Ui, title: &str, action: Option<(&str, Icon)>) -> bool {
    let s = Theme::get(ui.ctx()).scheme;
    let mut clicked = false;
    // A fixed-height row so the title and the 40 dp button share a centre
    // (`horizontal` would top-align the title in a shorter row).
    let row = egui::vec2(ui.available_width(), 40.0);
    let title_style = if crate::glass::liquid(ui.ctx()) {
        crate::TypeStyle { tracking: -0.2, ..TypeRole::TitleLarge.style().with_weight(600) }
    } else {
        TypeRole::TitleLarge.style()
    };
    ui.allocate_ui_with_layout(row, egui::Layout::left_to_right(egui::Align::Center), |ui| {
        ui.label(title_style.rich(title, s.on_surface));
        if let Some((label, icon)) = action {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                clicked = ui
                    .add(
                        crate::components::Button::new(label)
                            .style(crate::components::Style::Text)
                            .icon(icon)
                            .id_salt(("all", title)),
                    )
                    .clicked();
            });
        }
    });
    ui.add_space(8.0);
    clicked
}

fn paint_side_fade(painter: &egui::Painter, rect: Rect, bg: Color32, left_to_right: bool) {
    let mut mesh = egui::Mesh::default();
    let (l_col, r_col) = if left_to_right {
        (bg, Color32::TRANSPARENT)
    } else {
        (Color32::TRANSPARENT, bg)
    };
    mesh.colored_vertex(rect.left_top(), l_col);
    mesh.colored_vertex(rect.right_top(), r_col);
    mesh.colored_vertex(rect.right_bottom(), r_col);
    mesh.colored_vertex(rect.left_bottom(), l_col);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    painter.add(egui::Shape::mesh(mesh));
}

/// A horizontally scrolling row of cards, with subtle edge fades and hover
/// chevron scroll buttons on desktop when overflowing.
pub fn card_row(ui: &mut Ui, id: &str, add: impl FnOnce(&mut Ui)) {
    let out = crate::horizontal_scroll(ui, id).show(ui, |ui| {
        ui.add_space(4.0);
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = CARD_GAP;
            add(ui);
            ui.add_space(8.0);
        });
        ui.add_space(6.0);
    });
    let ctx = ui.ctx().clone();
    let view = out.inner_rect;
    let max_x = (out.content_size.x - view.width()).max(0.0);
    if crate::is_phone(&ctx) || max_x <= 1.0 || !(view.width() > 64.0) || !(view.height() > 1.0) || !ui.is_rect_visible(view) {
        return;
    }
    let off_x = out.state.offset.x;
    let can_left = off_x > 1.0;
    let can_right = off_x < max_x - 1.0;
    let theme = Theme::get(&ctx);
    let fade_w = 22.0_f32.min(view.width() * 0.15);
    let painter = ui.painter().with_clip_rect(view.intersect(ui.clip_rect()));
    if can_left {
        let r = Rect::from_min_max(view.min, pos2(view.left() + fade_w, view.bottom()));
        paint_side_fade(&painter, r, theme.scheme.surface.gamma_multiply(0.92), true);
    }
    if can_right {
        let r = Rect::from_min_max(pos2(view.right() - fade_w, view.top()), view.max);
        paint_side_fade(&painter, r, theme.scheme.surface.gamma_multiply(0.92), false);
    }

    let d = Size::S.height();
    if view.height() < d {
        return;
    }
    let hovered = !crate::suppress_hover(&ctx) && ui.rect_contains_pointer(view);
    let row_id = ui.id().with(("card-row-arrows", id));
    let show_left = anim::fraction_from_rest(&ctx, row_id.with("l"), 0.0, f32::from(u8::from(hovered && can_left)), theme.motion.fast_effects).clamp(0.0, 1.0);
    let show_right = anim::fraction_from_rest(&ctx, row_id.with("r"), 0.0, f32::from(u8::from(hovered && can_right)), theme.motion.fast_effects).clamp(0.0, 1.0);
    let min_cy = d * 0.5 + 4.0;
    let max_cy = view.height() - d * 0.5 - 4.0;
    let cy = if max_cy >= min_cy {
        view.top() + (view.height() * 0.42).clamp(min_cy, max_cy)
    } else {
        view.center().y
    };
    let step = (view.width() * 0.72).max(CARD_W + CARD_GAP);

    if show_left > 0.01 {
        let btn_rect = Rect::from_center_size(pos2(view.left() + 8.0 + d * 0.5, cy), vec2(d, d));
        let mut bui = ui.new_child(UiBuilder::new().max_rect(btn_rect).id_salt(row_id.with("btn-l")));
        bui.multiply_opacity(show_left);
        if bui.add(IconButton::new(Icon::ChevronLeft).size(Size::S).style(Style::Tonal).id_salt(row_id.with("ib-l"))).clicked() {
            crate::scroll_wheel::impulse_x(&ctx, step);
        }
    }
    if show_right > 0.01 {
        let btn_rect = Rect::from_center_size(pos2(view.right() - 8.0 - d * 0.5, cy), vec2(d, d));
        let mut bui = ui.new_child(UiBuilder::new().max_rect(btn_rect).id_salt(row_id.with("btn-r")));
        bui.multiply_opacity(show_right);
        if bui.add(IconButton::new(Icon::ChevronRight).size(Size::S).style(Style::Tonal).id_salt(row_id.with("ib-r"))).clicked() {
            crate::scroll_wheel::impulse_x(&ctx, -step);
        }
    }
}

/// Characters that look ugly when left dangling immediately before `…` on an
/// elided title (whitespace, opening delimiters, trailing separators/punctuation).
fn is_dangling_elided_tail(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            '(' | '[' | '{' | '«' | '「' | '『' | '【' | '（' | '“' | '‘'
                | ',' | ':' | ';' | '-' | '–' | '—' | '/' | '·' | '•' | '.' | '&' | '+'
        )
}

/// Trims trailing whitespace and dangling opening punctuation/separators from a
/// truncated prefix before appending `…`. Falls back to `prefix.trim_end()` if
/// the entire prefix consisted of punctuation so a non-empty title never turns
/// into a bare ellipsis.
fn clean_elided_prefix(prefix: &str) -> &str {
    let trimmed = prefix.trim_end_matches(is_dangling_elided_tail);
    if trimmed.is_empty() { prefix.trim_end() } else { trimmed }
}

/// Slice of `text` that survived in an elided `galley` before the final `…`.
fn elided_kept_prefix<'a>(text: &'a str, galley: &egui::Galley) -> &'a str {
    let mut kept_chars = 0usize;
    let total_rows = galley.rows.len();
    for (ri, row) in galley.rows.iter().enumerate() {
        let n = row.glyphs.len();
        for (gi, g) in row.glyphs.iter().enumerate() {
            let is_ellipsis = galley.elided && ri + 1 == total_rows && gi + 1 == n && g.chr == '…';
            if !is_ellipsis {
                kept_chars += 1;
            }
        }
        if row.ends_with_newline {
            kept_chars += 1;
        }
    }
    let byte_end = text.char_indices().nth(kept_chars).map_or(text.len(), |(idx, _)| idx);
    &text[..byte_end]
}

/// `text` in `role` and `color`, wrapped to `width` in at most `rows` rows
/// (an ellipsis after the last). When elided, strips dangling spaces and
/// unclosed opening punctuation/separators before `…`.
pub fn wrapped(ui: &Ui, text: &str, role: crate::TypeStyle, color: Color32, width: f32, rows: usize) -> std::sync::Arc<egui::Galley> {
    let layout_job = |s: String| {
        let mut job = egui::text::LayoutJob::single_section(s, role.text_format(color));
        job.wrap = egui::text::TextWrapping {
            max_width: width.max(1.0),
            max_rows: rows,
            break_anywhere: false,
            overflow_character: Some('…'),
        };
        crate::typography::layout(ui.painter(), job)
    };
    let galley = layout_job(text.to_owned());
    if !galley.elided {
        return galley;
    }
    let kept = elided_kept_prefix(text, &galley);
    let cleaned = clean_elided_prefix(kept);
    if cleaned.len() == kept.len() {
        return galley;
    }
    let mut out = String::with_capacity(cleaned.len() + '…'.len_utf8());
    out.push_str(cleaned);
    out.push('…');
    layout_job(out)
}

/// Geometry for playlist reordering. Uniform lists only need their first row.
pub(super) enum RowGeom {
    Measured(Vec<Rect>),
    Uniform { first: Rect, step: f32, count: usize },
}

impl RowGeom {
    fn len(&self) -> usize {
        match self {
            Self::Measured(rows) => rows.len(),
            Self::Uniform { count, .. } => *count,
        }
    }

    fn rect(&self, i: usize) -> Rect {
        match self {
            Self::Measured(rows) => rows[i],
            Self::Uniform { first, step, .. } => first.translate(vec2(0.0, i as f32 * step)),
        }
    }
}

/// Reserve the entire list, drawing just the viewport and any menu owner.
pub fn virtual_rows(
    ui: &mut Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    n: usize,
    row_h: f32,
    draw: impl FnMut(&mut Ui, usize),
) {
    virtual_rows_pinned(ui, id, n, row_h, None, draw);
}

/// Keep the drag handle mounted during edge auto-scroll, even outside the viewport.
pub(super) fn virtual_rows_pinned(
    ui: &mut Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    n: usize,
    row_h: f32,
    pinned: Option<usize>,
    mut draw: impl FnMut(&mut Ui, usize),
) -> RowGeom {
    let gap = ui.spacing().item_spacing.y;
    let step = row_h + gap;
    if n == 0 {
        return RowGeom::Uniform { first: Rect::NOTHING, step, count: 0 };
    }
    let width = ui.available_width();
    let (area, _) = ui.allocate_exact_size(vec2(width, n as f32 * step - gap), Sense::hover());
    let first = Rect::from_min_size(area.min, vec2(width, row_h));
    let geom = RowGeom::Uniform { first, step, count: n };
    let clip = ui.clip_rect();
    let now = span_range(n, area.top(), step, row_h, clip.top(), clip.bottom());
    let base = Id::new(id);
    let shown = Shown::of(ui.ctx(), ui.id().with(base), now);
    let extra = pinned.filter(|&i| i < n && !shown.contains(i));
    for i in extra.into_iter().chain(shown.indices(n)) {
        let mut child = ui.new_child(UiBuilder::new().max_rect(geom.rect(i)).id_salt(base.with(i)));
        draw(&mut child, i);
    }
    geom
}

/// An artist's avatar where only the name and the picture are at hand (a
/// row of Статистика, a tile of the day), never an [`ArtistCard`]: the
/// photo in a circle, or the initials in the role and shape the name
/// picks, as `artist_picture` draws it. A picture that does not load
/// leaves the initials, never a generic person.
pub fn artist_face(ui: &Ui, name: &str, uri: Option<&str>, rect: Rect) {
    let s = Theme::get(ui.ctx()).scheme;
    let (role, shape) = super::shelf::artist_look(name);
    let (fill, on) = role_colors(role, &s);
    let shape = if uri.is_some() { MaterialShape::Circle } else { shape };
    crate::components::paint_shape_avatar(ui, rect, uri, &initials(name), shape, fill, on);
}

/// A centred empty-state block: icon, title, body, optional button.
pub fn empty_state(ui: &mut Ui, icon: Icon, title: &str, body: &str, action: Option<&str>) -> bool {
    let s = Theme::get(ui.ctx()).scheme;
    let mut clicked = false;
    let width = ui.available_width().min(ui.clip_rect().width()).max(120.0);
    ui.add_space(48.0);
    ui.allocate_ui(vec2(width, 0.0), |ui| {
        ui.vertical_centered(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(96.0, 96.0), Sense::hover());
            shape_image(ui, None, "", r, MaterialShape::Cookie9Sided);
            icon.widget(false, s.on_tertiary_container, 40.0)
                .paint_at(ui, Rect::from_center_size(r.center(), vec2(40.0, 40.0)));
            ui.add_space(16.0);
            ui.label(TypeRole::TitleLarge.style().rich(title, s.on_surface));
            // An empty `body`: the title alone, no band under it.
            if !body.is_empty() {
                ui.add_space(4.0);
                ui.label(TypeRole::BodyMedium.style().rich_para(body, s.on_surface_variant));
            }
            if let Some(a) = action {
                ui.add_space(16.0);
                clicked = ui
                    .add(crate::components::Button::new(a).style(crate::components::Style::Filled).id_salt(("empty", title)))
                    .clicked();
            }
        });
    });
    clicked
}

/// Number of grid columns that fit `width` with `card` cards.
pub fn columns(width: f32, card: f32) -> usize {
    crate::fit::Fit::at_least(width, CARD_GAP, card).count
}

/// The side of the big cover in a page's header (an album, a playlist, a
/// mix, an artist, a world): 232 beside a wide page, 160 otherwise.
pub fn header_cover(width: f32) -> f32 {
    if width > 720.0 { 232.0 } else { 160.0 }
}

/// The grid of cards at least `card` wide over `width`: how many stand in a
/// row and how wide each one is (whole points, the row filled).
pub fn grid_fit(width: f32, card: f32) -> (usize, f32) {
    let fit = crate::fit::Fit::at_least(width, CARD_GAP, card);
    (fit.count, fit.size.floor())
}

/// Which items of a long list are laid out this frame: those that meet
/// the viewport and one more on each side (`now`), and those laid out last
/// frame, so one that leaves the view still settles its hover and press as
/// it always did. An open menu also keeps its original viewport mounted.
pub struct Shown {
    now: std::ops::Range<usize>,
    last: std::ops::Range<usize>,
    pinned: std::ops::Range<usize>,
}

impl Shown {
    pub fn of(ctx: &egui::Context, key: Id, now: std::ops::Range<usize>) -> Self {
        let pin_key = key.with("menu-pin");
        let menu = Menu::shown_lately(ctx);
        if now.is_empty() && !menu {
            let idle = ctx.data(|d| {
                d.get_temp::<std::ops::Range<usize>>(key).is_none_or(|r| r.is_empty())
                    && d.get_temp::<std::ops::Range<usize>>(pin_key).is_none()
            });
            if idle {
                return Self { now: 0..0, last: 0..0, pinned: 0..0 };
            }
        }
        let (last, pinned) = ctx.data_mut(|d| {
            let last = d.get_temp::<std::ops::Range<usize>>(key);
            let pinned = if menu {
                d.get_temp::<std::ops::Range<usize>>(pin_key).or_else(|| {
                    let range = last.clone().unwrap_or_else(|| now.clone());
                    d.insert_temp(pin_key, range.clone());
                    Some(range)
                })
            } else {
                d.remove::<std::ops::Range<usize>>(pin_key);
                None
            };
            d.insert_temp(key, now.clone());
            (last.unwrap_or_default(), pinned.unwrap_or_default())
        });
        Self { now, last, pinned }
    }

    /// Merge the three small windows without traversing gaps or allocating.
    pub(super) fn indices(&self, n: usize) -> impl Iterator<Item = usize> {
        let mut ranges = [self.now.clone(), self.last.clone(), self.pinned.clone()];
        ranges.sort_unstable_by_key(|r| r.start);
        let mut end = 0;
        ranges.into_iter().flat_map(move |r| {
            let start = r.start.max(end);
            end = end.max(r.end.min(n));
            start..end
        })
    }

    pub fn contains(&self, i: usize) -> bool {
        self.now.contains(&i) || self.last.contains(&i) || self.pinned.contains(&i)
    }
}

/// The items `0..n` whose spans `start + i * step .. + size` meet `lo..hi`,
/// one more on each side.
pub fn span_range(n: usize, start: f32, step: f32, size: f32, lo: f32, hi: f32) -> std::ops::Range<usize> {
    if n == 0 || step <= 0.0 || hi < lo {
        return 0..0;
    }
    let first = (((lo - start - size) / step).ceil().max(0.0) as usize).min(n);
    let last = ((((hi - start) / step).floor().max(-1.0) + 1.0) as usize).min(n);
    if first >= last {
        return 0..0;
    }
    first.saturating_sub(1)..(last + 1).min(n)
}

/// Lays cards in a wrapping grid; cards get stretched to fill the row.
/// `height` is how tall an item's card is at a width: rows out of sight
/// take that room without being laid out.
pub fn grid<T>(
    ui: &mut Ui,
    items: &[T],
    min_card: f32,
    height: impl Fn(&T, f32) -> f32,
    mut draw: impl FnMut(&mut Ui, &T, f32) -> Option<Route>,
) -> Option<Route> {
    let (cols, card) = grid_fit(ui.available_width(), min_card);
    let gap = ui.spacing().item_spacing.y + CARD_GAP;
    let mut offsets = Vec::with_capacity(items.len().div_ceil(cols) + 1);
    offsets.push(0.0);
    for row in items.chunks(cols) {
        let h = row.iter().map(|it| height(it, card)).fold(0.0, f32::max);
        offsets.push(offsets[offsets.len() - 1] + h + gap);
    }
    let rows = offsets.len() - 1;
    let top = ui.cursor().top();
    let clip = ui.clip_rect();
    let start = offsets[1..].partition_point(|&bottom| top + bottom - gap < clip.top());
    let end = offsets[..rows].partition_point(|&y| top + y <= clip.bottom());
    let now = if start < end {
        start.saturating_sub(1)..(end + 1).min(rows)
    } else {
        0..0
    };
    grid_rows(ui, rows, now, |i| offsets[i], |ui, row| {
        let mut nav = None;
        for it in &items[row * cols..((row + 1) * cols).min(items.len())] {
            nav = draw(ui, it, card).or(nav);
        }
        nav
    })
}

/// Fixed-height media cards need no per-row measurements or temporary vectors.
pub(super) fn media_grid(
    ui: &mut Ui,
    count: usize,
    mut draw: impl FnMut(&mut Ui, usize, f32) -> Option<Route>,
) -> Option<Route> {
    let (cols, card) = grid_fit(ui.available_width(), CARD_W);
    let rows = count.div_ceil(cols);
    let h = MediaCard::height(card);
    let step = h + ui.spacing().item_spacing.y + CARD_GAP;
    let clip = ui.clip_rect();
    let now = span_range(rows, ui.cursor().top(), step, h, clip.top(), clip.bottom());
    grid_rows(ui, rows, now, |i| i as f32 * step, |ui, row| {
        let mut nav = None;
        for i in row * cols..((row + 1) * cols).min(count) {
            nav = draw(ui, i, card).or(nav);
        }
        nav
    })
}

fn grid_rows(
    ui: &mut Ui,
    rows: usize,
    now: std::ops::Range<usize>,
    offset: impl Fn(usize) -> f32,
    mut draw: impl FnMut(&mut Ui, usize) -> Option<Route>,
) -> Option<Route> {
    let key = ui.next_auto_id().with("md3e-grid");
    let shown = Shown::of(ui.ctx(), key, now);
    let mut nav = None;
    let mut next = 0;
    for i in shown.indices(rows).chain(std::iter::once(rows)) {
        if i > next {
            // add_space has no trailing item spacing. Each skipped horizontal
            // consumes one auto id and its full height, spacing and card gap.
            ui.add_space(offset(i) - offset(next));
            ui.skip_ahead_auto_ids(i - next);
        }
        if i < rows {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = CARD_GAP;
                nav = draw(ui, i).or(nav.take());
            });
            ui.add_space(CARD_GAP);
            next = i + 1;
        }
    }
    nav
}

/// [`card_row`] of `n` items `item_w` wide, of which only those in sight
/// (see [`Shown`]) are laid out by `draw`.
pub fn card_row_virtual(ui: &mut Ui, id: &str, n: usize, item_w: f32, mut draw: impl FnMut(&mut Ui, usize)) {
    card_row(ui, id, |ui| {
        let start = ui.cursor().left();
        let clip = ui.clip_rect();
        let now = span_range(n, start, item_w + CARD_GAP, item_w, clip.left(), clip.right());
        let shown = Shown::of(ui.ctx(), ui.id().with(("md3e-row", id)), now);
        let mut skipped = 0usize;
        for i in 0..n {
            if shown.contains(i) {
                if skipped > 0 {
                    let k = skipped as f32;
                    ui.allocate_space(vec2(k * item_w + (k - 1.0) * CARD_GAP, 0.0));
                    skipped = 0;
                }
                draw(ui, i);
            } else {
                skipped += 1;
            }
        }
        if skipped > 0 {
            let k = skipped as f32;
            ui.allocate_space(vec2(k * item_w + (k - 1.0) * CARD_GAP, 0.0));
        }
    });
}

/// "Похоже, это один альбом": editions of one album the runtime found,
/// with a yes and a no (nothing merges on its own). `artist` narrows them
/// to one artist's page.
pub fn edition_offers(ui: &mut Ui, state: &ViewState, artist: Option<&str>, out: &mut Vec<Command>) {
    let s = Theme::get(ui.ctx()).scheme;
    let offers = state.editions.iter().filter(|o| artist.is_none_or(|a| o.artist == a));
    for o in offers {
        crate::components::Card::filled().id_salt(("edition", o.id)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(TypeRole::TitleMedium.style().rich(i18n::pages().ed_title, s.on_surface));
            ui.add_space(4.0);
            let names = std::iter::once(&o.keep).chain(&o.others).map(|t| format!("«{t}»")).collect::<Vec<_>>().join(i18n::pages().ed_and);
            let mut what = i18n::pages::fmt_ed_what(&names, &o.artist);
            if o.same_songs > 0 {
                what.push_str(&i18n::pages::fmt_ed_same(o.same_songs));
            }
            if o.new_songs > 0 {
                what.push_str(&i18n::pages::fmt_ed_new(o.new_songs, &o.keep));
            }
            ui.label(TypeRole::BodyMedium.style().rich_para(what, s.on_surface_variant));
            ui.add_space(8.0);
            ui.allocate_ui_with_layout(
                vec2(ui.available_width(), 40.0),
                egui::Layout::right_to_left(egui::Align::Center),
                |ui| {
                    if ui
                        .add(crate::components::Button::new(i18n::pages().ed_merge).style(Style::Filled).id_salt(("ed-merge", o.id)))
                        .on_hover_text(i18n::pages::fmt_ed_merge_tip(&o.keep))
                        .clicked()
                    {
                        out.push(Command::MergeEditions(o.id));
                    }
                    if ui
                        .add(crate::components::Button::new(i18n::pages().ed_keep).style(Style::Text).id_salt(("ed-keep", o.id)))
                        .on_hover_text(i18n::pages().ed_keep_tip)
                        .clicked()
                    {
                        out.push(Command::KeepEditionsApart(o.id));
                    }
                },
            );
        });
        ui.add_space(12.0);
    }
}

#[cfg(test)]
mod wrap_tests {
    use super::*;

    #[test]
    fn clean_elided_prefix_strips_spaces_and_dangling_punctuation() {
        assert_eq!(
            clean_elided_prefix("Spider-Man: Into the Spider-Verse (Deluxe "),
            "Spider-Man: Into the Spider-Verse (Deluxe"
        );
        assert_eq!(
            clean_elided_prefix("Spider-Man: Into the Spider-Verse ("),
            "Spider-Man: Into the Spider-Verse"
        );
        assert_eq!(clean_elided_prefix("Album - "), "Album");
        assert_eq!(clean_elided_prefix("Track, "), "Track");
        assert_eq!(clean_elided_prefix("Title: ["), "Title");
        assert_eq!(clean_elided_prefix("Song (feat. Artist) [ "), "Song (feat. Artist)");
        assert_eq!(clean_elided_prefix("Deluxe..."), "Deluxe");
        assert_eq!(clean_elided_prefix("Artist · "), "Artist");
        // Pure punctuation falls back to trimmed prefix instead of becoming empty.
        assert_eq!(clean_elided_prefix("--- "), "---");
    }

    #[test]
    fn wrapped_trims_dangling_space_and_open_bracket_before_ellipsis() {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        crate::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);

        let title = "Spider-Man: Into the Spider-Verse (Deluxe Edition / Soundtrack From & Inspired By The Motion Picture)";
        let mut rendered = String::new();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let g = wrapped(ui, title, TypeRole::TitleSmall.style(), Color32::WHITE, 160.0, 2);
            assert!(g.rows.len() <= 2);
            rendered = g
                .rows
                .iter()
                .map(|r| r.glyphs.iter().map(|g| g.chr).collect::<String>())
                .collect::<Vec<_>>()
                .join("\n");
        });
        out.textures_delta.clear();

        assert!(rendered.ends_with('…'), "expected ellipsis: {rendered:?}");
        let before_ellipsis = rendered.trim_end_matches('…');
        assert!(
            !before_ellipsis.ends_with(is_dangling_elided_tail),
            "dangling whitespace/punctuation left before ellipsis: {rendered:?}"
        );
    }

    #[test]
    fn span_range_returns_empty_for_offscreen_sections() {
        // 10 items spanning [1000, 1980], step 100, size 80.
        assert_eq!(span_range(10, 1000.0, 100.0, 80.0, 0.0, 500.0), 0..0);
        assert_eq!(span_range(10, 1000.0, 100.0, 80.0, 1985.0, 2500.0), 0..0);
        assert_eq!(span_range(10, 1000.0, 100.0, 80.0, 2500.0, 3000.0), 0..0);
        assert_eq!(span_range(0, 0.0, 100.0, 80.0, 0.0, 500.0), 0..0);
        // Partially visible first item yields 0..2 (item + 1 lookahead).
        assert_eq!(span_range(10, 1000.0, 100.0, 80.0, 0.0, 1020.0), 0..2);
        // Partially visible last item yields 8..10 (1 lookahead + item).
        assert_eq!(span_range(10, 1000.0, 100.0, 80.0, 1950.0, 2500.0), 8..10);
    }
}
