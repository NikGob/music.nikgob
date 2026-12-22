//! What the phone's pages are made of: what a page asks for, the bar at the
//! top that turns solid with the page's title once the head has scrolled
//! under it, Metrolist's centred head of an album, a playlist or an artist,
//! section titles, cards in two columns, list rows of playlists and
//! artists, and the lists of tracks.

use egui::{Id, Rect, Response, Sense, Stroke, Ui, UiBuilder, pos2, vec2};
use nikgob_core::i18n::{common, mobile};
use nikgob_md3e::components::paint::{self, Radii};
use nikgob_md3e::components::{IconButton, LoadingIndicator, anim};
use nikgob_md3e::screens::phone;
use nikgob_md3e::{Icon, Theme, TypeRole};
use nikgob_shapes::MaterialShape;
use nikgob_view::{Route, TrackRow};

use crate::rows;
use crate::text;

/// What a page asked for this frame.
#[derive(Default)]
pub struct PageOut {
    pub nav: Option<Route>,
    pub back: bool,
    /// The menu of a track shown on a page.
    pub menu: Option<(TrackRow, Route)>,
    /// The search bar at the top was tapped.
    pub search: bool,
    /// External HTTPS URL to open in Android Custom Tabs / desktop browser.
    pub open_url: Option<String>,
    /// Plain text to copy directly to the OS clipboard (e.g. redirect URI, pairing code).
    pub copy_text: Option<String>,
}

impl PageOut {
    pub fn nav(nav: Option<Route>) -> Self {
        Self { nav, ..Self::default() }
    }
}

pub const BAR_H: f32 = 64.0;

/// The search bar at the top of Главная and Библиотека.
pub const SEARCH_H: f32 = 56.0;

/// Width of the two 40 dp circular header shortcut buttons (History + Stats).
pub const HEADER_SHORTCUTS_W: f32 = 88.0;

/// Two compact 40 dp circular icon buttons in the top bar for History and
/// Listening Statistics, aligned flush to `right_x` around `center_y`.
pub fn header_shortcuts(ui: &mut Ui, right_x: f32, center_y: f32, salt: &str) -> Option<Route> {
    const D: f32 = 40.0;
    const GAP: f32 = 8.0;
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let stats_r = Rect::from_min_size(pos2(right_x - D, center_y - D * 0.5), vec2(D, D));
    let hist_r = Rect::from_min_size(pos2(stats_r.left() - GAP - D, center_y - D * 0.5), vec2(D, D));
    let mut nav = None;
    for (rect, icon, route, tag) in [
        (hist_r, Icon::History, Route::History, "history"),
        (stats_r, Icon::Equalizer, Route::Stats, "stats"),
    ] {
        let id = Id::new((salt, tag));
        let hit = Rect::from_center_size(rect.center(), vec2(48.0, 48.0));
        let resp = ui.interact(hit, id, Sense::click());
        let radii = Radii::all(D * 0.5);
        let outline = Stroke::new(1.0, s.outline_variant.gamma_multiply(0.28));
        paint::container(ui.painter(), rect, radii, s.surface_container_high, outline);
        let layer = anim::fraction(
            ui.ctx(),
            id.with("l"),
            if resp.is_pointer_button_down_on() { 0.10 } else { 0.0 },
            theme.motion.fast_effects,
        );
        paint::state_layer(ui.painter(), rect, radii, s.on_surface, layer);
        icon.widget(false, s.on_surface_variant, 22.0)
            .paint_at(ui, Rect::from_center_size(rect.center(), vec2(22.0, 22.0)));
        if resp.clicked() {
            nav = Some(route);
        }
    }
    nav
}

/// Where the search bar of a page `rect` wide goes under the status bar
/// `top` high, leaving room on the right for [`header_shortcuts`].
pub fn search_rect(rect: Rect, top: f32) -> Rect {
    let w = (rect.width() - 32.0 - HEADER_SHORTCUTS_W - 8.0).max(120.0);
    Rect::from_min_size(pos2(rect.left() + 16.0, rect.top() + top + 8.0), vec2(w, SEARCH_H))
}

/// Metrolist's search bar at the top of a page: a tap opens Поиск with the
/// keyboard (the field itself lives there). True when tapped.
pub fn search_bar(ui: &mut Ui, rect: Rect, id: Id) -> bool {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let resp = ui.interact(rect, id, Sense::click());
    let radii = Radii::all(rect.height() * 0.5);
    paint::container(ui.painter(), rect, radii, s.surface_container_high, Stroke::NONE);
    let layer = anim::fraction(ui.ctx(), id.with("l"), if resp.is_pointer_button_down_on() { 0.10 } else { 0.0 }, theme.motion.fast_effects);
    paint::state_layer(ui.painter(), rect, radii, s.on_surface, layer);
    let c = pos2(rect.left() + 28.0, rect.center().y);
    Icon::Search.widget(false, s.on_surface, 24.0).paint_at(ui, Rect::from_center_size(c, vec2(24.0, 24.0)));
    let style = TypeRole::BodyLarge.style();
    text::paint_line(ui, pos2(rect.left() + 56.0, rect.center().y - style.line_height * 0.5), common().search, style, s.on_surface_variant, rect.width() - 72.0);
    resp.clicked()
}

fn hairline(ui: &Ui, left: f32, right: f32, y: f32, opacity: f32) {
    if opacity > 0.01 && right > left {
        let color = Theme::get(ui.ctx()).scheme.outline_variant.gamma_multiply(0.52 * opacity);
        ui.painter().hline(left..=right, y - 0.5, Stroke::new(1.0, color));
    }
}

/// Fade in at the list's clip edge without moving the header or rows.
pub fn scroll_divider(ui: &Ui, list: Rect, scroll_y: f32) {
    let opacity = ((scroll_y - 2.0) / 12.0).clamp(0.0, 1.0);
    hairline(ui, list.left(), list.right(), list.top(), opacity);
}

/// The bar over a page: ← and the page's title, which fades in on the
/// surface container as `solid` goes 0 → 1 (the head scrolled under it).
/// Returns ← tapped.
pub fn top_bar(ui: &mut Ui, rect: Rect, top: f32, title: &str, solid: f32, back: bool) -> bool {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let bar = Rect::from_min_size(rect.min, vec2(rect.width(), top + BAR_H));
    let k = anim::fraction(ui.ctx(), ui.id().with("bar-solid"), solid.clamp(0.0, 1.0), theme.motion.default_effects);
    if k > 0.001 {
        paint::container(ui.painter(), bar, Radii::all(0.0), s.surface_container.gamma_multiply(k), Stroke::NONE);
        hairline(ui, bar.left(), bar.right(), bar.bottom(), k);
    }
    let row = Rect::from_min_size(pos2(bar.left(), bar.top() + top), vec2(bar.width(), BAR_H));
    let mut tapped = false;
    let mut x = row.left() + 16.0;
    if back {
        let b = Rect::from_min_size(pos2(row.left() + 4.0, row.center().y - 24.0), vec2(48.0, 48.0));
        tapped = put(ui, b, IconButton::new(Icon::ArrowBack).id_salt("page-back")).clicked();
        x = b.right() + 4.0;
    }
    if k > 0.01 && !title.is_empty() {
        let style = TypeRole::TitleLarge.style();
        let ink = s.on_surface.gamma_multiply(k);
        let g = text::line(ui, title, style, ink, row.right() - 16.0 - x);
        ui.painter().galley(pos2(x, row.center().y - g.size().y * 0.5), g, ink);
    }
    tapped
}

/// `widget` centred over `rect`, leaving `ui`'s cursor where it was:
/// egui's `put` moves the cursor of a column to under `rect`, so a row that
/// put its switch or its ⋮ pulled the next row up under itself.
pub fn put(ui: &mut Ui, rect: Rect, widget: impl egui::Widget) -> Response {
    ui.new_child(UiBuilder::new().max_rect(rect).layout(egui::Layout::centered_and_justified(egui::Direction::TopDown))).add(widget)
}

/// The waiting indicator in the middle of the page's room.
pub fn loading(ui: &mut Ui) {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 160.0), Sense::hover());
    put(ui, Rect::from_center_size(r.center(), vec2(48.0, 48.0)), LoadingIndicator::new().size(48.0));
}

/// An answer with nothing in it: the search icon over «Ничего не нашлось».
pub fn nothing(ui: &mut Ui) {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 160.0), Sense::hover());
    Icon::Search.widget(false, s.on_surface_variant, 48.0).paint_at(ui, Rect::from_center_size(pos2(r.center().x, r.top() + 56.0), vec2(48.0, 48.0)));
    let g = text::centred(ui, mobile().nothing_found, TypeRole::TitleMedium.style(), s.on_surface_variant, r.width() - 32.0, 1);
    ui.painter().galley(pos2(r.center().x, r.top() + 96.0), g, s.on_surface_variant);
}

/// An error, the only words a page says of itself.
pub fn error(ui: &mut Ui, why: &str) {
    let theme = Theme::get(ui.ctx());
    let w = ui.available_width() - 32.0;
    let g = text::centred(ui, why, TypeRole::BodyMedium.style(), theme.scheme.error, w, 4);
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), g.size().y + 32.0), Sense::hover());
    ui.painter().galley(pos2(r.center().x, r.top() + 16.0), g, theme.scheme.error);
}

/// How a head's picture is cut.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Picture {
    Square,
    Round,
    Liked,
}

/// The side of a collection's cover on a page `width` wide and a screen
/// `height` tall: across the page, but never more than half the screen.
#[cfg(test)]
pub fn cover_side(width: f32, height: f32) -> f32 {
    (width - 32.0).min(height * 0.5).max(96.0)
}

/// The facts line of a collection: «Альбом • 2020 • 12 треков • 45 мин».
#[cfg(test)]
pub fn facts(kicker: Option<&str>, numbers: Option<&str>) -> String {
    [kicker, numbers].into_iter().flatten().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" • ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_facts_join_what_there_is() {
        assert_eq!(facts(Some("Альбом • 2020"), Some("12 треков")), "Альбом • 2020 • 12 треков");
        assert_eq!(facts(None, Some("3 трека")), "3 трека");
        assert_eq!(facts(Some(""), None), "");
    }

    #[test]
    fn a_cover_is_across_the_page_but_never_more_than_half_the_screen() {
        assert_eq!(cover_side(392.0, 852.0), 360.0);
        assert_eq!(cover_side(412.0, 600.0), 300.0);
    }
}

/// A section header: 22 sp bold in `primary`, a 52 dp row, the text at x 16.
pub const SECTION_H: f32 = 52.0;

pub fn section_head(ui: &mut Ui, title: &str) {
    let theme = Theme::get(ui.ctx());
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), SECTION_H), Sense::hover());
    let style = TypeRole::TitleLarge.emphasized();
    text::paint_line(ui, pos2(r.left() + 16.0, r.center().y - style.line_height * 0.5), title, style, theme.scheme.primary, r.width() - 32.0);
}

/// A library grid: 12 dp outer margin, 24 dp between the two thumbs.
pub const GRID_OUTER: f32 = 12.0;
pub const GRID_BETWEEN: f32 = 24.0;
/// Under a caption before the next thumb (the measured pitch is about 242).
const GRID_ROW_GAP: f32 = 20.0;
const GRID_CAPTION: f32 = 6.0;

/// Thumb side of a 2-column grid on a page `page_w` wide: 168 at 384.
pub fn grid_thumb(page_w: f32) -> f32 {
    (page_w - GRID_OUTER * 2.0 - GRID_BETWEEN) / 2.0
}

fn grid_cell_h(thumb: f32) -> f32 {
    thumb + GRID_CAPTION + TypeRole::TitleMedium.style().line_height + TypeRole::BodyLarge.style().line_height
}

/// Cards in two columns; `draw` gets each cell.
#[allow(dead_code)]
pub fn grid2(ui: &mut Ui, id: impl std::hash::Hash + std::fmt::Debug, n: usize, draw: impl FnMut(&mut Ui, usize, Rect)) {
    grid2_prefetch(ui, id, n, |_, _, _| {}, draw);
}

/// Like [`grid2`], additionally prefetching covers for up to 2 rows below
/// (and 1 row above) `clip` so covers decode before scrolling into view.
pub fn grid2_prefetch(
    ui: &mut Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    n: usize,
    mut prefetch_at: impl FnMut(&egui::Context, usize, egui::Vec2),
    mut draw: impl FnMut(&mut Ui, usize, Rect),
) {
    if n == 0 {
        return;
    }
    let width = ui.available_width();
    let w = grid_thumb(width);
    let h = grid_cell_h(w);
    let pitch = h + GRID_ROW_GAP;
    let lines = n.div_ceil(2);
    let total = lines as f32 * h + lines.saturating_sub(1) as f32 * GRID_ROW_GAP;
    let (area, _) = ui.allocate_exact_size(vec2(width, total), Sense::hover());
    let clip = ui.clip_rect();
    let pre_top = clip.top() - pitch;
    let pre_bottom = clip.bottom() + 2.0 * pitch;
    if area.bottom() < pre_top || area.top() > pre_bottom {
        return;
    }
    let first_line = ((pre_top - area.top()) / pitch).floor().max(0.0) as usize;
    let last_line = (((pre_bottom - area.top()) / pitch).ceil().max(0.0) as usize).min(lines);
    let thumb = vec2(w, w);
    let ctx = ui.ctx().clone();
    let base = Id::new(id);
    for i in (first_line * 2).min(n)..(last_line * 2).min(n) {
        let (line, col) = (i / 2, i % 2);
        let r = Rect::from_min_size(
            pos2(area.left() + GRID_OUTER + col as f32 * (w + GRID_BETWEEN), area.top() + line as f32 * pitch),
            vec2(w, h),
        );
        if clip.intersects(r) {
            let mut cui = ui.new_child(UiBuilder::new().max_rect(r).id_salt(base.with(i)));
            draw(&mut cui, i, r);
        } else {
            prefetch_at(&ctx, i, thumb);
        }
    }
}

fn grid3_thumb(page_w: f32) -> f32 {
    const OUTER: f32 = 12.0;
    const BETWEEN: f32 = 14.0;
    ((page_w - OUTER * 2.0 - BETWEEN * 2.0) / 3.0).max(48.0)
}

fn grid3_cell_h(thumb: f32) -> f32 {
    thumb + GRID_CAPTION + TypeRole::TitleSmall.style().line_height + TypeRole::BodySmall.style().line_height
}

/// Compact cards in three columns (used for artists on phone).
#[allow(dead_code)]
pub fn grid3(ui: &mut Ui, id: impl std::hash::Hash + std::fmt::Debug, n: usize, draw: impl FnMut(&mut Ui, usize, Rect)) {
    grid3_prefetch(ui, id, n, |_, _, _| {}, draw);
}

/// Like [`grid3`], additionally prefetching covers for up to 2 rows below
/// (and 1 row above) `clip` so avatars decode before scrolling into view.
pub fn grid3_prefetch(
    ui: &mut Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    n: usize,
    mut prefetch_at: impl FnMut(&egui::Context, usize, egui::Vec2),
    mut draw: impl FnMut(&mut Ui, usize, Rect),
) {
    if n == 0 {
        return;
    }
    const OUTER: f32 = 12.0;
    const BETWEEN: f32 = 14.0;
    const ROW_GAP: f32 = 16.0;
    let width = ui.available_width();
    let w = grid3_thumb(width);
    let h = grid3_cell_h(w);
    let pitch = h + ROW_GAP;
    let lines = n.div_ceil(3);
    let total = lines as f32 * h + lines.saturating_sub(1) as f32 * ROW_GAP;
    let (area, _) = ui.allocate_exact_size(vec2(width, total), Sense::hover());
    let clip = ui.clip_rect();
    let pre_top = clip.top() - pitch;
    let pre_bottom = clip.bottom() + 2.0 * pitch;
    if area.bottom() < pre_top || area.top() > pre_bottom {
        return;
    }
    let first_line = ((pre_top - area.top()) / pitch).floor().max(0.0) as usize;
    let last_line = (((pre_bottom - area.top()) / pitch).ceil().max(0.0) as usize).min(lines);
    let thumb = vec2(w, w);
    let ctx = ui.ctx().clone();
    let base = Id::new(id);
    for i in (first_line * 3).min(n)..(last_line * 3).min(n) {
        let (line, col) = (i / 3, i % 3);
        let r = Rect::from_min_size(
            pos2(area.left() + OUTER + col as f32 * (w + BETWEEN), area.top() + line as f32 * pitch),
            vec2(w, h),
        );
        if clip.intersects(r) {
            let mut cui = ui.new_child(UiBuilder::new().max_rect(r).id_salt(base.with(i)));
            draw(&mut cui, i, r);
        } else {
            prefetch_at(&ctx, i, thumb);
        }
    }
}

/// Prefetches a playlist card's single cover or 2×2 mosaic covers at `size`.
pub(crate) fn prefetch_playlist_thumb(ctx: &egui::Context, p: &nikgob_view::PlaylistCard, size: egui::Vec2) {
    if p.id == nikgob_view::LIKED_PLAYLIST {
        return;
    }
    if p.covers.len() >= 2 {
        let half = size * 0.5;
        for c in p.covers.iter().take(4) {
            nikgob_md3e::covers::prefetch(ctx, &c.uri(), half);
        }
    } else if let Some(c) = &p.cover {
        nikgob_md3e::covers::prefetch(ctx, &c.uri(), size);
    }
}

/// Paints the liked-tracks playlist emblem using the active theme's accent
/// container and ink (matching the desktop «Любимые» card).
pub(crate) fn paint_liked_tile(ui: &Ui, pic: Rect, radius: f32) {
    let s = Theme::get(ui.ctx()).scheme;
    paint::container(ui.painter(), pic, Radii::all(radius), s.primary_container, Stroke::NONE);
    let icon_size = (pic.width() * 0.42).clamp(22.0, 64.0);
    Icon::Favorite
        .widget(true, s.on_primary_container, icon_size)
        .paint_at(ui, Rect::from_center_size(pic.center(), vec2(icon_size, icon_size)));
}

/// Paints a playlist thumbnail: theme-accented heart for «Любимые», a 2×2
/// mosaic when multiple live covers are supplied, or the single/baked cover.
pub(crate) fn paint_playlist_thumb(ui: &Ui, pic: Rect, p: &nikgob_view::PlaylistCard, radius: f32) {
    if p.id == nikgob_view::LIKED_PLAYLIST {
        paint_liked_tile(ui, pic, radius);
    } else if p.covers.len() >= 2 {
        let uris: Vec<String> = p.covers.iter().map(nikgob_view::Cover::uri).collect();
        phone::paint_mosaic(ui, pic, &uris, radius);
    } else {
        let uri = p.cover.as_ref().map(nikgob_view::Cover::uri);
        phone::paint_cover(ui, pic, uri.as_deref(), radius);
    }
}

fn grid_frame(ui: &Ui, pic: Rect, radii: Radii, resp: &Response, theme: &Theme) {
    let s = theme.scheme;
    let stroke = Stroke::new(1.0, s.outline_variant.gamma_multiply(0.28));
    paint::container(ui.painter(), pic, radii, egui::Color32::TRANSPARENT, stroke);
    let pressed = resp.is_pointer_button_down_on() && nikgob_md3e::drag_axis(ui.ctx()) == nikgob_md3e::DragAxis::Undecided;
    let layer = anim::fraction(ui.ctx(), resp.id.with("l"), if pressed { 0.10 } else { 0.0 }, theme.motion.fast_effects);
    paint::state_layer(ui.painter(), pic, radii, s.on_surface, layer);
}

/// A playlist grid card supporting «Любимые», baked collages, and live mosaics.
pub fn playlist_grid_card(ui: &mut Ui, rect: Rect, id: Id, p: &nikgob_view::PlaylistCard, sub: &str) -> Response {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let resp = ui.interact(rect, id, Sense::click());
    let side = rect.width();
    let pic = Rect::from_min_size(rect.min, vec2(side, side));
    let compact = side < 130.0;
    let corner = if p.id == nikgob_view::LIKED_PLAYLIST { 12.0 } else { rows::THUMB_R };
    let radii = Radii::all(corner);
    paint_playlist_thumb(ui, pic, p, corner);
    grid_frame(ui, pic, radii, &resp, &theme);
    let ts = if compact { TypeRole::TitleSmall.emphasized() } else { TypeRole::TitleMedium.emphasized() };
    let ss = if compact { TypeRole::BodySmall.style() } else { TypeRole::BodyLarge.style() };
    let y = pic.bottom() + GRID_CAPTION;
    for (k, (line, style, color)) in [(p.display_name(), ts, s.on_surface), (sub, ss, s.on_surface_variant)].into_iter().enumerate() {
        if line.is_empty() {
            continue;
        }
        let g = text::line(ui, line, style, color, side);
        ui.painter().galley(pos2(rect.left(), y + if k == 0 { 0.0 } else { ts.line_height }), g, color);
    }
    resp
}

/// A playlist list row supporting «Любимые», baked collages, and live mosaics.
pub fn playlist_media_row(ui: &mut Ui, id: Id, p: &nikgob_view::PlaylistCard, sub: &str) -> Response {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), rows::ROW_H), Sense::hover());
    let resp = ui.interact(r, id, Sense::click());
    let layer = anim::fraction(ui.ctx(), id.with("l"), if resp.is_pointer_button_down_on() { 0.10 } else { 0.0 }, theme.motion.fast_effects);
    paint::state_layer(ui.painter(), r, Radii::all(0.0), s.on_surface, layer);
    let pic = rows::thumb_rect(r);
    paint_playlist_thumb(ui, pic, p, rows::THUMB_R);
    let x = r.left() + rows::TITLE_X;
    let w = (r.right() - 16.0 - x).max(16.0);
    let ts = TypeRole::TitleMedium.style();
    let ss = TypeRole::BodySmall.style();
    let y = r.center().y - (ts.line_height + if sub.is_empty() { 0.0 } else { ss.line_height }) * 0.5;
    text::paint_line(ui, pos2(x, y), p.display_name(), ts, s.on_surface, w);
    if !sub.is_empty() {
        text::paint_line(ui, pos2(x, y + ts.line_height), sub, ss, s.on_surface_variant, w);
    }
    resp
}

/// A grid card: rounded square (a circle for an artist, heart emblem for «Любимые»).
pub fn grid_card(ui: &mut Ui, rect: Rect, id: Id, uri: Option<&str>, title: &str, sub: &str, picture: Picture) -> Response {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let resp = ui.interact(rect, id, Sense::click());
    let side = rect.width();
    let pic = Rect::from_min_size(rect.min, vec2(side, side));
    let round = picture == Picture::Round;
    let compact = side < 130.0;
    let corner = if picture == Picture::Liked { 12.0 } else { rows::THUMB_R };
    let radii = if round { Radii::all(side * 0.5) } else { Radii::all(corner) };
    match picture {
        Picture::Square => phone::paint_cover(ui, pic, uri, corner),
        Picture::Liked => paint_liked_tile(ui, pic, corner),
        Picture::Round => phone::paint_shape_avatar(ui, pic, uri, &text::initials(title), MaterialShape::Circle, s.secondary_container, s.on_secondary_container),
    }
    grid_frame(ui, pic, radii, &resp, &theme);
    let ts = if compact { TypeRole::TitleSmall.emphasized() } else { TypeRole::TitleMedium.emphasized() };
    let ss = if compact { TypeRole::BodySmall.style() } else { TypeRole::BodyLarge.style() };
    let y = pic.bottom() + GRID_CAPTION;
    for (k, (line, style, color)) in [(title, ts, s.on_surface), (sub, ss, s.on_surface_variant)].into_iter().enumerate() {
        if line.is_empty() {
            continue;
        }
        let g = text::line(ui, line, style, color, side);
        let x = if round { rect.center().x - g.size().x * 0.5 } else { rect.left() };
        ui.painter().galley(pos2(x, y + if k == 0 { 0.0 } else { ts.line_height }), g, color);
    }
    resp
}

/// A list row with a square/round/liked thumb.
pub fn media_row(ui: &mut Ui, id: Id, uri: Option<&str>, title: &str, sub: &str, picture: Picture) -> Response {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), rows::ROW_H), Sense::hover());
    let resp = ui.interact(r, id, Sense::click());
    let layer = anim::fraction(ui.ctx(), id.with("l"), if resp.is_pointer_button_down_on() { 0.10 } else { 0.0 }, theme.motion.fast_effects);
    paint::state_layer(ui.painter(), r, Radii::all(0.0), s.on_surface, layer);
    let pic = rows::thumb_rect(r);
    match picture {
        Picture::Square => phone::paint_cover(ui, pic, uri, rows::THUMB_R),
        Picture::Liked => paint_liked_tile(ui, pic, rows::THUMB_R),
        Picture::Round => phone::paint_shape_avatar(ui, pic, uri, &text::initials(title), MaterialShape::Circle, s.secondary_container, s.on_secondary_container),
    }
    let x = r.left() + rows::TITLE_X;
    let w = (r.right() - 16.0 - x).max(16.0);
    let ts = TypeRole::TitleMedium.style();
    let ss = TypeRole::BodySmall.style();
    let y = r.center().y - (ts.line_height + if sub.is_empty() { 0.0 } else { ss.line_height }) * 0.5;
    text::paint_line(ui, pos2(x, y), title, ts, s.on_surface, w);
    if !sub.is_empty() {
        text::paint_line(ui, pos2(x, y + ts.line_height), sub, ss, s.on_surface_variant, w);
    }
    resp
}

#[cfg(test)]
mod grid_tests {
    use super::*;

    #[test]
    fn a_library_thumb_is_168_on_a_384_page() {
        assert_eq!(grid_thumb(384.0), 168.0);
        assert_eq!(grid_thumb(360.0), 156.0);
        assert_eq!(grid_thumb(392.0), 172.0);
        assert_eq!(grid_thumb(412.0), 182.0);
        assert_eq!(grid_cell_h(168.0), 168.0 + 6.0 + TypeRole::TitleMedium.style().line_height + TypeRole::BodyLarge.style().line_height);
        assert_eq!(SECTION_H, 52.0);
    }
}
