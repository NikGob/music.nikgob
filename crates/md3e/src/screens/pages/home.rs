//! Главная: the card at the top («Миры», [`worlds`]), the
//! greeting with «Только скачанное», the shortcuts, «В ротации»
//! («Моя волна», «Любимые», playlists and mixes), «Слушать
//! снова», «Подборки дня», «Из твоей библиотеки», «Новое для тебя» and
//! «Новые релизы» — on one [`Grid`]: a wider window shows more cards in a
//! row, not larger ones ([`CARD_MAX`]). Every row under a header
//! (the mixes, the songs in columns of two, the tiles of the day, the
//! albums) with more than fit goes on sideways ([`row`]): Shift + the
//! wheel or a sideways wheel, a drag, the arrows at its ends under the
//! pointer; the plain wheel always scrolls the page.
//!
//! One rule for clicks: what the app put together (a mix, a tile of
//! the day, a song row) plays; a real thing (an album, a playlist, an
//! artist, a shortcut) opens; ▶ under the pointer always plays; ⋮ and a
//! right click open the same menu.

use egui::{Id, Rect, Sense, Ui, UiBuilder, pos2, vec2};
use nikgob_core::i18n;
use nikgob_view::{
    ArtistCard, Command, HomeRow, HomeShelf, HomeShelfKind, HomeView, LaneCard, MixCard, MixId, PlaylistCard,
    ReleaseCard, Route, ShelfAlbum, Shortcut, Status, StreamAlbumCard, StreamPage, StreamTrackRow, TileKind, TrackRow,
    ViewState,
};

use super::{PageState, cards, widgets, worlds};
use crate::screens::stage::{Part, Stage};

mod empty;
mod refresh;
mod row;
use crate::{
    Icon, Theme, TypeRole,
    components::{
        Button, FilterChip, IconButton, Size, Style, anim,
        paint::{self, Radii},
    },
    fit::Fit,
};

pub(super) fn greeting(hour: u8) -> &'static str {
    let t = i18n::home_recs();
    match hour {
        5..=11 => t.good_morning,
        12..=16 => t.good_afternoon,
        17..=22 => t.good_evening,
        _ => t.good_night,
    }
}

/// «Добрый вечер, Ник», or the greeting alone without a name.
pub(super) fn greeting_line(hour: u8, name: &str) -> String {
    let name = nikgob_view::user_name(name);
    if name.is_empty() { greeting(hour).to_owned() } else { format!("{}, {name}", greeting(hour)) }
}

/// Главная asks for the name: the first start, no name yet.
pub(super) fn asks_name(p: &nikgob_view::Prefs) -> bool {
    p.name_prompt && p.user_name.trim().is_empty()
}

/// The widest the page gets; wider windows centre it. The cards keep their
/// size on a wide page ([`CARD_MAX`]): it runs as wide as the search bar
/// over it on any usual screen.
pub const MAX_W: f32 = 2560.0;
/// The space between columns.
pub const GUTTER: f32 = 16.0;
/// Sections apart.
pub const SECTION_GAP: f32 = 32.0;
/// A section's header row and the space under it.
pub const HEADER_H: f32 = 40.0;
pub const HEADER_GAP: f32 = 8.0;
/// A shortcut, the rows of songs.
pub const SHORTCUT_H: f32 = 72.0;
pub const ROW_H: f32 = 72.0;
/// «Слушать снова» and «Новое для тебя» stand in columns of this many
/// songs; the columns that do not fit go on sideways.
pub const SONG_LINES: usize = 2;
/// Songs per column on a phone (`< COMPACT_BELOW`): Metrolist quick-picks style.
pub const COMPACT_SONG_LINES: usize = 3;
/// Horizontal gap between wide compact cards (song columns, tiles of the day).
pub const COMPACT_WIDE_GAP: f32 = 12.0;
/// A tile of the day.
pub const OF_DAY_H: f32 = 112.0;
/// The shortcuts and the song rows go four to a row from this width.
pub const FOUR_FROM: f32 = 1488.0;
/// Below this width the rows go two to a row and the tiles of the day two.
pub const NARROW_BELOW: f32 = 1000.0;
/// Below this width (the page of a window under M3's expanded class: 840
/// less the rail, 96, and the margins, 2 × 24) a row has three mix or
/// album cards, as wide as they come out.
pub const CARDS_CAPPED_FROM: f32 = 696.0;
/// From [`CARDS_CAPPED_FROM`] a mix or an album card is at most this wide:
/// a wider page shows more of them.
pub const CARD_MAX: f32 = 200.0;
/// From [`FOUR_FROM`] a column of songs is at most this wide: a wider page
/// shows more columns.
pub const ROW_MAX: f32 = 440.0;
/// A tile of the day is at most this wide in a full row…
pub const OF_DAY_MAX: f32 = 440.0;
/// …and at most this wide when a few tiles share a row.
pub const OF_DAY_STRETCH: f32 = 560.0;
/// The shortcuts go at most this many to a row (the runtime makes eight:
/// two rows of four).
pub const SHORTCUTS_PER_LINE: usize = 4;
/// Below this width (a phone's column) the shortcuts stand as Metrolist's
/// quick picks: [`SHORTCUT_COMPACT_H`] high, [`COMPACT_GAP`] apart, a line
/// each for the name and what it is.
pub const COMPACT_BELOW: f32 = 480.0;
pub const SHORTCUT_COMPACT_H: f32 = 56.0;
pub const COMPACT_GAP: f32 = 8.0;
/// Between the phone's mix cards.
pub const COMPACT_MIX_GAP: f32 = 8.0;
/// A mix card on a [`COMPACT_MIX_PAGE`]-wide phone page: about 2.2 in view,
/// the next one peeking.
pub const COMPACT_MIX_W: f32 = 160.0;
/// The page [`COMPACT_MIX_W`] is measured on (the phone's 392 preset).
pub const COMPACT_MIX_PAGE: f32 = 392.0;

/// How many shortcuts the page shows: six in rows of three, eight in rows
/// of four on a wide window (one constant to change).
pub const fn shortcuts_shown(per_row: usize) -> usize {
    if per_row >= 4 { 8 } else { 6 }
}

/// A click on a song of «Слушать снова» starts a radio from it (true) or
/// plays the shelf in order from it (recommended: the radio).
pub const LISTEN_AGAIN_RADIO: bool = true;

/// The page's column: where it is and how many of each kind of item stand
/// in a row of it, [`GUTTER`] apart (each row its own count, the same
/// left edge).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Grid {
    pub left: f32,
    pub width: f32,
}

impl Grid {
    pub fn new(left: f32, available: f32) -> Self {
        let width = available.min(MAX_W);
        let left = left + ((available - width) / 2.0).max(0.0);
        Self { left, width }
    }

    /// Song columns in a row: two on a narrow page, three, four from
    /// [`FOUR_FROM`], and more columns of at most [`ROW_MAX`] wider still.
    pub fn rows_per_line(&self) -> usize {
        if self.width >= FOUR_FROM {
            Fit::at_most(self.width, GUTTER, ROW_MAX, 4).count
        } else if self.width < NARROW_BELOW {
            2
        } else {
            3
        }
    }

    /// Shortcuts in a row: as the songs, at most [`SHORTCUTS_PER_LINE`].
    pub fn shortcuts_per_line(&self) -> usize {
        self.rows_per_line().min(SHORTCUTS_PER_LINE)
    }

    /// Mixes and albums in a row: three on a narrow page, else as many as
    /// keep each at most [`CARD_MAX`] wide.
    pub fn cards_per_line(&self) -> usize {
        if self.width < CARDS_CAPPED_FROM { 3 } else { Fit::at_most(self.width, GUTTER, CARD_MAX, 3).count }
    }

    /// Tiles of the day in a row: two on a narrow page, four, and more of at
    /// most [`OF_DAY_MAX`] wider still.
    pub fn of_day_per_line(&self) -> usize {
        if self.width < NARROW_BELOW { 2 } else { Fit::at_most(self.width, GUTTER, OF_DAY_MAX, 4).count }
    }

    /// The fewest tiles of the day a row is split into, so that a few that
    /// share it are at most [`OF_DAY_STRETCH`] wide (a narrow page: one).
    pub fn of_day_least(&self) -> usize {
        if self.width < NARROW_BELOW { 1 } else { Fit::at_most(self.width, GUTTER, OF_DAY_STRETCH, 1).count }
    }

    /// The width of an item of `per_line` sharing the row.
    pub fn tile(&self, per_line: usize) -> f32 {
        Fit::even(self.width, GUTTER, per_line).size
    }

    /// The rect of item `i` of `per_line` on a row of `h` at `top`, `gap`
    /// between rows.
    pub fn cell(&self, i: usize, per_line: usize, top: f32, h: f32, gap: f32) -> Rect {
        let per_line = per_line.max(1);
        let w = self.tile(per_line);
        let (row, k) = (i / per_line, i % per_line);
        Rect::from_min_size(pos2(self.left + k as f32 * (w + GUTTER), top + row as f32 * (h + gap)), vec2(w, h))
    }
}

/// The place of shortcut `i` of `per_line` on a narrow page
/// ([`COMPACT_BELOW`]): [`COMPACT_GAP`] apart both ways, the row as wide as
/// the column.
pub fn compact_cell(grid: Grid, i: usize, per_line: usize, top: f32) -> Rect {
    let per_line = per_line.max(1);
    let w = (grid.width - COMPACT_GAP * (per_line - 1) as f32) / per_line as f32;
    let (row, k) = (i / per_line, i % per_line);
    let pitch = SHORTCUT_COMPACT_H + COMPACT_GAP;
    Rect::from_min_size(pos2(grid.left + k as f32 * (w + COMPACT_GAP), top + row as f32 * pitch), vec2(w, SHORTCUT_COMPACT_H))
}
/// A mix card's width on a phone page `page_w` wide (edge to edge). 160 at
/// 392, so with a 16 dp inset and [`COMPACT_MIX_GAP`] about 2.2 cards show.
pub fn compact_mix_w(page_w: f32) -> f32 {
    (COMPACT_MIX_W * page_w / COMPACT_MIX_PAGE).max(1.0)
}

/// How many of those cards a page `page_w` wide shows, the first inset
/// `margin`, [`COMPACT_MIX_GAP`] between them.
#[cfg(test)]
pub fn compact_mix_shown(page_w: f32, card_w: f32, margin: f32) -> f32 {
    let step = card_w + COMPACT_MIX_GAP;
    if step <= 0.0 { 0.0 } else { (page_w - margin) / step }
}

/// Left of mix card `i`, the row pulled `offset` toward the later cards,
/// the first starting at `origin` (the page's margin) when `offset` is 0.
#[cfg(test)]
pub fn compact_mix_left(origin: f32, i: usize, card_w: f32, offset: f32) -> f32 {
    origin + i as f32 * (card_w + COMPACT_MIX_GAP) - offset
}

/// Width of a wide card (a song column or a tile of the day) on a phone:
/// fills the page grid width cleanly so neighboring columns don't poke awkwardly
/// into the screen edge while resting.
pub fn compact_wide_w(grid_w: f32, _n: usize) -> f32 {
    grid_w.max(1.0)
}

/// Axis-locked touch/drag state for compact phone horizontal shelves so
/// vertical page scrolling never hijacks a horizontal shelf.
#[derive(Clone, Copy, Debug, Default)]
struct CompactPull {
    origin: egui::Pos2,
    started: f64,
    sideways: Option<bool>,
}

#[derive(Clone, Copy)]
struct RowSpring {
    from: f32,
    velocity: f32,
    target: f32,
    start: f64,
    spring: crate::Spring,
}

impl RowSpring {
    fn at(value: f32, now: f64, spring: crate::Spring) -> Self {
        Self { from: value, velocity: 0.0, target: value, start: now, spring }
    }

    fn solved(self, now: f64) -> (f32, f32) {
        let (dx, v) = self.spring.solve(self.from - self.target, self.velocity, (now - self.start) as f32);
        (self.target + dx, v)
    }

    fn hold(&mut self, value: f32, now: f64) {
        *self = Self::at(value, now, self.spring);
    }

    fn release(&mut self, from: f32, velocity: f32, target: f32, spring: crate::Spring, now: f64) {
        *self = Self { from, velocity, target, start: now, spring };
    }
}

/// Edge-to-edge horizontal scrolling shelf for phone widths (`< COMPACT_BELOW`).
/// Cards start at `grid.left`, scroll cleanly through the page margins, and
/// only capture horizontal drags (vertical drags pass straight to the page).
/// Returns true when the row is near its end and should ask for more items.
#[allow(clippy::too_many_arguments)]
fn compact_row(
    ui: &mut Ui,
    grid: Grid,
    top: f32,
    name: &str,
    card_w: f32,
    card_h: f32,
    gap: f32,
    n: usize,
    fling_cards: usize,
    live: bool,
    mut draw: impl FnMut(&mut Ui, usize, Rect),
) -> bool {
    let pitch = card_w + gap;
    let max = row::Scroll::max(n, pitch, gap, grid.width);
    let ctx = ui.ctx().clone();
    let edges = ctx.data(|d| d.get_temp::<Rect>(Id::new("phone-home-edges")));
    let x = edges.map(|e| e.x_range()).unwrap_or(ui.clip_rect().x_range());
    let clip = Rect::from_x_y_ranges(x.clone(), ui.clip_rect().y_range());
    let view = Rect::from_x_y_ranges(x.clone(), top..=top + card_h);
    let visible_y = top + card_h > clip.top() && top < clip.bottom();
    let id = Id::new(("home-compact-phone", name));
    let pull_id = id.with("pull");
    let mut scroll: row::Scroll = if live { ctx.data(|d| d.get_temp(id)).unwrap_or_default() } else { row::Scroll::default() };
    let mut pull: Option<CompactPull> = if live { ctx.data(|d| d.get_temp(pull_id)).unwrap_or(None) } else { None };
    let repitched = live && scroll.repitch(pitch, max);
    scroll.clamp(max);
    let now = anim::now(&ctx);
    let spring = Theme::get(&ctx).motion.default_spatial.without_bounce();
    let motion_id = id.with("motion");
    let mut motion = ctx.data(|d| d.get_temp::<RowSpring>(motion_id))
        .unwrap_or_else(|| RowSpring::at(scroll.offset, now, spring));
    let (seen, speed) = motion.solved(now);
    let mut by_hand = None;
    let mut suppress_clicks = false;
    let (pressed, down, origin, at, latest) = ctx.input(|i| (
        i.pointer.primary_pressed(),
        i.pointer.primary_down(),
        i.pointer.press_origin(),
        i.pointer.interact_pos(),
        i.pointer.latest_pos(),
    ));
    let cur = at.or(latest);
    let occluded = origin.is_some_and(|p| crate::is_pointer_occluded(&ctx, p))
        || at.is_some_and(|p| crate::is_pointer_occluded(&ctx, p));
    let hovered = live && visible_y && !occluded && ui.rect_contains_pointer(view.intersect(clip));
    if live && max > 0.0 {
        if hovered {
            let (turn, shift) = ctx.input_mut(|i| {
                let turn = row::Turn::of(&i.events);
                let shift = i.modifiers.shift;
                i.smooth_scroll_delta.x = 0.0;
                if shift {
                    i.smooth_scroll_delta.y = 0.0;
                }
                (turn, shift)
            });
            crate::scroll_wheel::claim_x(&ctx);
            if shift {
                crate::scroll_wheel::claim_y(&ctx);
            }
            if turn.cards != 0.0 {
                scroll.end_turn();
                scroll.step(turn.cards as i64, pitch, max);
            }
            if turn.parts != 0.0 && scroll.parts(turn.parts, turn.smallest, pitch, max, now, seen) {
                by_hand = Some(scroll.offset);
            }
            if turn.points != 0.0 {
                if !scroll.loose() {
                    scroll.take_from(seen, max);
                }
                scroll.end_turn();
                scroll.glide(turn.points, max, now);
                by_hand = Some(scroll.offset);
            }
        }
        let locked = crate::drag_axis(&ctx);
        let drag_blocked = crate::is_scroll_blocked(&ctx)
            || crate::is_control_drag(&ctx)
            || occluded
            || (!crate::is_phone(&ctx) && ctx.dragged_id().is_some());
        if pressed && hovered && !drag_blocked && let Some(p) = origin.or(cur) {
            pull = Some(CompactPull { origin: p, started: now, sideways: None });
        }
        if let Some(mut st) = pull {
            if !drag_blocked && st.sideways.is_none() && let Some(p) = cur {
                let d = p - st.origin;
                let axis = if locked == crate::DragAxis::Undecided { crate::drag_direction(d, row::DRAG_FROM) } else { locked };
                match axis {
                    crate::DragAxis::Vertical => st.sideways = Some(false),
                    crate::DragAxis::Horizontal => {
                        st.sideways = Some(true);
                        scroll.take_from(seen, max);
                        // Interpolate when the finger crossed slop, even if the
                        // first movement and the lift arrived in the same frame.
                        let fraction = row::DRAG_FROM / d.x.abs().max(row::DRAG_FROM);
                        let engage = st.origin.x + d.x * fraction;
                        scroll.begin_touch_drag(engage, st.started + (now - st.started) * f64::from(fraction));
                    }
                    crate::DragAxis::Undecided => {}
                }
            }
            if st.sideways == Some(true) {
                suppress_clicks = true;
                if drag_blocked {
                    scroll.release(pitch, max, 0, now);
                } else {
                    let visual = cur.map_or(seen, |p| scroll.drag_rubber(p.x, max, now));
                    if down {
                        by_hand = Some(visual);
                    } else {
                        let v = scroll.release_touch(visual, pitch, max, fling_cards, fling_cards <= 3, now);
                        motion.release(visual, v, scroll.offset, spring, now);
                    }
                }
                if down && !drag_blocked {
                    crate::set_drag_axis(&ctx, crate::DragAxis::Horizontal);
                } else if !down || (!crate::is_phone(&ctx) && !crate::is_control_drag(&ctx)) {
                    crate::reset_drag_axis(&ctx);
                }
            }
            pull = (down && !drag_blocked).then_some(st);
        }
        if by_hand.is_none() && scroll.loose() && !scroll.settle(now, pitch, max) {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(0.05));
        }
    } else {
        if scroll.dragging() {
            scroll.release(pitch, max, 0, now);
        }
        pull = None;
    }
    let shown = if !live {
        0.0
    } else {
        if let Some(visual) = by_hand {
            motion.hold(visual, now);
        } else if repitched || max <= 0.0 {
            motion.hold(scroll.offset, now);
        } else if motion.target != scroll.offset {
            motion.release(seen, speed, scroll.offset, spring, now);
        }
        let (x, v) = motion.solved(now);
        if (x - motion.target).abs() < 0.01 && v.abs() < 0.05 {
            motion.hold(motion.target, now);
            motion.target
        } else {
            ctx.request_repaint();
            x
        }
    };
    if live && !repitched {
        crate::report_scroll_delta(&ctx, shown - seen);
    }
    let shown = row::on_pixel(shown, ctx.pixels_per_point());
    if suppress_clicks {
        crate::set_card_click_suppressed(&ctx);
    }
    if visible_y {
        let mut child = ui.new_child(UiBuilder::new().max_rect(clip).id_salt(("home-compact-phone-ui", name)));
        child.set_clip_rect(clip);
        for i in 0..n {
            let cell = Rect::from_min_size(pos2(grid.left + i as f32 * pitch - shown, top), vec2(card_w, card_h));
            if cell.right() <= clip.left()
                || cell.left() >= clip.right()
                || cell.bottom() <= clip.top()
                || cell.top() >= clip.bottom()
            {
                continue;
            }
            draw(&mut child, i, cell);
        }
    }
    if live {
        ctx.data_mut(|d| {
            d.insert_temp(id, scroll);
            d.insert_temp(pull_id, pull);
            d.insert_temp(motion_id, motion);
        });
    }
    live && scroll.wants_more(n, max, grid.width)
}

#[cfg(test)]
#[test]
fn compact_song_swipe_hands_off_lift_velocity_without_clicking_or_scrolling_the_page() {
    use crate::touch_test::{button, context, frame};
    use egui::Event::PointerMoved;

    let ctx = context();
    // Deliberately let egui classify a short swipe as a click.
    ctx.options_mut(|o| o.input_options.max_click_dist = 80.0);
    let grid = Grid::new(16.0, 360.0);
    let id = Id::new(("home-compact-phone", "touch")).with("motion");
    let step = |events| frame(&ctx, events, |ui| {
        let mut clicked = false;
        let so = crate::vertical_scroll(ui, "page", false, true).show(ui, |ui| {
            let top = ui.cursor().top() + 120.0;
            compact_row(ui, grid, top, "touch", grid.width, 72.0, GUTTER, 4, 3, true, |ui, i, cell| {
                let result = cards::song_row(ui, cell, "Song", "Artist", None, false, None, i);
                clicked |= result.clicked;
            });
            ui.add_space(2400.0);
        });
        assert_eq!(so.state.offset.y, 0.0);
        let motion = ctx.data(|d| d.get_temp::<RowSpring>(id)).unwrap();
        (motion, clicked, motion.solved(anim::now(&ctx)).0)
    });
    step(vec![]);
    step(vec![]);
    let start = pos2(220.0, 160.0);
    step(button(start, true));
    assert!(step(button(start, false)).1);
    step(vec![]);
    step(button(start, true));
    let (motion, clicked, x) = step(button(start - vec2(36.0, 15.0), false));
    assert!(!clicked);
    assert!((x - 28.0).abs() < 0.01);
    assert!(motion.velocity > 1000.0);
    assert_eq!(motion.target, grid.width + GUTTER);
    assert!(step(vec![]).2 > x);
    step(button(start, true));
    step(vec![PointerMoved(start - vec2(35.0, 26.0))]);
    assert!(!step(button(start - vec2(45.0, 30.0), false)).1);
}

/// The rows a list of `n` items takes, `per_line` to a row.
fn lines(n: usize, per_line: usize) -> usize {
    n.div_ceil(per_line.max(1))
}

/// `n` songs in columns of [`SONG_LINES`]: the columns and the lines the
/// tallest of them has.
#[cfg(test)]
pub fn song_columns(n: usize) -> (usize, usize) {
    (n.div_ceil(SONG_LINES), n.min(SONG_LINES))
}

/// The place of song `k` of a column in the column's `cell`.
fn song_cell(cell: Rect, k: usize) -> Rect {
    Rect::from_min_size(pos2(cell.left(), cell.top() + k as f32 * ROW_H), vec2(cell.width(), ROW_H))
}

/// The sections of the page, top to bottom.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Section {
    Shortcuts,
    Mixes,
    ListenAgain,
    OfDay,
    FromLibrary,
    New,
    Releases,
}

// The settings name the sections from `nikgob_view::HomeSection`; these
// are for the tests.
#[cfg_attr(not(test), allow(dead_code))]
impl Section {
    /// Every section, in the page's own order.
    pub const ALL: [Self; 7] = [
        Self::Shortcuts,
        Self::Mixes,
        Self::ListenAgain,
        Self::OfDay,
        Self::FromLibrary,
        Self::New,
        Self::Releases,
    ];

    /// Its name in «Разделы главной».
    pub fn title(self) -> &'static str {
        let t = i18n::view();
        match self {
            Self::Shortcuts => t.home_shortcuts,
            Self::Mixes => t.home_mixes,
            Self::ListenAgain => t.home_listen_again,
            Self::OfDay => t.home_of_day,
            Self::FromLibrary => t.home_from_library,
            Self::New => t.home_new,
            Self::Releases => t.home_releases,
        }
    }
}

/// The page's section for a line of «Разделы главной» (the same ones, in
/// the same order).
pub fn section_of(key: nikgob_view::HomeSection) -> Section {
    use nikgob_view::HomeSection as H;
    match key {
        H::Shortcuts => Section::Shortcuts,
        // The day's mixes stand in «Миксы для тебя» now.
        H::Daily | H::Mixes => Section::Mixes,
        H::ListenAgain => Section::ListenAgain,
        H::OfDay => Section::OfDay,
        H::FromLibrary => Section::FromLibrary,
        H::New => Section::New,
        H::Releases => Section::Releases,
    }
}

/// The order and the sections turned on, as «Разделы главной» sets them;
/// empty: all of them in the page's own order.
pub fn order_of(prefs: &nikgob_view::Prefs) -> Vec<(Section, bool)> {
    if prefs.home_sections.is_empty() {
        return Vec::new();
    }
    prefs.home_order().into_iter().map(|s| (section_of(s.key), s.on)).collect()
}

/// `shown` in `order`: the sections it names, turned on, in its order;
/// those it does not name (a section new since it was set) after them, in
/// the page's own order. An empty `order` changes nothing.
pub fn arrange(shown: Vec<Section>, order: &[(Section, bool)]) -> Vec<Section> {
    if order.is_empty() {
        return shown;
    }
    let mut out: Vec<Section> = Vec::with_capacity(shown.len());
    for (s, on) in order {
        if *on && shown.contains(s) && !out.contains(s) {
            out.push(*s);
        }
    }
    out.extend(shown.iter().filter(|s| !order.iter().any(|(o, _)| o == *s)));
    out
}

/// «Любимые» for «Миксы для тебя»: the playlist of the liked songs, while
/// anything is liked.
pub fn liked_playlist(state: &ViewState) -> Option<&PlaylistCard> {
    state.library.playlists.iter().find(|p| p.id == nikgob_view::LIKED_PLAYLIST && p.track_count > 0)
}

/// What the page shows of `h`: «Только скачанное» (`local_only`) takes the
/// new music away, sections and all (the chip in the header brings it back).
/// `liked`: there is «Любимые» to stand among the mixes.
pub fn sections(h: &HomeView, liked: bool, local_only: bool) -> Vec<Section> {
    let mut out = Vec::new();
    if !h.shortcuts.is_empty() {
        out.push(Section::Shortcuts);
    }
    if liked || !h.top_playlists.is_empty() || !h.lanes.is_empty() {
        out.push(Section::Mixes);
    }
    if !h.listen_again.is_empty() || !h.listen_again_playlists.is_empty() {
        out.push(Section::ListenAgain);
    }
    if !h.tiles.is_empty() || h.daylist.is_some() {
        out.push(Section::OfDay);
    }
    if !h.from_library.is_empty() {
        out.push(Section::FromLibrary);
    }
    if !local_only && !h.discover.is_empty() {
        out.push(Section::New);
    }
    if !local_only && !h.new_releases.is_empty() {
        out.push(Section::Releases);
    }
    out
}

/// The section's entrance, once per run: `n` from the top, 30 ms after the
/// one above (up to four), rising 24 on the default spatial spring and
/// fading in; reduced motion: a fade only.
fn entrance(ui: &Ui, n: usize) -> (f32, f32) {
    let ctx = ui.ctx();
    let now = anim::now(ctx);
    let t0 = ctx.data_mut(|d| *d.get_temp_mut_or_insert_with(Id::new("home-v2-enter"), || now));
    let t = (now - t0) as f32 - 0.03 * n.min(4) as f32;
    if t >= 1.0 {
        return (0.0, 1.0);
    }
    ctx.request_repaint();
    if t <= 0.0 {
        return (24.0, 0.0);
    }
    let theme = Theme::get(ctx);
    let alpha = (1.0 - theme.motion.default_effects.solve(1.0, 0.0, t).0).clamp(0.0, 1.0);
    let rise = if theme.reduced_motion { 0.0 } else { 24.0 * theme.motion.default_spatial.solve(1.0, 0.0, t).0 };
    (rise, alpha)
}

/// Draws `add` over `rect` as entrance `n` (moved and faded; input keeps
/// its place).
pub fn entering<R>(ui: &mut Ui, rect: Rect, n: usize, salt: impl std::hash::Hash + std::fmt::Debug, add: impl FnOnce(&mut Ui) -> R) -> R {
    let (dy, alpha) = entrance(ui, n);
    let mut child = ui.new_child(UiBuilder::new().max_rect(rect).id_salt(("home-v2-section", salt)));
    if alpha < 1.0 {
        child.set_opacity(alpha);
    }
    cards::moved(&mut child, vec2(0.0, dy), add)
}

pub fn show(ui: &mut Ui, state: &ViewState, pages: &mut PageState, out: &mut Vec<Command>) -> Option<Route> {
    show_on(ui, state, pages, &Stage::REAL, out)
}

/// [`show`] for the page or the settings' stage, which notes where each
/// section is and opens no sheet of its own.
pub fn show_on(ui: &mut Ui, state: &ViewState, pages: &mut PageState, stage: &Stage, out: &mut Vec<Command>) -> Option<Route> {
    let h = &state.home;
    let mut nav = None;
    ui.spacing_mut().item_spacing.y = 0.0;
    let grid = Grid::new(ui.cursor().left(), ui.available_width());
    let local_only = state.prefs.mixes_downloaded_only;

    let phone = crate::is_phone(ui.ctx());
    if h.loading {
        super::brand::loading(ui);
        return None;
    }
    if !phone {
        ui.add_space(8.0);
    }
    // No music at all, as the library counts it: the ways in under one
    // line. With «Только скачанное» on the page keeps its header, so the
    // chip that emptied it can be turned off again.
    if h.library_empty && !local_only {
        ask_name(ui, grid, state, pages, out, false);
        empty::show(ui, grid, state, pages, true, out);
        return None;
    }

    // The card at the top, skipped entirely when disabled.
    let mut n = 0;
    if state.prefs.home_card_shown() || worlds::shown(ui.ctx()) {
        if let Some(r) = worlds::show(ui, grid, state, n, pages, out) {
            nav = Some(r);
        }
        if worlds::shown(ui.ctx()) {
            n += 1;
        }
    }

    // The greeting and «Только скачанное».
    let header_h = if phone { 44.0 } else { HEADER_H };
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), header_h), Sense::hover());
    let row = Rect::from_min_size(pos2(grid.left, row.top()), vec2(grid.width, header_h));
    entering(ui, row, n, "greeting", |ui| header(ui, row, state, out));
    n += 1;
    ask_name(ui, grid, state, pages, out, true);

    let available = sections(h, liked_playlist(state).is_some(), local_only);
    // Nothing to show of what there is (nothing downloaded under «Только
    // скачанное», too little music for the rows yet): the ways in under
    // the header, without the line (its chip stays to turn it off).
    if available.is_empty() && stage.live {
        empty::show(ui, grid, state, pages, false, out);
        return nav;
    }
    let order = order_of(&state.prefs);
    let drawn: Vec<(Section, f32)> = if stage.live {
        arrange(available.clone(), &order).into_iter().map(|s| (s, 1.0)).collect()
    } else {
        fading_sections(ui, stage, &available, &order)
    };
    if stage.live {
        hold_home_covers(ui.ctx(), state, grid);
    }
    for (k, (section, opacity)) in drawn.iter().enumerate() {
        ui.add_space(if k == 0 { if phone { 12.0 } else { 16.0 } } else { SECTION_GAP });
        let i = n + k;
        let top = ui.cursor().top();
        let r = ui.scope(|ui| {
            if *opacity < 0.999 {
                ui.multiply_opacity(*opacity);
            }
            match section {
                Section::Shortcuts => shortcuts(ui, grid, i, stage.live, state, out),
                Section::Mixes => mixes(ui, grid, i, stage.live, state, pages, out),
                Section::ListenAgain => listen_again(ui, grid, i, stage.live, state, pages, out),
                Section::OfDay => of_day(ui, grid, i, stage.live, state, out),
                Section::FromLibrary => from_library(ui, grid, i, stage.live, state, out),
                Section::New => new_music(ui, grid, i, stage.live, state, pages, out),
                Section::Releases => releases(ui, grid, i, stage.live, state, out),
            }
        }).inner;
        let bottom = ui.min_rect().bottom().max(top);
        stage.part(ui.ctx(), Part::Home(*section), Rect::from_x_y_ranges(grid.left..=grid.left + grid.width, top..=bottom));
        nav = r.or(nav);
    }
    if stage.live {
        for (idx, shelf) in h.feed.iter().enumerate() {
            ui.add_space(SECTION_GAP);
            let r = feed_shelf(ui, grid, n + drawn.len() + idx, stage.live, shelf, state, pages, out);
            nav = r.or(nav);
        }
        // Infinite scroll trigger: pre-fetch the next local batch well before
        // the user reaches the bottom so new shelves appear seamlessly.
        let near_bottom = ui.cursor().top() <= ui.clip_rect().bottom() + 900.0;
        let ask_id = Id::new(("home-feed-ask-len", local_only, i18n::locale()));
        if h.feed_has_more && !h.feed_loading && near_bottom {
            if ui.ctx().data(|d| d.get_temp::<usize>(ask_id)) != Some(h.feed.len()) {
                ui.ctx().data_mut(|d| d.insert_temp(ask_id, h.feed.len()));
                out.push(Command::HomeMoreFeed);
            }
        } else if !h.feed_has_more || !near_bottom {
            ui.ctx().data_mut(|d| d.remove::<usize>(ask_id));
        }
        // Only show a spinner if a batch takes noticeably long (>200 ms), so
        // fast local-first SQLite loads never flash a misleading loading icon.
        let load_since_id = Id::new("home-feed-loading-since");
        if h.feed_loading {
            let now = anim::now(ui.ctx());
            let since = ui.ctx().data_mut(|d| *d.get_temp_mut_or_insert_with(load_since_id, || now));
            if now - since > 0.2 {
                ui.add_space(24.0);
                ui.vertical_centered(|ui| ui.add(crate::components::LoadingIndicator::new()));
                ui.add_space(16.0);
            } else {
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(60));
            }
        } else {
            ui.ctx().data_mut(|d| d.remove::<f64>(load_since_id));
        }
        blend_sheet(ui.ctx(), state, out);
    }
    nav
}

/// On the stage, a section that was just turned on or off fades instead of
/// popping. The real page keeps the instant cut.
fn fading_sections(ui: &Ui, stage: &Stage, available: &[Section], order: &[(Section, bool)]) -> Vec<(Section, f32)> {
    if order.is_empty() {
        return available.iter().copied().map(|s| (s, 1.0)).collect();
    }
    let ctx = ui.ctx();
    let motion = Theme::get(ctx).motion.fast_spatial.without_bounce();
    let mut out = Vec::new();
    let mut seen = Vec::new();
    for (s, on) in order {
        if !available.contains(s) {
            continue;
        }
        seen.push(*s);
        let k = anim::fraction(ctx, stage.id("home-sec").with(*s), if *on { 1.0 } else { 0.0 }, motion);
        if k > 0.02 {
            out.push((*s, k));
        }
    }
    for s in available {
        if !seen.contains(s) {
            out.push((*s, 1.0));
        }
    }
    out
}

/// The header of the page: «Доброй ночи, Ник» and at the right «Только
/// скачанное»; a long name ends in «…» before the chip. On a column too
/// narrow for both (a phone's) the chip is its icon alone, a toggle.
fn header(ui: &mut Ui, row: Rect, state: &ViewState, out: &mut Vec<Command>) {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let on = state.prefs.mixes_downloaded_only;
    let greeting = greeting_line(state.home.greeting_hour, &state.prefs.user_name);
    let label = i18n::home_recs().only_downloaded;

    if crate::is_phone(ui.ctx()) {
        // Compact mobile-native header: TitleLarge emphasized greeting on the
        // left and a sleek tonal pill/circle downloaded-only toggle on the right.
        let pill_h = 34.0;
        let show_text = on && row.width() >= 340.0;
        // Room the icon and the paddings take: 12 + 18 + 6 at the left and
        // 12 at the right.
        let pill_text_w = |pill_w: f32| (pill_w - 36.0 - 12.0).max(24.0);
        let label_w = show_text
            .then(|| crate::typography::layout(ui.painter(), TypeRole::LabelMedium.emphasized().job(label, s.on_secondary_container)).size().x)
            .unwrap_or(0.0);
        let pill_w = if show_text { (12.0 + 18.0 + 6.0 + label_w + 12.0).min(row.width() * 0.48) } else { pill_h };
        let pill = Rect::from_min_size(pos2(row.right() - pill_w, row.center().y - pill_h * 0.5), vec2(pill_w, pill_h));
        // A wide label is cut with «…» inside the pill rather than painted
        // on and clipped by its edge.
        let label_g = show_text.then(|| {
            let mut job = TypeRole::LabelMedium.emphasized().job(label, s.on_secondary_container);
            job.wrap = egui::text::TextWrapping::truncate_at_width(pill_text_w(pill_w));
            crate::typography::layout(ui.painter(), job)
        });
        let hit = Rect::from_center_size(pill.center(), vec2(pill_w.max(48.0), 48.0));
        let id = Id::new("home-downloaded-only");
        let resp = ui.interact(hit, id, Sense::click());
        let bg = if on { s.secondary_container } else { s.surface_container_high };
        let fg = if on { s.on_secondary_container } else { s.on_surface_variant };
        let radii = Radii::all(pill_h * 0.5);
        paint::container(ui.painter(), pill, radii, bg, egui::Stroke::NONE);
        let press_k = anim::fraction(ui.ctx(), id.with("l"), if resp.is_pointer_button_down_on() { 0.10 } else { 0.0 }, theme.motion.fast_effects);
        paint::state_layer(ui.painter(), pill, radii, fg, press_k);
        if let Some(g) = label_g {
            let ic = Rect::from_center_size(pos2(pill.left() + 12.0 + 9.0, pill.center().y), vec2(18.0, 18.0));
            Icon::DownloadDone.widget(true, fg, 18.0).paint_at(ui, ic);
            let tx = ic.right() + 6.0;
            ui.painter().with_clip_rect(pill).galley(pos2(tx, pill.center().y - g.size().y * 0.5), g, fg);
        } else {
            Icon::DownloadDone.widget(on, fg, 20.0).paint_at(ui, Rect::from_center_size(pill.center(), vec2(20.0, 20.0)));
        }
        let mut job = TypeRole::TitleLarge.emphasized().job(greeting, s.on_surface);
        job.wrap = egui::text::TextWrapping::truncate_at_width((pill.left() - row.left() - 12.0).max(48.0));
        let g = crate::typography::layout(ui.painter(), job);
        ui.painter().galley(pos2(row.left(), row.center().y - g.size().y * 0.5), g, s.on_surface);
        if resp.clicked() {
            out.push(downloaded_only(!on));
        }
        return;
    }

    let text_w = |t: &str, role: TypeRole| crate::typography::layout(ui.painter(), role.style().job(t, s.on_surface)).size().x;
    let folded = chip_folds(row.width(), text_w(greeting.as_str(), TypeRole::HeadlineMedium), text_w(label, TypeRole::LabelLarge));
    let mut right = ui.new_child(
        UiBuilder::new()
            .max_rect(row)
            .layout(egui::Layout::right_to_left(egui::Align::Center))
            .id_salt("home-header-right"),
    );
    right.spacing_mut().item_spacing.x = 8.0;
    let chip = if folded {
        right.add(IconButton::new(Icon::DownloadDone).style(Style::Outlined).selected(on).id_salt("home-downloaded-only"))
    } else {
        right.add(FilterChip::new(label, on).icon(Icon::DownloadDone).id_salt("home-downloaded-only"))
    };
    let downloaded_clicked = chip.clicked();
    let mut job = TypeRole::HeadlineMedium.style().job(greeting, s.on_surface);
    job.wrap = egui::text::TextWrapping::truncate_at_width((chip.rect.left() - row.left() - 16.0).max(48.0));
    let g = crate::typography::layout(ui.painter(), job);
    ui.painter().galley(pos2(row.left(), row.center().y - g.size().y / 2.0), g, s.on_surface);
    if downloaded_clicked {
        out.push(downloaded_only(!on));
    }
}

/// «Только скачанное» as a chip (its icon, 8 + 18 + 8, and 16 after its
/// words) takes this much more than its words.
const CHIP_EXTRA: f32 = 50.0;

/// The header's chip is its icon alone when the greeting `greeting_w`
/// wide and the chip with its words `label_w` wide do not fit `row_w`
/// side by side, 16 apart.
pub fn chip_folds(row_w: f32, greeting_w: f32, label_w: f32) -> bool {
    greeting_w + 16.0 + label_w + CHIP_EXTRA > row_w
}

/// Keep the pause button visible between tracks. Audio effects still require `Playing`.
pub(super) fn status_active(status: Status) -> bool {
    matches!(status, Status::Playing | Status::Buffering)
}

/// Whether the queue plays «Моя волна» started from `preset` (`None`: the
/// plain one), and whether it plays now.
pub(super) fn wave_playing(state: &ViewState, preset: Option<nikgob_view::MixKey>) -> (bool, bool) {
    let ours = state.queue.radio.as_ref().and_then(|r| r.wave.as_ref()).is_some_and(|w| w.preset == preset);
    (ours, ours && status_active(state.player.status))
}

/// The name card's height: 16 above, the question (24), 4 + 12 under it,
/// the field's row (56), 16 below — the old 164 less the line that
/// explained where the name goes.
const NAME_PROMPT_H: f32 = 140.0;
/// The field is at least this wide beside the buttons; a narrower card
/// (a phone's) puts the buttons on a row of their own under it, this much
/// more of the card.
const NAME_FIELD_MIN: f32 = 160.0;
const NAME_BUTTONS_H: f32 = 48.0;

/// The buttons go under the field: the card's room `inner_w` less the
/// buttons' `buttons_w` leaves the field less than [`NAME_FIELD_MIN`].
pub fn name_buttons_below(inner_w: f32, buttons_w: f32) -> bool {
    inner_w - buttons_w < NAME_FIELD_MIN
}

/// The first start's question under the greeting: how to call the user,
/// «Готово» or «Пропустить» (asked no more either way).
fn name_prompt(ui: &mut Ui, grid: Grid, pages: &mut PageState, out: &mut Vec<Command>) {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let w = grid.width.min(560.0);
    let (t, words) = (i18n::home_recs(), i18n::common());
    let buttons = Button::new(words.skip).natural_width(ui) + Button::new(words.done).natural_width(ui) + 16.0;
    let below = name_buttons_below(w - 40.0, buttons);
    let h = NAME_PROMPT_H + if below { NAME_BUTTONS_H } else { 0.0 };
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::hover());
    let card = Rect::from_min_size(pos2(grid.left, rect.top()), vec2(w, h));
    let (radius, fill, stroke) = if let Some(ct) = crate::glass::surface::card(&theme, 0, false) {
        (ct.radius, ct.fill, ct.stroke)
    } else {
        (crate::tokens::shape::LARGE, s.surface_container_high, egui::Stroke::NONE)
    };
    crate::components::paint::container(
        ui.painter(),
        card,
        crate::components::Radii::all(radius),
        fill,
        stroke,
    );
    let mut c = ui.new_child(UiBuilder::new().max_rect(card.shrink2(vec2(20.0, 16.0))).id_salt("home-name-prompt"));
    c.spacing_mut().item_spacing.y = 4.0;
    c.label(TypeRole::TitleMedium.style().rich(t.name_question, s.on_surface));
    c.add_space(12.0);
    if below {
        let field = crate::components::TextField::new(&mut pages.name_draft, t.name_field)
            .width(c.available_width())
            .id_salt("home-name-field")
            .show(&mut c);
        let name = nikgob_view::user_name(&pages.name_draft);
        c.add_space(8.0);
        let (skip, done) = c
            .with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let done = ui.add(Button::new(words.done).style(Style::Filled).enabled(!name.is_empty()).id_salt("home-name-done")).clicked();
                let skip = ui.add(Button::new(words.skip).style(Style::Text).id_salt("home-name-skip")).clicked();
                (skip, done)
            })
            .inner;
        name_answer(pages, name, skip, done || field.submitted, out);
        return;
    }
    c.allocate_ui_with_layout(
        vec2(c.available_width(), crate::components::textfield::HEIGHT),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let field = crate::components::TextField::new(&mut pages.name_draft, t.name_field)
                .width((ui.available_width() - buttons).max(120.0))
                .id_salt("home-name-field")
                .show(ui);
            let name = nikgob_view::user_name(&pages.name_draft);
            let skip = ui.add(Button::new(words.skip).style(Style::Text).id_salt("home-name-skip")).clicked();
            let done = ui.add(Button::new(words.done).style(Style::Filled).enabled(!name.is_empty()).id_salt("home-name-done")).clicked();
            name_answer(pages, name, skip, done || field.submitted, out);
        },
    );
}

/// What the name card was answered: «Пропустить» (`skip`) asks no more,
/// «Готово» or Enter (`done`) keeps `name` when there is one.
fn name_answer(pages: &mut PageState, name: String, skip: bool, done: bool, out: &mut Vec<Command>) {
    if skip {
        out.push(Command::SetPref(nikgob_view::PrefPatch::NamePrompt(false)));
    }
    if done && !name.is_empty() {
        out.push(Command::SetPref(nikgob_view::PrefPatch::UserName(name)));
        pages.name_synced = false;
    }
}
/// The phone's shell is drawing: the name is a dialog over the app, not
/// one this page opens on top of that.
fn phone_shell(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(Id::new("md3e-phone-shell"))).unwrap_or(false)
}

/// The phone sets this at the start of a frame ([`crate::screens::phone`]).
pub(crate) fn mark_phone(ctx: &egui::Context) {
    ctx.data_mut(|d| d.insert_temp(Id::new("md3e-phone-shell"), true));
}

/// The name, when it is still wanted: the card on a wide column, nothing
/// here on a narrow one (the phone asks over the app; a narrow window asks
/// with the same dialog). `spaced`: 8 under the greeting, as the card had.
fn ask_name(ui: &mut Ui, grid: Grid, state: &ViewState, pages: &mut PageState, out: &mut Vec<Command>, spaced: bool) {
    if !asks_name(&state.prefs) {
        return;
    }
    if grid.width < COMPACT_BELOW {
        if !phone_shell(ui.ctx()) {
            name_dialog(ui.ctx(), &state.prefs, pages, out);
        }
        return;
    }
    if spaced {
        ui.add_space(8.0);
    }
    name_prompt(ui, grid, pages, out);
}

/// «Как к тебе обращаться?» over the app: the field, «Пропустить»,
/// «Готово», the same commands as the card ([`name_answer`]). Esc and the
/// scrim ask no more, as «Пропустить» does (the dialog has no other close).
pub(crate) fn name_dialog(ctx: &egui::Context, prefs: &nikgob_view::Prefs, pages: &mut PageState, out: &mut Vec<Command>) {
    if !asks_name(prefs) {
        return;
    }
    let mut open = true;
    let (t, words) = (i18n::home_recs(), i18n::common());
    let answered = crate::components::TextInputDialog::new("home-name-dialog", t.name_question, t.name_field)
        .buttons(words.done, words.skip)
        .show(ctx, &mut open, &mut pages.name_draft);
    match answered {
        Some(crate::components::dialog::TextInputResult::Confirmed) => {
            name_answer(pages, nikgob_view::user_name(&pages.name_draft), false, true, out);
        }
        Some(crate::components::dialog::TextInputResult::Cancelled) => name_answer(pages, String::new(), true, false, out),
        None => {}
    }
}

/// «Только скачанное» switched to `on`.
fn downloaded_only(on: bool) -> Command {
    Command::SetPref(nikgob_view::PrefPatch::MixesDownloadedOnly(on))
}

fn section_title_style(ctx: &egui::Context) -> crate::TypeStyle {
    if crate::glass::liquid(ctx) {
        crate::TypeStyle { tracking: -0.2, ..TypeRole::TitleLarge.style().with_weight(600) }
    } else {
        TypeRole::TitleLarge.style()
    }
}

/// A section header over the grid: the title at the left and, optionally,
/// a text button whose text ends on the right edge (by its label, not its
/// container). True when the button was clicked.
fn section_header(ui: &mut Ui, grid: Grid, rect: Rect, title: &str, action: Option<(&str, Option<Icon>)>) -> bool {
    let s = Theme::get(ui.ctx()).scheme;
    let row = Rect::from_min_size(pos2(grid.left, rect.top()), vec2(grid.width, HEADER_H));
    let g = crate::typography::layout(ui.painter(), section_title_style(ui.ctx()).job(title, s.on_surface));
    ui.painter().galley(pos2(row.left(), row.center().y - g.size().y / 2.0), g, s.on_surface);
    let Some((text, icon)) = action else { return false };
    let mut b = Button::new(text).style(Style::Text).id_salt(("home-header", title));
    if let Some(i) = icon {
        b = b.icon(i);
    }
    let w = b.natural_width(ui);
    // The label ends on the column's edge: the button's padding hangs out.
    let pad = Size::S.side_padding();
    let at = Rect::from_min_size(pos2(row.right() + pad - w, row.center().y - 20.0), vec2(w, 40.0));
    ui.put(at, b).clicked()
}

// ---- Shortcuts.

fn shortcuts(ui: &mut Ui, grid: Grid, n: usize, live: bool, state: &ViewState, out: &mut Vec<Command>) -> Option<Route> {
    let per = grid.shortcuts_per_line();
    let count = state.home.shortcuts.len().min(shortcuts_shown(per));
    let items = &state.home.shortcuts[..count];
    let compact = grid.width < COMPACT_BELOW;
    let h = if compact {
        lines(count, per) as f32 * (SHORTCUT_COMPACT_H + COMPACT_GAP) - COMPACT_GAP
    } else {
        lines(count, per) as f32 * (SHORTCUT_H + 8.0) - 8.0
    };
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::hover());
    let mut nav = None;
    // Every shortcut the page has, not only the ones that fit: a page
    // that narrows and widens again shows the same cards, not new ones.
    let all = &state.home.shortcuts;
    let keys = all.iter().map(shortcut_key).collect();
    let changes = refresh::track(ui.ctx(), Id::new("home-shortcuts"), live, keys, || all.to_vec());
    entering(ui, rect, n, "shortcuts", |ui| {
        for (i, sc) in items.iter().enumerate() {
            let cell = if compact { compact_cell(grid, i, per, rect.top()) } else { grid.cell(i, per, rect.top(), SHORTCUT_H, 8.0) };
            changes.card(ui, i, cell, i, |ui, old| match old {
                Some(old) => {
                    let _ = cards::shortcut(ui, cell, old, state, i, &mut Vec::new());
                }
                None => nav = cards::shortcut(ui, cell, sc, state, i, out).or(nav.take()),
            });
        }
    });
    nav
}

/// The pictures a shortcut draws (as [`cards::shortcut`] picks them).
pub(super) fn shortcut_pictures(sc: &Shortcut) -> Vec<String> {
    match sc {
        Shortcut::Release(a) => a.cover.iter().map(|c| c.uri()).collect(),
        Shortcut::Playlist(_, covers) if covers.len() >= 4 => covers.iter().take(4).map(|c| c.uri()).collect(),
        Shortcut::Playlist(p, covers) => p.cover.as_ref().or(covers.first()).map(|c| c.uri()).into_iter().collect(),
        Shortcut::Artist(a) => a.image.iter().map(|c| c.uri()).collect(),
    }
}

/// Holds the small covers at the top of Главная in the LRU cache so returning
/// from another tab or scrolling back never flashes unloaded covers.
fn hold_home_covers(ctx: &egui::Context, state: &ViewState, grid: Grid) {
    let per = grid.shortcuts_per_line();
    let key = Id::new("home-held-covers-rev");
    let sig = (state.revision, per);
    if ctx.data(|d| d.get_temp::<(u64, usize)>(key)) == Some(sig) {
        return;
    }
    ctx.data_mut(|d| d.insert_temp(key, sig));
    let h = &state.home;
    let mut uris: Vec<String> = Vec::new();
    let count = h.shortcuts.len().min(shortcuts_shown(per));
    for sc in &h.shortcuts[..count] {
        uris.extend(shortcut_pictures(sc));
    }
    for p in h.top_playlists.iter().take(6).chain(h.listen_again_playlists.iter().take(grid.rows_per_line())) {
        if let Some(c) = &p.cover {
            uris.push(c.uri());
        }
        for c in p.covers.iter().take(4) {
            uris.push(c.uri());
        }
    }
    for l in h.lanes.iter().take(6) {
        if let Some(c) = l.covers.first() {
            uris.push(c.uri());
        }
    }
    for t in h.listen_again.iter().take(8) {
        if let Some(c) = &t.cover {
            uris.push(c.uri());
        }
    }
    for t in h.daylist.iter().chain(&h.tiles).take(4) {
        if let Some(c) = t.covers.first() {
            uris.push(c.uri());
        }
    }
    for a in h.from_library.iter().take(6) {
        if let Some(c) = &a.card.cover {
            uris.push(c.uri());
        }
    }
    crate::covers::hold(ctx, uris.iter().map(String::as_str));
}

/// What a shortcut shows ([`refresh`]): its name and the pictures it
/// draws, not what else its cover carries (its colour seed, its ambient
/// picture), which a page built again may have found meanwhile.
pub(super) fn shortcut_key(sc: &Shortcut) -> u64 {
    let uri = |c: &Option<nikgob_view::Cover>| c.as_ref().map(|c| c.uri());
    match sc {
        Shortcut::Release(a) => refresh::key(("release", a.id, &a.title, &a.artist, uri(&a.cover))),
        Shortcut::Playlist(p, covers) => {
            refresh::key(("playlist", p.id, &p.name, uri(&p.cover), covers.iter().map(|c| c.uri()).collect::<Vec<_>>()))
        }
        Shortcut::Artist(a) => refresh::key(("artist", a.id, &a.name, uri(&a.image))),
    }
}

// ---- «Миксы для тебя».

/// The lane playing now: its queue was started from it and plays.
pub(super) fn lane_playing(state: &ViewState, l: &LaneCard) -> bool {
    status_active(state.player.status) && l.matches_origin(&state.player.origin)
}

/// The queue plays from «Любимые» (its page is the queue's), as a mix's
/// card says of its own ([`lane_playing`]).
fn liked_playing(state: &ViewState, p: &PlaylistCard) -> bool {
    status_active(state.player.status)
        && (state.player.context_page == Some(Route::Playlist(p.id))
            || matches!(state.player.origin, nikgob_view::QueueOrigin::Liked))
}

fn user_playlist_status(state: &ViewState, p: &PlaylistCard) -> Status {
    let ours = match &state.player.context_page {
        Some(route) => *route == Route::Playlist(p.id),
        None => matches!(&state.player.origin, nikgob_view::QueueOrigin::Playlist(name) if name == &p.name),
    };
    if ours { state.player.status } else { Status::Stopped }
}

/// Where the playing song is, in seconds (the heart of «Любимые» beats
/// with it).
fn song_s(state: &ViewState) -> f32 {
    state.player.position_now().as_secs_f32()
}

/// A mix card's height on `grid`: its cover and the lines under it.
/// A narrow column uses the phone's large cards ([`compact_mix_w`]).
fn mix_section_h(ui: &Ui, grid: Grid) -> f32 {
    if grid.width < COMPACT_BELOW { compact_mix_w(phone_page_w(ui, grid)) + cards::MIX_TEXT_H } else { mix_card_h(grid) }
}

fn mix_card_h(grid: Grid) -> f32 {
    grid.tile(grid.cards_per_line()) + cards::MIX_TEXT_H
}

/// The phone's page width, when its shell stored the edges; otherwise the
/// column (a narrow window is its own page).
fn phone_page_w(ui: &Ui, grid: Grid) -> f32 {
    ui.ctx().data(|d| d.get_temp::<Rect>(Id::new("phone-home-edges"))).map(|e| e.width()).filter(|w| *w > 1.0).unwrap_or(grid.width)
}

/// The row `name` of «Моя волна» (first), «Любимые» (`liked`), frequently
/// played user playlists (`top_playlists`), and the mixes (`lanes`) under the
/// section's header in `rect`: as many as fit, the rest sideways.
#[allow(clippy::too_many_arguments)]
fn mix_row(
    ui: &mut Ui,
    grid: Grid,
    rect: Rect,
    name: &str,
    liked: Option<&PlaylistCard>,
    top_playlists: &[PlaylistCard],
    lanes: &[&LaneCard],
    live: bool,
    state: &ViewState,
    pages: &mut PageState,
    out: &mut Vec<Command>,
) -> Option<Route> {
    let h = &state.home;
    let per = grid.cards_per_line();
    let with_new = state.prefs.mixes_with_new && !state.prefs.mixes_downloaded_only;
    let mut nav = None;
    // «Моя волна», then «Любимые» (if present), then frequently played user playlists, then the mixes.
    let liked_n = usize::from(liked.is_some());
    let pl_start = 1 + liked_n;
    let first = pl_start + top_playlists.len();
    let keys = std::iter::once(refresh::key("wave"))
        .chain(liked.iter().map(|p| refresh::key(("liked", p.id, &p.name))))
        .chain(top_playlists.iter().map(|p| refresh::key(("top-pl", p.id, &p.name, p.track_count))))
        .chain(lanes.iter().map(|l| lane_key(l)))
        .collect();
    let changes = refresh::track(ui.ctx(), Id::new(("home-row", name)), live, keys, || {
        std::iter::once(MixItem::Wave)
            .chain(liked.iter().map(|p| MixItem::Liked((*p).clone())))
            .chain(top_playlists.iter().cloned().map(MixItem::Playlist))
            .chain(lanes.iter().map(|l| MixItem::Lane((*l).clone())))
            .collect()
    });
    if grid.width < COMPACT_BELOW {
        return compact_mix_row(ui, grid, rect, name, liked, top_playlists, lanes, first, with_new, live, state, pages, changes, out);
    }
    let pitch = grid.tile(per) + GUTTER;
    let at = row::Row {
        name,
        top: rect.top() + HEADER_H + HEADER_GAP,
        card_h: mix_card_h(grid),
        arrows_at: grid.tile(per) / 2.0,
        per,
        n: first + lanes.len(),
        live,
        bleed: 0.0,
    };
    let bass = pages.levels_bass;
    let remote = state.target.is_some();
    let mut wants_bass = false;
    let near = row::show(ui, grid, at, |ui, i, cell| {
        changes.card(ui, i, cell, refresh::place(cell, grid.left, pitch), |ui, old| {
            match old {
                Some(MixItem::Wave) => {
                    cards::wave(ui, cell, false, false, state.player.status, &mut Vec::new());
                    return;
                }
                Some(MixItem::Liked(p)) => {
                    let _ = cards::liked_playlist(ui, cell, p, false, state.player.status, 0.0, 0.0, false, &mut Vec::new());
                    return;
                }
                Some(MixItem::Playlist(p)) => {
                    let _ = cards::user_playlist(ui, cell, p, false, state.player.status, &mut Vec::new());
                    return;
                }
                Some(MixItem::Lane(l)) => {
                    let click = cards::MixClick::of(&state.prefs, l.key);
                    let _ = cards::mix(ui, cell, l, with_new, false, false, state.player.status, click, None, &mut Vec::new());
                    return;
                }
                None => {}
            }
            if i == 0 {
                let (ours, playing) = wave_playing(state, None);
                cards::wave(ui, cell, playing, ours, state.player.status, out);
                return;
            }
            if let Some(p) = liked.filter(|_| i == 1) {
                let is_playing = liked_playing(state, p);
                if live
                    && is_playing
                    && state.player.status == Status::Playing
                    && !remote
                    && !Theme::get(ui.ctx()).reduced_motion
                    && ui.is_rect_visible(cell)
                {
                    wants_bass = true;
                }
                nav = cards::liked_playlist(ui, cell, p, is_playing, state.player.status, song_s(state), bass, remote, out).or(nav.take());
                return;
            }
            if i >= pl_start && i < first {
                let p = &top_playlists[i - pl_start];
                let is_playing = status_active(user_playlist_status(state, p));
                nav = cards::user_playlist(ui, cell, p, is_playing, state.player.status, out).or(nav.take());
                return;
            }
            let l = lanes[i - first];
            // «Смешать с…»: another profile to mix it with.
            let can_blend = l.blend_base.is_some_and(|b| h.blend_profiles.iter().any(|p| p.key != b));
            let click = cards::MixClick::of(&state.prefs, l.key);
            // A card plays as long as its wave does or its list (started
            // from its page or its menu, whatever the click does).
            let playing = wave_playing(state, Some(l.key)).1 || lane_playing(state, l);
            nav = cards::mix(ui, cell, l, with_new, can_blend, playing, state.player.status, click, None, out).or(nav.take());
        });
    });
    if wants_bass {
        pages.wants_bass = true;
    }
    if near {
        ask_more(ui.ctx(), HomeRow::Mixes, first + lanes.len(), out);
    }
    nav
}

/// «В ротации» on a phone: large cards, 8 apart, the first at the
/// page's margin, the row scrolling to the screen's edges on the same
/// spring as the wide page's rows. About 2.2 cards show, the next peeking.
#[allow(clippy::too_many_arguments)]
fn compact_mix_row(
    ui: &mut Ui,
    grid: Grid,
    rect: Rect,
    name: &str,
    liked: Option<&PlaylistCard>,
    top_playlists: &[PlaylistCard],
    lanes: &[&LaneCard],
    first: usize,
    with_new: bool,
    live: bool,
    state: &ViewState,
    pages: &mut PageState,
    changes: refresh::Changes<MixItem>,
    out: &mut Vec<Command>,
) -> Option<Route> {
    let h = &state.home;
    let liked_n = usize::from(liked.is_some());
    let pl_start = 1 + liked_n;
    let page_w = phone_page_w(ui, grid);
    let card_w = compact_mix_w(page_w);
    let card_h = card_w + cards::MIX_TEXT_H;
    let n = first + lanes.len();
    let top = rect.top() + HEADER_H + HEADER_GAP;
    let mut nav = None;
    let bass = pages.levels_bass;
    let remote = state.target.is_some();
    let mut wants_bass = false;
    let near = compact_row(ui, grid, top, name, card_w, card_h, COMPACT_MIX_GAP, n, 8, live, |child, i, cell| {
        changes.card(child, i, cell, i, |ui, old| {
            match old {
                Some(MixItem::Wave) => {
                    cards::wave(ui, cell, false, false, state.player.status, &mut Vec::new());
                    return;
                }
                Some(MixItem::Liked(p)) => {
                    let _ = cards::liked_playlist(ui, cell, p, false, state.player.status, 0.0, 0.0, false, &mut Vec::new());
                    return;
                }
                Some(MixItem::Playlist(p)) => {
                    let _ = cards::user_playlist(ui, cell, p, false, state.player.status, &mut Vec::new());
                    return;
                }
                Some(MixItem::Lane(l)) => {
                    let click = cards::MixClick::of(&state.prefs, l.key);
                    let _ = cards::mix(ui, cell, l, with_new, false, false, state.player.status, click, None, &mut Vec::new());
                    return;
                }
                None => {}
            }
            if i == 0 {
                let (ours, playing) = wave_playing(state, None);
                cards::wave(ui, cell, playing, ours, state.player.status, out);
                return;
            }
            if let Some(p) = liked.filter(|_| i == 1) {
                let is_playing = liked_playing(state, p);
                if live
                    && is_playing
                    && state.player.status == Status::Playing
                    && !remote
                    && !Theme::get(ui.ctx()).reduced_motion
                    && ui.is_rect_visible(cell)
                {
                    wants_bass = true;
                }
                nav = cards::liked_playlist(ui, cell, p, is_playing, state.player.status, song_s(state), bass, remote, out).or(nav.take());
                return;
            }
            if i >= pl_start && i < first {
                let p = &top_playlists[i - pl_start];
                let is_playing = status_active(user_playlist_status(state, p));
                nav = cards::user_playlist(ui, cell, p, is_playing, state.player.status, out).or(nav.take());
                return;
            }
            let l = lanes[i - first];
            let can_blend = l.blend_base.is_some_and(|b| h.blend_profiles.iter().any(|p| p.key != b));
            let click = cards::MixClick::of(&state.prefs, l.key);
            let playing = wave_playing(state, Some(l.key)).1 || lane_playing(state, l);
            nav = cards::mix(ui, cell, l, with_new, can_blend, playing, state.player.status, click, None, out).or(nav.take());
        });
    });
    if wants_bass {
        pages.wants_bass = true;
    }
    if near {
        ask_more(ui.ctx(), HomeRow::Mixes, n, out);
    }
    nav
}

/// A row scrolled near its end showing `n` cards asks for more of it,
/// once for each length: a row whose source has no more stays as it is
/// and asks no more.
fn ask_more(ctx: &egui::Context, row: HomeRow, n: usize, out: &mut Vec<Command>) {
    let id = Id::new(("home-row-more", row));
    if ctx.data(|d| d.get_temp::<usize>(id)) != Some(n) {
        ctx.data_mut(|d| d.insert_temp(id, n));
        out.push(Command::HomeMore(row));
    }
}

/// A card of the row of mixes as it was ([`refresh`]).
#[derive(Clone)]
enum MixItem {
    Wave,
    Liked(PlaylistCard),
    Playlist(PlaylistCard),
    Lane(LaneCard),
}

/// What a mix's card shows ([`refresh`]).
fn lane_key(l: &LaneCard) -> u64 {
    refresh::key((l.key, &l.title, &l.artists, l.covers.first(), &l.new_cover))
}

fn mixes(ui: &mut Ui, grid: Grid, n: usize, live: bool, state: &ViewState, pages: &mut PageState, out: &mut Vec<Command>) -> Option<Route> {
    let lanes: Vec<&LaneCard> = state.home.lanes.iter().collect();
    let local_only = state.prefs.mixes_downloaded_only;
    let s = Theme::get(ui.ctx()).scheme;
    let g = crate::typography::layout(ui.painter(), section_title_style(ui.ctx()).job(i18n::home_recs().mixes_for_you, s.on_surface));
    let labels = [i18n::home_recs().mixes_mine, i18n::home_recs().mixes_with_new];
    let gw: f32 = labels.iter().map(|l| Button::new(*l).size(Size::S).natural_width(ui)).sum::<f32>() + 2.0;
    // «Только моё | С новым» at the right of the title, or on a row of its
    // own under it where both do not fit (a phone's column).
    let below = g.size().x + 16.0 + gw > grid.width;
    let extra = if below { HEADER_H } else { 0.0 };
    let total = HEADER_H + extra + HEADER_GAP + mix_section_h(ui, grid);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), total), Sense::hover());
    let mut nav = None;
    entering(ui, rect, n, "mixes", |ui| {
        ui.painter().galley(pos2(grid.left, rect.top() + (HEADER_H - g.size().y) / 2.0), g, s.on_surface);
        let group = if below {
            Rect::from_min_size(pos2(grid.left, rect.top() + HEADER_H), vec2(gw, HEADER_H))
        } else {
            Rect::from_min_size(pos2(grid.left + grid.width - gw, rect.top()), vec2(gw, HEADER_H))
        };
        let mut gui = ui.new_child(UiBuilder::new().max_rect(group).id_salt("home-mixes-group"));
        let with_new = state.prefs.mixes_with_new && !local_only;
        let disabled: &[usize] = if local_only { &[0, 1] } else { &[] };
        let (picked, _) = super::connected(&mut gui, Id::new("home-mixes-new"), &labels, usize::from(with_new), disabled);
        if let Some(p) = picked {
            out.push(Command::SetPref(nikgob_view::PrefPatch::MixesWithNew(p == 1)));
        }
        let cards = Rect::from_min_max(pos2(rect.left(), rect.top() + extra), rect.max);
        nav = mix_row(ui, grid, cards, "mixes", liked_playlist(state), &state.home.top_playlists, &lanes, live, state, pages, out);
    });
    nav
}

/// The profiles picked in «Смешать с…»: the card's first, then up to two.
#[derive(Clone, Debug, Default)]
struct Blend {
    base: u32,
    with: Vec<u32>,
    open: bool,
}

/// At most this many profiles join the card's in a blend.
const BLEND_WITH: usize = 2;

/// «Смешать с…» of a mix: the bottom sheet of the other taste profiles,
/// one or two of them picked, then «Слушать».
pub(super) fn blend_sheet(ctx: &egui::Context, state: &ViewState, out: &mut Vec<Command>) {
    let key = Id::new("home-blend");
    let Some(mut b) = ctx.data(|d| d.get_temp::<Blend>(key)) else { return };
    let profiles = &state.home.blend_profiles;
    let base_title = profiles.iter().find(|p| p.key == b.base).map(|p| p.title.clone());
    let others: Vec<&nikgob_view::BlendProfile> = profiles.iter().filter(|p| p.key != b.base).collect();
    if base_title.is_none() || others.is_empty() {
        b.open = false;
    }
    b.with.retain(|k| others.iter().any(|p| p.key == *k));
    let mut open = b.open;
    let mut play = false;
    // Its height: the title, the chips in rows of what fits, the button.
    let rows = others.len().div_ceil(3).max(1) as f32;
    let height = 36.0 + 48.0 + rows * 40.0 + 24.0 + 40.0 + 24.0;
    crate::components::BottomSheet::new("home-blend-sheet").height(height).max_width(640.0).show(ctx, &mut open, |ui| {
        let s = Theme::get(ui.ctx()).scheme;
        let title = i18n::home_recs::fmt_blend_with_in(i18n::locale(), base_title.as_deref().unwrap_or_default());
        ui.add(egui::Label::new(TypeRole::TitleLarge.style().rich(title, s.on_surface)).truncate());
        ui.add_space(16.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
            for p in &others {
                let on = b.with.contains(&p.key);
                let full = b.with.len() >= BLEND_WITH;
                let chip = FilterChip::new(p.title.as_str(), on).enabled(on || !full).id_salt(("home-blend-chip", p.key));
                if ui.add(chip).clicked() {
                    if on {
                        b.with.retain(|k| *k != p.key);
                    } else if !full {
                        b.with.push(p.key);
                    }
                }
            }
        });
        ui.add_space(24.0);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let listen = Button::new(i18n::home_recs().listen).icon(Icon::PlayArrow).style(Style::Filled).enabled(!b.with.is_empty()).id_salt("home-blend-play");
            play = ui.add(listen).clicked();
        });
    });
    if play {
        let mut profiles = vec![b.base];
        profiles.extend(b.with.iter().copied());
        out.push(Command::PlayBlend { profiles });
        open = false;
    }
    // Closed, it stays drawn while it slides away.
    b.open = open;
    ctx.data_mut(|d| d.insert_temp(key, b));
}

/// Opens «Смешать с…» of the profile `base`.
pub(super) fn open_blend(ctx: &egui::Context, base: u32) {
    ctx.data_mut(|d| d.insert_temp(Id::new("home-blend"), Blend { base, with: Vec::new(), open: true }));
}

/// True while «Смешать с…» bottom sheet is open.
pub(super) fn blend_is_open(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<Blend>(Id::new("home-blend"))).is_some_and(|b| b.open)
}

/// Closes «Смешать с…» bottom sheet if open. True when it was open.
pub(super) fn close_blend(ctx: &egui::Context) -> bool {
    let key = Id::new("home-blend");
    let Some(mut b) = ctx.data(|d| d.get_temp::<Blend>(key)) else { return false };
    if !b.open {
        return false;
    }
    b.open = false;
    ctx.data_mut(|d| d.insert_temp(key, b));
    true
}

// ---- «Слушать снова».

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AgainSlot {
    Track(usize),
    Playlist(usize),
}

#[derive(Clone)]
enum AgainSnapshot {
    Track(TrackRow),
    Playlist(PlaylistCard),
}

#[derive(Clone, Copy)]
enum AgainPlaylistAct {
    Open,
    Playlist(widgets::PlaylistAct),
}

/// Interleaves user playlists near the front of «Слушать снова» (placing each
/// playlist at slot 0 of successive columns of `per_col` while tracks fill the
/// remaining slots) without leaving gaps when tracks are few or absent.
fn interleave_listen_again(rows_len: usize, playlists_len: usize, per_col: usize) -> Vec<AgainSlot> {
    let per_col = per_col.max(1);
    let mut out = Vec::with_capacity(rows_len + playlists_len);
    let mut tracks = (0..rows_len).map(AgainSlot::Track);
    for index in 0..playlists_len {
        out.push(AgainSlot::Playlist(index));
        out.extend(tracks.by_ref().take(per_col - 1));
    }
    out.extend(tracks);
    out
}

/// Subtitle of a playlist row in «Слушать снова»: «Плейлист · 17 треков» /
/// «Playlist · 17 tracks».
fn playlist_again_subtitle(p: &PlaylistCard) -> String {
    format!("{} · {}", i18n::library().playlist_label, i18n::tracks_count(u64::from(p.track_count)))
}

fn again_slot_key(slot: AgainSlot, rows: &[TrackRow], playlists: &[PlaylistCard]) -> u64 {
    match slot {
        AgainSlot::Track(idx) => {
            let t = &rows[idx];
            refresh::key(("track", t.id, &t.title, &t.artist, &t.album, &t.cover))
        }
        AgainSlot::Playlist(idx) => {
            let p = &playlists[idx];
            refresh::key(("playlist", p.id, &p.name, p.track_count, p.cover_mode, &p.cover, &p.covers))
        }
    }
}

/// Match the runtime's baked collage while local artwork is loading or
/// the playlist has streaming covers. A custom picture always wins.
fn again_mosaic(p: &PlaylistCard) -> Option<[String; 4]> {
    use nikgob_view::PlaylistCoverMode;
    let order: [usize; 4] = match (p.cover_mode, p.covers.len()) {
        (PlaylistCoverMode::Custom, _) if p.cover.is_some() => return None,
        (PlaylistCoverMode::Collage, 2) => [0, 1, 1, 0],
        (PlaylistCoverMode::Collage, 3) => [0, 1, 2, 0],
        (_, 4..) => [0, 1, 2, 3],
        _ => return None,
    };
    Some(order.map(|i| p.covers[i].uri()))
}

/// Match the 72 dp song rows. The cover plays or pauses, the text opens
/// the playlist, and a long press anywhere brings up the same menu.
fn playlist_again_row(
    ui: &mut Ui,
    cell: Rect,
    p: &PlaylistCard,
    status: Status,
    interactive: bool,
    out: &mut Vec<Command>,
) -> Option<Route> {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let rt = crate::glass::surface::row(&theme, false);
    let ct = crate::glass::surface::card(&theme, 0, false);
    let id = ui.id().with(("home-again-pl", p.id));
    let playing = status_active(status);
    let phone = crate::is_phone(ui.ctx());
    let row = cell.expand2(vec2(8.0, 0.0));
    let cover_rect = cards::on_pixels(ui, Rect::from_min_size(pos2(cell.left(), cell.top() + 8.0), vec2(56.0, 56.0)));
    let sub = playlist_again_subtitle(p);
    let targets = interactive.then(|| {
        let boundary = cover_rect.right() + 8.0;
        let play = ui.interact(row.with_max_x(boundary), id.with("play"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
        let open = ui.interact(row.with_min_x(boundary), id, Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
        let action = if playing { i18n::pages().pause } else { i18n::common().play };
        play.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, format!("{action} {}", p.display_name())));
        open.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Link, true, p.display_name()));
        (open, play)
    });
    let suppress = crate::suppress_hover(ui.ctx());
    let pressed = crate::drag_axis(ui.ctx()) == crate::DragAxis::Undecided
        && targets.as_ref().is_some_and(|(o, p)| o.is_pointer_button_down_on() || p.is_pointer_button_down_on());
    let squish = anim::f32(ui.ctx(), id.with("squish"), if pressed { 0.98 } else { 1.0 }, theme.motion.fast_spatial);
    let focus = targets.as_ref().is_some_and(|(o, p)| o.has_focus() || p.has_focus());
    let hover = !suppress && targets.as_ref().is_some_and(|(o, p)| o.contains_pointer() || p.contains_pointer() || focus);
    let target = if pressed {
        crate::tokens::state::PRESSED
    } else if !suppress && focus {
        crate::tokens::state::FOCUS
    } else if hover {
        crate::tokens::state::HOVER
    } else {
        0.0
    };
    let layer = anim::fraction(ui.ctx(), id.with("layer"), target, theme.motion.fast_effects);
    cards::scaled(ui, row.center(), squish, |ui| {
        if let Some(rt) = rt {
            let row_r = Radii::all(rt.radius);
            if playing {
                paint::container(ui.painter(), row, row_r, rt.active_fill, egui::Stroke::NONE);
            }
            let hk = (layer / crate::tokens::state::HOVER).clamp(0.0, 1.0);
            if hk > 0.001 {
                paint::container(ui.painter(), row, row_r, rt.hover_fill.gamma_multiply(hk), egui::Stroke::NONE);
            }
        } else {
            paint::state_layer(ui.painter(), row, Radii::all(crate::tokens::shape::LARGE), s.on_surface, layer);
        }
        if let Some(uris) = again_mosaic(p) {
            cards::mosaic(ui, cover_rect, &uris, 8.0, 2.0, 1.0);
        } else {
            let uri = p.cover.as_ref().or_else(|| p.covers.first()).map(|c| c.uri());
            crate::components::paint_image_shaped(
                ui,
                cover_rect,
                uri.as_deref(),
                Radii::all(8.0),
                Icon::QueueMusic,
                1.0,
                &|_, _| false,
            );
        }
        if let Some(c) = ct
            && c.cover_rim.width > 0.0
            && c.cover_rim.color.a() > 0
        {
            paint::container(ui.painter(), cover_rect, Radii::all(8.0), egui::Color32::TRANSPARENT, c.cover_rim);
        }
        if (hover && !phone) || (phone && interactive) {
            let scrim = rt.map_or(egui::Color32::from_black_alpha(128), |t| t.cover_scrim);
            if phone {
                ui.painter().circle_filled(cover_rect.center(), 16.0, scrim);
            } else {
                ui.painter().rect_filled(cover_rect, egui::CornerRadius::same(8), scrim);
            }
            let icon = if playing { Icon::Pause } else { Icon::PlayArrow };
            let size = if phone { 20.0 } else { 26.0 };
            icon.widget(true, egui::Color32::WHITE, size)
                .paint_at(ui, Rect::from_center_size(cover_rect.center(), vec2(size, size)));
        }
        let left = cover_rect.right() + 16.0;
        let w = (row.right() - 8.0 - left).max(10.0);
        let tc = if playing { rt.map_or(s.primary, |t| t.active_fg) } else { s.on_surface };
        let title = widgets::wrapped(ui, p.display_name(), TypeRole::BodyLarge.style(), tc, w, 1);
        let sub_galley = widgets::wrapped(ui, &sub, TypeRole::BodyMedium.style(), s.on_surface_variant, w, 1);
        let y = cell.center().y - (title.size().y + sub_galley.size().y) / 2.0;
        let th = title.size().y;
        ui.painter().galley(pos2(left, y), title, tc);
        if !suppress && targets.as_ref().is_some_and(|(o, _)| o.hovered() || o.has_focus()) {
            ui.painter().hline(left..=left + sub_galley.size().x, y + th + sub_galley.size().y - 2.0, egui::Stroke::new(1.0, s.on_surface_variant));
        }
        ui.painter().galley(pos2(left, y + th), sub_galley, s.on_surface_variant);
    });
    if crate::is_card_click_suppressed(ui.ctx()) {
        return None;
    }
    let (open, play) = targets?;
    let play_clicked = play.clicked() && !play.double_clicked();
    let resp = open.union(play);
    if !crate::components::Menu::context_idle(&resp, ("again-pl-menu", resp.id)) {
        let mut menu_rows = vec![widgets::Row::Item(
            AgainPlaylistAct::Open,
            crate::components::MenuItem::new(i18n::menus().list_tracks)
                .icon(Icon::QueueMusic)
                .shortcut(p.track_count.to_string()),
        )];
        menu_rows.extend(
            widgets::playlist_rows_download(widgets::PlaylistMenuOf::default(), p.track_count > 0)
                .into_iter()
                .map(|r| r.map(&mut AgainPlaylistAct::Playlist)),
        );
        let (menu, acts) = widgets::menu_of(("again-pl-menu", resp.id), menu_rows);
        if let Some(act) = menu.context_menu(&resp).and_then(|k| acts.get(k).copied()) {
            match act {
                AgainPlaylistAct::Open => return Some(Route::Playlist(p.id)),
                AgainPlaylistAct::Playlist(a) => out.extend(widgets::playlist_command(a, p.id)),
            }
            return None;
        }
    }
    if play_clicked {
        out.push(if playing {
            Command::Pause
        } else if status == Status::Paused {
            Command::Play
        } else {
            Command::PlayPlaylist { id: p.id, start: None, shuffle: false }
        });
    }
    open.clicked().then_some(Route::Playlist(p.id))
}

fn listen_again(ui: &mut Ui, grid: Grid, n: usize, live: bool, state: &ViewState, pages: &mut PageState, out: &mut Vec<Command>) -> Option<Route> {
    let rows = &state.home.listen_again;
    let playlists = &state.home.listen_again_playlists;
    let compact = grid.width < COMPACT_BELOW;
    let per_col = if compact { COMPACT_SONG_LINES } else { SONG_LINES };
    let slots = interleave_listen_again(rows.len(), playlists.len(), per_col);
    let columns = slots.len().div_ceil(per_col);
    let tall = slots.len().min(per_col);
    let body = tall as f32 * ROW_H;
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), HEADER_H + HEADER_GAP + body), Sense::hover());
    if live && !ui.clip_rect().expand2(vec2(0.0, 240.0)).intersects(rect) {
        return None;
    }
    let mut nav = None;
    entering(ui, rect, n, "again", |ui| {
        let action = (!rows.is_empty()).then_some((i18n::home_recs().play_all, Some(Icon::PlayArrow)));
        if section_header(ui, grid, rect, i18n::home_recs().listen_again, action) {
            out.push(Command::PlayAll { tracks: rows.iter().map(|t| t.id).collect(), context: "Слушать снова".into() });
        }
        let keys: Vec<u64> = slots
            .chunks(per_col)
            .map(|c| refresh::key(c.iter().map(|&s| again_slot_key(s, rows, playlists)).collect::<Vec<_>>()))
            .collect();
        let changes = refresh::track(ui.ctx(), Id::new(("home-row", "again")), live, keys, || {
            slots
                .chunks(per_col)
                .map(|c| {
                    c.iter()
                        .map(|&s| match s {
                            AgainSlot::Track(idx) => AgainSnapshot::Track(rows[idx].clone()),
                            AgainSlot::Playlist(idx) => AgainSnapshot::Playlist(playlists[idx].clone()),
                        })
                        .collect::<Vec<_>>()
                })
                .collect()
        });
        let top = rect.top() + HEADER_H + HEADER_GAP;
        let mut draw_col = |ui: &mut Ui, column: usize, cell: Rect, place: usize| {
            changes.card(ui, column, cell, place, |ui, old: Option<&Vec<AgainSnapshot>>| {
                if let Some(old) = old {
                    for (k, item) in old.iter().take(tall).enumerate() {
                        match item {
                            AgainSnapshot::Track(t) => {
                                let _ = cards::song_row(ui, song_cell(cell, k), &t.title, &again_line(t).0, t.cover.as_ref().map(|c| c.uri()), false, None, ("again", column * per_col + k));
                            }
                            AgainSnapshot::Playlist(p) => {
                                let _ = playlist_again_row(ui, song_cell(cell, k), p, Status::Stopped, false, &mut Vec::new());
                            }
                        }
                    }
                    return;
                }
                for k in 0..per_col {
                    let i = column * per_col + k;
                    let Some(&slot) = slots.get(i) else { break };
                    match slot {
                        AgainSlot::Track(idx) => {
                            let t = &rows[idx];
                            let playing = state.player.current.as_ref().is_some_and(|c| c.id == t.id);
                            let (line, links, routes) = again_line(t);
                            let o = cards::song_row_linked(ui, song_cell(cell, k), &t.title, &line, &links, t.cover.as_ref().map(|c| c.uri()), playing, None, ("again", i));
                            if let Some(r) = o.link.and_then(|k| routes.get(k).cloned()) {
                                nav = Some(r);
                            }
                            if o.clicked {
                                out.push(play_again(rows, idx));
                            }
                            nav = pages.track_context_menu(&o.response, t, state, out).or(nav.take());
                        }
                        AgainSlot::Playlist(idx) => {
                            let p = &playlists[idx];
                            let status = user_playlist_status(state, p);
                            nav = playlist_again_row(ui, song_cell(cell, k), p, status, live, out).or(nav.take());
                        }
                    }
                }
            });
        };
        let near = if compact {
            let col_w = compact_wide_w(grid.width, columns);
            // Both neighbouring rows extend 8 dp beyond their cells.
            compact_row(ui, grid, top, "again", col_w, body, GUTTER, columns, 3, live, |ui, column, cell| {
                draw_col(ui, column, cell, column);
            })
        } else {
            let per = grid.rows_per_line();
            let pitch = grid.tile(per) + GUTTER;
            let at = row::Row { name: "again", top, card_h: body, arrows_at: body / 2.0, per, n: columns, live, bleed: 8.0 };
            row::show(ui, grid, at, |ui, column, cell| {
                draw_col(ui, column, cell, refresh::place(cell, grid.left, pitch));
            })
        };
        if near {
            ask_more(ui.ctx(), HomeRow::ListenAgain, rows.len(), out);
        }
    });
    nav
}

/// A click on a song of «Слушать снова».
fn play_again(rows: &[TrackRow], i: usize) -> Command {
    if LISTEN_AGAIN_RADIO {
        super::radio_by_track(rows[i].id)
    } else {
        Command::PlayTracks { tracks: rows.iter().map(|t| t.id).collect(), start: i, context: "Слушать снова".into() }
    }
}

// ---- «Подборки дня».

fn of_day(ui: &mut Ui, grid: Grid, n: usize, live: bool, state: &ViewState, out: &mut Vec<Command>) -> Option<Route> {
    let tiles = day_tiles(&state.home);
    let compact = grid.width < COMPACT_BELOW;
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), HEADER_H + HEADER_GAP + OF_DAY_H), Sense::hover());
    entering(ui, rect, n, "of-day", |ui| {
        section_header(ui, grid, rect, i18n::home_recs().of_day, None);
        let keys = tiles.iter().map(|m| refresh::key((m.id, &m.title, &m.subtitle, m.covers.first()))).collect();
        let changes = refresh::track(ui.ctx(), Id::new(("home-row", "of-day")), live, keys, || tiles.iter().map(|m| (*m).clone()).collect());
        let top = rect.top() + HEADER_H + HEADER_GAP;
        let mut draw_tile = |ui: &mut Ui, i: usize, cell: Rect, place: usize| {
            changes.card(ui, i, cell, place, |ui, old: Option<&MixCard>| {
                let m = old.unwrap_or(tiles[i]);
                let artist = matches!(m.id, MixId::Tile(TileKind::ArtistOfDay | TileKind::Comeback));
                let photo = artist.then(|| artist_photo(state, &m.title)).flatten();
                if old.is_some() {
                    cards::of_day(ui, cell, m, photo.as_deref(), i, false, &mut Vec::new());
                } else {
                    cards::of_day(ui, cell, m, photo.as_deref(), i, tile_playing(state, m), out);
                }
            });
        };
        if compact {
            let card_w = compact_wide_w(grid.width, tiles.len());
            compact_row(ui, grid, top, "of-day", card_w, OF_DAY_H, COMPACT_WIDE_GAP, tiles.len(), 3, live, |ui, i, cell| {
                draw_tile(ui, i, cell, i);
            });
        } else {
            // Tiles that fit share the row (three in thirds rather than leave a
            // hole) as long as none grows past `OF_DAY_STRETCH`; more of them go
            // on sideways.
            let per = of_day_per(grid.of_day_per_line(), tiles.len()).max(grid.of_day_least());
            let at = row::Row {
                name: "of-day",
                top,
                card_h: OF_DAY_H,
                arrows_at: OF_DAY_H / 2.0,
                per,
                n: tiles.len(),
                live,
                bleed: 0.0,
            };
            let pitch = grid.tile(per) + GUTTER;
            row::show(ui, grid, at, |ui, i, cell| {
                draw_tile(ui, i, cell, refresh::place(cell, grid.left, pitch));
            });
        }
    });
    None
}

/// The cards of «Подборки дня»: the daylist (the playlist of this part of
/// the day) first, then the tiles of the day. It is a selection of the day
/// as they are: one tile like them, played on a click like them.
pub fn day_tiles(h: &HomeView) -> Vec<&MixCard> {
    h.daylist.iter().chain(h.tiles.iter()).collect()
}

/// The queue plays the tile of the day `m` (started from it: the queue
/// says its name, «микса «…»» or «радио «…»»).
pub(super) fn tile_playing(state: &ViewState, m: &MixCard) -> bool {
    status_active(state.player.status) && m.matches_origin(&state.player.origin)
}

/// Tiles of the day in view of `n`, `fit` to a row: those that fit share
/// the row, more keep the row's own count.
pub fn of_day_per(fit: usize, n: usize) -> usize {
    if n <= fit { n.max(1) } else { fit.max(1) }
}

/// The photo of the artist named `name`, from the library's artists.
pub(super) fn artist_photo(state: &ViewState, name: &str) -> Option<String> {
    let name = name.trim().to_lowercase();
    state
        .home
        .artist_mixes
        .iter()
        .chain(&state.library.artists)
        .chain(state.home.shortcuts.iter().filter_map(|s| match s {
            Shortcut::Artist(a) => Some(a),
            _ => None,
        }))
        .find(|a| a.image.is_some() && a.name.trim().to_lowercase() == name)
        .and_then(|a| a.image.as_ref().map(|c| c.uri()))
}

// ---- «Из твоей библиотеки» / «С чего начать».

/// «Kevin Penkin · слушал 5 из 52», «· не слушал»; without a history the
/// size: «OMORI · 179 треков».
pub fn shelf_tail(a: &ShelfAlbum, history: bool) -> String {
    if !history {
        let n = u64::from(a.total);
        return i18n::tracks_count(n);
    }
    if a.heard == 0 {
        i18n::home_recs().not_heard.to_owned()
    } else {
        i18n::home_recs::fmt_heard_of_in(i18n::locale(), a.heard, a.total)
    }
}

fn from_library(ui: &mut Ui, grid: Grid, n: usize, live: bool, state: &ViewState, out: &mut Vec<Command>) -> Option<Route> {
    let h = &state.home;
    let compact = grid.width < COMPACT_BELOW;
    let per = grid.cards_per_line();
    let albums: &[ShelfAlbum] = &h.from_library;
    let w = if compact { compact_mix_w(phone_page_w(ui, grid)) } else { grid.tile(per) };
    let card_h = w + cards::ALBUM_TEXT_H;
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), HEADER_H + HEADER_GAP + card_h), Sense::hover());
    let mut nav = None;
    let title = if h.history { i18n::home_recs().from_your_library } else { i18n::home_recs().where_to_start };
    entering(ui, rect, n, "shelf", |ui| {
        section_header(ui, grid, rect, title, None);
        let keys = albums.iter().map(|a| refresh::key((a.card.id, &a.card.title, &a.card.cover, a.heard, a.total))).collect();
        let changes = refresh::track(ui.ctx(), Id::new(("home-row", "shelf")), live, keys, || albums.to_vec());
        let top = rect.top() + HEADER_H + HEADER_GAP;
        let mut draw_album = |ui: &mut Ui, i: usize, cell: Rect, place: usize| {
            changes.card(ui, i, cell, place, |ui, old: Option<&ShelfAlbum>| {
                let a = old.unwrap_or(&albums[i]);
                let c = &a.card;
                let o = cards::album(
                    ui,
                    cell,
                    &c.title,
                    &c.artist,
                    &shelf_tail(a, h.history),
                    c.cover.as_ref().map(|c| c.uri()),
                    ("shelf", i),
                );
                if old.is_some() {
                    return;
                }
                if o.play {
                    out.push(Command::PlayRelease { id: c.id, start: None, shuffle: false });
                } else if o.clicked {
                    nav = Some(Route::Release(c.id));
                }
                nav = widgets::release_menus(&o.response, o.more.as_ref(), c, out).or(nav.take());
            });
        };
        if compact {
            compact_row(ui, grid, top, "shelf", w, card_h, COMPACT_MIX_GAP, albums.len(), 8, live, |ui, i, cell| {
                draw_album(ui, i, cell, i);
            });
        } else {
            let at = row::Row { name: "shelf", top, card_h, arrows_at: w / 2.0, per, n: albums.len(), live, bleed: 0.0 };
            row::show(ui, grid, at, |ui, i, cell| {
                draw_album(ui, i, cell, refresh::place(cell, grid.left, w + GUTTER));
            });
        }
    });
    nav
}

// ---- «Новое для тебя».

fn new_music(ui: &mut Ui, grid: Grid, n: usize, live: bool, state: &ViewState, pages: &mut PageState, out: &mut Vec<Command>) -> Option<Route> {
    let h = &state.home;
    let compact = grid.width < COMPACT_BELOW;
    let per_col = if compact { COMPACT_SONG_LINES } else { SONG_LINES };
    let rows = &h.discover;
    let columns = rows.len().div_ceil(per_col);
    let tall = rows.len().min(per_col);
    let body = tall as f32 * ROW_H;
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), HEADER_H + HEADER_GAP + body), Sense::hover());
    if live && !ui.clip_rect().expand2(vec2(0.0, 240.0)).intersects(rect) {
        return None;
    }
    let mut nav = None;
    entering(ui, rect, n, "new", |ui| {
        if section_header(ui, grid, rect, i18n::home_recs().discover, Some((i18n::home_recs().play_all, Some(Icon::PlayArrow)))) {
            out.push(Command::PlayMix { id: MixId::Discover });
        }
        let keys = rows.chunks(per_col).map(|c| refresh::key(c.iter().map(|t| (&t.remote, &t.title, &t.cover_url)).collect::<Vec<_>>())).collect();
        let changes = refresh::track(ui.ctx(), Id::new(("home-row", "new")), live, keys, || rows.chunks(per_col).map(<[StreamTrackRow]>::to_vec).collect());
        let top = rect.top() + HEADER_H + HEADER_GAP;
        let mut draw_col = |ui: &mut Ui, column: usize, cell: Rect, place: usize| {
            changes.card(ui, column, cell, place, |ui, old: Option<&Vec<StreamTrackRow>>| {
                if let Some(old) = old {
                    for (k, t) in old.iter().enumerate() {
                        let _ = cards::song_row(ui, song_cell(cell, k), &t.title, &new_line(t).0, t.cover_url.clone(), false, Some(t.liked), ("new", column * per_col + k));
                    }
                    return;
                }
                for k in 0..per_col {
                    let i = column * per_col + k;
                    let Some(t) = rows.get(i) else { break };
                    let playing = state.player.current.as_ref().is_some_and(|c| t.track == Some(c.id));
                    let (line, links, routes) = new_line(t);
                    let o = cards::song_row_linked(ui, song_cell(cell, k), &t.title, &line, &links, t.cover_url.clone(), playing, Some(t.liked), ("new", i));
                    if let Some(r) = o.link.and_then(|k| routes.get(k).cloned()) {
                        nav = Some(r);
                    }
                    if o.liked {
                        out.push(Command::LikeStream { track: t.remote.clone(), on: !t.liked });
                    } else if o.clicked && super::streams::row_plays(t, super::streams::youtube_plays(state)) {
                        out.push(play_discover(&h.discover, i));
                    }
                    // A service song's one list (its ♥ is on the row).
                    if !crate::components::Menu::context_idle(&o.response, ("discover-menu", o.response.id)) {
                        let wish = widgets::WishIndex::of(ui.ctx(), &state.downloads.wishlist);
                        let wished = (!t.has_local || t.temporary).then(|| wish.of_track(t.track, None)).flatten();
                        let rows = super::placed(super::streams::stream_track_rows(t, wished, &state.dislikes), &state.prefs.track_menu, |a| a.menu_item(false));
                        let (menu, acts) = widgets::menu_of(("discover-menu", o.response.id), rows);
                        let act = menu.context_menu(&o.response).and_then(|k| acts.get(k).copied());
                        nav = super::streams::track_pick(&o.response.ctx, act, t, None, pages, out).or(nav.take());
                    }
                }
            });
        };
        let near = if compact {
            let col_w = compact_wide_w(grid.width, columns);
            compact_row(ui, grid, top, "new", col_w, body, GUTTER, columns, 3, live, |ui, column, cell| {
                draw_col(ui, column, cell, column);
            })
        } else {
            let per = grid.rows_per_line();
            let pitch = grid.tile(per) + GUTTER;
            let at = row::Row { name: "new", top, card_h: body, arrows_at: body / 2.0, per, n: columns, live, bleed: 8.0 };
            row::show(ui, grid, at, |ui, column, cell| {
                draw_col(ui, column, cell, refresh::place(cell, grid.left, pitch));
            })
        };
        if near {
            ask_more(ui.ctx(), HomeRow::New, rows.len(), out);
        }
    });
    nav
}

/// Plays the discoveries from the `i`-th one, as a queue named after the
/// section.
fn play_discover(rows: &[StreamTrackRow], i: usize) -> Command {
    Command::PlayStreamTracks {
        tracks: rows.iter().map(|r| r.remote.clone()).collect(),
        start: i,
        context: "Новое для тебя".into(),
    }
}

// ---- «Новые релизы».

/// «ZUTOMAYO · 2025»: the artist and the year of a new release.
fn release_line(a: &StreamAlbumCard) -> (String, String) {
    (a.artist.clone(), a.year.map(|y| y.to_string()).unwrap_or_default())
}

/// «Новые релизы» shows this many albums in its row; «Все» has the rest.
pub const RELEASES_ROW: usize = 24;

fn releases(ui: &mut Ui, grid: Grid, n: usize, live: bool, state: &ViewState, out: &mut Vec<Command>) -> Option<Route> {
    let compact = grid.width < COMPACT_BELOW;
    let per = grid.cards_per_line();
    let all = &state.home.new_releases;
    let albums: &[StreamAlbumCard] = &all[..all.len().min(RELEASES_ROW)];
    let w = if compact { compact_mix_w(phone_page_w(ui, grid)) } else { grid.tile(per) };
    let card_h = w + cards::ALBUM_TEXT_H;
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), HEADER_H + HEADER_GAP + card_h), Sense::hover());
    let mut nav = None;
    entering(ui, rect, n, "releases", |ui| {
        if section_header(ui, grid, rect, i18n::home_recs().new_releases, Some((i18n::home_recs().see_all, Some(Icon::ArrowForward)))) {
            nav = Some(Route::NewReleases);
        }
        let keys = albums.iter().map(|a| refresh::key((&a.remote, &a.title, &a.cover_url))).collect();
        let changes = refresh::track(ui.ctx(), Id::new(("home-row", "releases")), live, keys, || albums.to_vec());
        let top = rect.top() + HEADER_H + HEADER_GAP;
        let mut draw_rel = |ui: &mut Ui, i: usize, cell: Rect, place: usize| {
            changes.card(ui, i, cell, place, |ui, old: Option<&StreamAlbumCard>| {
                let a = old.unwrap_or(&albums[i]);
                let (artist, tail) = release_line(a);
                let o = cards::album(ui, cell, &a.title, &artist, &tail, a.cover_url.clone(), ("release", i));
                if old.is_some() {
                    return;
                }
                if o.play {
                    out.push(Command::PlayStreamAlbum { id: a.remote.clone(), start: None, shuffle: false });
                } else if o.clicked {
                    nav = Some(Route::Stream(StreamPage::Album(a.remote.clone())));
                }
                nav = super::streams::album_menus(&o.response, o.more.as_ref(), a, &state.downloads.wishlist, out).or(nav.take());
            });
        };
        if compact {
            compact_row(ui, grid, top, "releases", w, card_h, COMPACT_MIX_GAP, albums.len(), 8, live, |ui, i, cell| {
                draw_rel(ui, i, cell, i);
            });
        } else {
            let at = row::Row { name: "releases", top, card_h, arrows_at: w / 2.0, per, n: albums.len(), live, bleed: 0.0 };
            row::show(ui, grid, at, |ui, i, cell| {
                draw_rel(ui, i, cell, refresh::place(cell, grid.left, w + GUTTER));
            });
        }
    });
    nav
}

/// «Новые релизы» → «Все» ([`Route::NewReleases`]): every new album the
/// row has, in its order, as cards of the same grid; a click opens one, ▶
/// plays it, ⋮ and the right click: a service album's menu.
pub fn new_releases(ui: &mut Ui, state: &ViewState, pages: &mut PageState, out: &mut Vec<Command>) -> Option<Route> {
    super::detail::with_bar(ui, i18n::home_recs().new_releases, pages, |ui, _| {
        let albums = &state.home.new_releases;
        if albums.is_empty() {
            widgets::empty_state(ui, Icon::Album, i18n::home_recs().no_new_releases, "", None);
            return None;
        }
        ui.spacing_mut().item_spacing.y = 0.0;
        let grid = Grid::new(ui.cursor().left(), ui.available_width());
        ui.add_space(8.0);
        let per = grid.cards_per_line();
        let card_h = grid.tile(per) + cards::ALBUM_TEXT_H;
        let (block, _) = ui.allocate_exact_size(vec2(ui.available_width(), lines(albums.len(), per) as f32 * (card_h + 24.0) - 24.0), Sense::hover());
        let mut nav = None;
        for (i, a) in albums.iter().enumerate() {
            let cell = grid.cell(i, per, block.top(), card_h, 24.0);
            let (artist, tail) = release_line(a);
            let o = cards::album(ui, cell, &a.title, &artist, &tail, a.cover_url.clone(), ("new-releases", i));
            if o.play {
                out.push(Command::PlayStreamAlbum { id: a.remote.clone(), start: None, shuffle: false });
            } else if o.clicked {
                nav = Some(Route::Stream(StreamPage::Album(a.remote.clone())));
            }
            nav = super::streams::album_menus(&o.response, o.more.as_ref(), a, &state.downloads.wishlist, out).or(nav.take());
        }
        ui.add_space(widgets::SECTION_GAP);
        nav
    })
}

// ---- Endless feed shelves.

fn feed_shelf(
    ui: &mut Ui,
    grid: Grid,
    n: usize,
    live: bool,
    shelf: &HomeShelf,
    state: &ViewState,
    pages: &mut PageState,
    out: &mut Vec<Command>,
) -> Option<Route> {
    match &shelf.kind {
        HomeShelfKind::Tracks(rows) => feed_tracks_shelf(ui, grid, n, live, &shelf.id, &shelf.title, rows, state, pages, out),
        HomeShelfKind::Albums(albums) => feed_albums_shelf(ui, grid, n, live, &shelf.id, &shelf.title, albums, out),
        HomeShelfKind::Artists(artists) => feed_artists_shelf(ui, grid, n, live, &shelf.id, &shelf.title, artists, out),
    }
}

#[allow(clippy::too_many_arguments)]
fn feed_tracks_shelf(
    ui: &mut Ui,
    grid: Grid,
    n: usize,
    live: bool,
    shelf_id: &str,
    title: &str,
    rows: &[TrackRow],
    state: &ViewState,
    pages: &mut PageState,
    out: &mut Vec<Command>,
) -> Option<Route> {
    if rows.is_empty() {
        return None;
    }
    let compact = grid.width < COMPACT_BELOW;
    let per_col = if compact { COMPACT_SONG_LINES } else { SONG_LINES };
    let columns = rows.len().div_ceil(per_col);
    let tall = rows.len().min(per_col);
    let body = tall as f32 * ROW_H;
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), HEADER_H + HEADER_GAP + body), Sense::hover());
    if live && !ui.clip_rect().expand2(vec2(0.0, 240.0)).intersects(rect) {
        return None;
    }
    let mut nav = None;
    entering(ui, rect, n, shelf_id, |ui| {
        if section_header(ui, grid, rect, title, Some((i18n::home_recs().play_all, Some(Icon::PlayArrow)))) {
            out.push(Command::PlayAll {
                tracks: rows.iter().map(|t| t.id).collect(),
                context: title.into(),
            });
        }
        let top = rect.top() + HEADER_H + HEADER_GAP;
        let mut draw_col = |ui: &mut Ui, column: usize, cell: Rect| {
            for k in 0..per_col {
                let i = column * per_col + k;
                let Some(t) = rows.get(i) else { break };
                let playing = state.player.current.as_ref().is_some_and(|c| c.id == t.id);
                let (line, links, routes) = again_line(t);
                let o = cards::song_row_linked(
                    ui,
                    song_cell(cell, k),
                    &t.title,
                    &line,
                    &links,
                    t.cover.as_ref().map(|c| c.uri()),
                    playing,
                    None,
                    (shelf_id, i),
                );
                if let Some(r) = o.link.and_then(|idx| routes.get(idx).cloned()) {
                    nav = Some(r);
                }
                if o.clicked {
                    out.push(Command::PlayTracks {
                        tracks: rows.iter().map(|r| r.id).collect(),
                        start: i,
                        context: title.into(),
                    });
                }
                nav = pages.track_context_menu(&o.response, t, state, out).or(nav.take());
            }
        };
        if compact {
            let col_w = compact_wide_w(grid.width, columns);
            compact_row(ui, grid, top, shelf_id, col_w, body, GUTTER, columns, 3, live, |ui, column, cell| {
                draw_col(ui, column, cell);
            });
        } else {
            let per = grid.rows_per_line();
            let at = row::Row {
                name: shelf_id,
                top,
                card_h: body,
                arrows_at: body / 2.0,
                per,
                n: columns,
                live,
                bleed: 8.0,
            };
            row::show(ui, grid, at, |ui, column, cell| {
                draw_col(ui, column, cell);
            });
        }
    });
    nav
}

#[allow(clippy::too_many_arguments)]
fn feed_albums_shelf(
    ui: &mut Ui,
    grid: Grid,
    n: usize,
    live: bool,
    shelf_id: &str,
    title: &str,
    albums: &[ReleaseCard],
    out: &mut Vec<Command>,
) -> Option<Route> {
    if albums.is_empty() {
        return None;
    }
    let compact = grid.width < COMPACT_BELOW;
    let per = grid.cards_per_line();
    let w = if compact { compact_mix_w(phone_page_w(ui, grid)) } else { grid.tile(per) };
    let card_h = w + cards::ALBUM_TEXT_H;
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), HEADER_H + HEADER_GAP + card_h), Sense::hover());
    if live && !ui.clip_rect().expand2(vec2(0.0, 240.0)).intersects(rect) {
        return None;
    }
    let mut nav = None;
    entering(ui, rect, n, shelf_id, |ui| {
        section_header(ui, grid, rect, title, None);
        let top = rect.top() + HEADER_H + HEADER_GAP;
        let mut draw_album = |ui: &mut Ui, i: usize, cell: Rect| {
            let c = &albums[i];
            let tail = c.year.map(|y| y.to_string()).unwrap_or_default();
            let o = cards::album(
                ui,
                cell,
                &c.title,
                &c.artist,
                &tail,
                c.cover.as_ref().map(|cv| cv.uri()),
                (shelf_id, i),
            );
            if o.play {
                out.push(Command::PlayRelease { id: c.id, start: None, shuffle: false });
            } else if o.clicked {
                nav = Some(Route::Release(c.id));
            }
            nav = widgets::release_menus(&o.response, o.more.as_ref(), c, out).or(nav.take());
        };
        if compact {
            compact_row(ui, grid, top, shelf_id, w, card_h, COMPACT_MIX_GAP, albums.len(), 8, live, |ui, i, cell| {
                draw_album(ui, i, cell);
            });
        } else {
            let at = row::Row {
                name: shelf_id,
                top,
                card_h,
                arrows_at: w / 2.0,
                per,
                n: albums.len(),
                live,
                bleed: 0.0,
            };
            row::show(ui, grid, at, |ui, i, cell| {
                draw_album(ui, i, cell);
            });
        }
    });
    nav
}

#[allow(clippy::too_many_arguments)]
fn feed_artists_shelf(
    ui: &mut Ui,
    grid: Grid,
    n: usize,
    live: bool,
    shelf_id: &str,
    title: &str,
    artists: &[ArtistCard],
    out: &mut Vec<Command>,
) -> Option<Route> {
    if artists.is_empty() {
        return None;
    }
    let compact = grid.width < COMPACT_BELOW;
    let per = grid.cards_per_line();
    let w = if compact { compact_mix_w(phone_page_w(ui, grid)) } else { grid.tile(per) };
    let card_h = w + cards::ALBUM_TEXT_H;
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), HEADER_H + HEADER_GAP + card_h), Sense::hover());
    if live && !ui.clip_rect().expand2(vec2(0.0, 240.0)).intersects(rect) {
        return None;
    }
    let mut nav = None;
    entering(ui, rect, n, shelf_id, |ui| {
        section_header(ui, grid, rect, title, None);
        let top = rect.top() + HEADER_H + HEADER_GAP;
        let mut draw_artist = |ui: &mut Ui, i: usize, cell: Rect| {
            let a = &artists[i];
            let sub = widgets::artist_caption(a);
            let sub = if sub.is_empty() { widgets::artist_kind(a) } else { sub };
            let o = cards::artist(ui, cell, a, &sub, (shelf_id, i));
            if o.play {
                out.push(Command::PlayArtist { id: a.id, shuffle: false });
            } else if o.clicked {
                nav = Some(Route::Artist(a.id));
            }
        };
        if compact {
            compact_row(ui, grid, top, shelf_id, w, card_h, COMPACT_MIX_GAP, artists.len(), 8, live, |ui, i, cell| {
                draw_artist(ui, i, cell);
            });
        } else {
            let at = row::Row {
                name: shelf_id,
                top,
                card_h,
                arrows_at: w / 2.0,
                per,
                n: artists.len(),
                live,
                bleed: 0.0,
            };
            row::show(ui, grid, at, |ui, i, cell| {
                draw_artist(ui, i, cell);
            });
        }
    });
    nav
}

// ---- Empty.

#[cfg(test)]
mod tests;

/// The second line of a song of «Слушать снова»: its artists, then its
/// album, each a link to its page (as in a track row).
fn again_line(t: &TrackRow) -> (String, Vec<std::ops::Range<usize>>, Vec<Route>) {
    let mut line = t.artist.clone();
    let (mut links, mut routes) = crate::screens::artist_links::library_spans(&t.artists, &t.artist);
    if let Some(a) = &t.album {
        let at = crate::screens::artist_links::append_source(&mut line, a);
        if let Some(r) = t.release_id {
            links.push(at);
            routes.push(Route::Release(r));
        }
    }
    (line, links, routes)
}

/// [`again_line`] of a song of the services («Новое для тебя»): its album
/// opens in the service.
fn new_line(t: &StreamTrackRow) -> (String, Vec<std::ops::Range<usize>>, Vec<Route>) {
    let mut line = t.artist.clone();
    let (mut links, mut routes) = crate::screens::artist_links::stream_spans(&t.artists, &t.artist);
    if let Some(a) = &t.album {
        let at = crate::screens::artist_links::append_source(&mut line, a);
        if let Some(id) = &t.album_id {
            links.push(at);
            routes.push(Route::Stream(StreamPage::Album(id.clone())));
        }
    }
    (line, links, routes)
}
