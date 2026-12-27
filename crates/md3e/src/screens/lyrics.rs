//! Honest syllable fill, word lift and sustained notes; line timing only focuses.
//! Both reading scales share frozen wrapping, scrolling and source selection.

use std::sync::Arc;
use std::time::Duration;

use egui::{Align2, Color32, Galley, Rect, Sense, Ui, pos2, text::LayoutJob, vec2};
use nikgob_motion::Spring;
use nikgob_view::{Command, LyricLine, LyricsSync, Prefs, Status, ViewState};

use super::lyrics_front::{self, Ease, Piece, Run};
use super::stage::{Part, Stage};
use crate::{
    Theme, TypeStyle,
    components::{Size, anim},
};

mod fade;
mod interlude;
mod layout;
mod preview;
mod timing;
#[cfg(test)]
mod tests;

use fade::*;
use interlude::*;
use layout::*;
use timing::*;

pub(crate) use preview::{countdown_preview, edges_preview, gap_preview, made_preview, preview, preview_at, tile_preview};

/// Both views share timing and wrapping; only their reading scale differs.
#[derive(Clone, Copy)]
struct Sizes {
    big: f32,
    small: f32,
    sub: f32,
    gap: f32,
    anchor: f32,
}

const PANE: Sizes = Sizes { big: 26.0, small: 20.0, sub: 15.0, gap: 18.0, anchor: 0.38 };
const PHONE: Sizes = Sizes { big: 29.0, small: 21.0, sub: 15.0, gap: 22.0, anchor: 0.36 };
const MEGA: Sizes = Sizes { big: 44.0, small: 32.0, sub: 20.0, gap: 28.0, anchor: 0.4 };
/// How bright the not-yet-sung part of the current line gets at most.
const UNSUNG: f32 = 0.45;
/// Background vocals, relative to a main line.
const BG_SCALE: f32 = 0.72;

fn style_at(size: f32) -> TypeStyle {
    TypeStyle::new(size, (size * 1.28).round(), 600, 0.0)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Style {
    Karaoke,
    Focus,
    /// Each letter (or word) rises and lights up as it is sung.
    Wave,
}

/// What an animation goes over («Шаг подсветки»): what the light's front
/// keeps time by ([`Front`]) and what lights or jumps together.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum By {
    /// The letters of each timed piece, by their weights: a held vowel
    /// draws out.
    Letters,
    /// The timed pieces: the syllables of a text timed by syllables (the
    /// words of one timed by words), each crossed evenly over its own time.
    /// Under Focus a piece lights whole as it starts; in the wave its
    /// letters light across it, and the word rises with its syllables.
    Syllables,
    /// Whole written words (each part of a hyphenated one), each crossed
    /// evenly from its first sound to its last; outside karaoke the
    /// syllables of one light (and jump) together.
    Words,
}

/// An animation and what it goes over.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Look {
    style: Style,
    by: By,
}

impl Look {
    /// The look the settings ask for, whatever timing the text has.
    fn of(prefs: &Prefs) -> Self {
        let style = match prefs.lyrics_style {
            1 => Style::Focus,
            // 3 is the old «По словам» (moved once at start).
            2 | 3 => Style::Wave,
            _ => Style::Karaoke,
        };
        let by = match prefs.lyrics_unit {
            _ if prefs.lyrics_style == 3 => By::Words,
            nikgob_view::LYRICS_BY_LETTERS => By::Letters,
            nikgob_view::LYRICS_BY_WORDS => By::Words,
            _ => By::Syllables,
        };
        Look { style, by }
    }

    fn words(self) -> bool {
        self.by == By::Words
    }
}

/// Both views share timing and scrolling; true opens the lyrics settings.
/// The lyrics take the whole area given (less the mega view's control row):
/// the soft bands, or the plain fade with them off, lie inside it.
pub fn show(ui: &mut Ui, state: &ViewState, bass: f32, mega: bool, out: &mut Vec<Command>) -> bool {
    show_on(ui, state, bass, mega, &Stage::REAL, out)
}

/// The scale boost of the phone's fullscreen lyrics. Only the two resting
/// scales (1.0 and this) may ever reach the font atlas: an animated
/// in-between value would rasterize a new font size into it on every frame.
pub const PHONE_FULLSCREEN_SCALE: f32 = 1.14;

/// Phone lyrics view: clean canvas without the desktop source bar (sources and
/// settings live in the mobile `•••` sheet) and optional fullscreen scale boost.
pub fn show_phone(ui: &mut Ui, state: &ViewState, bass: f32, extra_scale: f32, out: &mut Vec<Command>) {
    // Snap to a resting scale: the smooth fullscreen transition comes from
    // the animated layout bounds, not from fractional font sizes.
    let extra_scale = if extra_scale > (1.0 + PHONE_FULLSCREEN_SCALE) * 0.5 { PHONE_FULLSCREEN_SCALE } else { 1.0 };
    let _ = show_on_scaled(ui, state, bass, false, extra_scale, &Stage::REAL, out);
}

/// [`show`] for the real view or the settings' stage ([`Stage`]): the copy
/// reads no pointer (its scene's hand scrolls it), asks for frames only
/// while it moves and notes where its line, its pause indicator, its
/// column and its soft bands are.
pub fn show_on(ui: &mut Ui, state: &ViewState, bass: f32, mega: bool, stage: &Stage, out: &mut Vec<Command>) -> bool {
    show_on_scaled(ui, state, bass, mega, 1.0, stage, out)
}

fn show_on_scaled(
    ui: &mut Ui,
    state: &ViewState,
    bass: f32,
    mega: bool,
    extra_scale: f32,
    stage: &Stage,
    out: &mut Vec<Command>,
) -> bool {
    let look = style_for(&state.prefs, &state.lyrics.lines);
    let phone = !mega && crate::is_phone(ui.ctx());
    let size = vec2(ui.available_width(), ui.available_height().max(80.0));
    let full = Rect::from_min_size(ui.cursor().min, size);
    ui.allocate_rect(full, Sense::hover());
    // Desktop mega mode keeps the lyrics control in a row under the lyrics;
    // phone keeps the canvas clean and puts sources/settings in its `•••` sheet.
    let (live, row) = if mega {
        let h = if stage.live {
            super::lyrics_ui::control_height(ui, full.width(), state)
        } else {
            Size::Xs.height()
        };
        control_row_sized(full, h)
    } else {
        (full, None)
    };
    if (mega || phone) && state.lyrics.lines.is_empty() {
        let left = plain(ui, live, state, phone, extra_scale);
        return stage.live && row.is_some_and(|r| control_in(ui, r, left, state, out));
    }
    let resp = ui.interact(live, ui.id().with("lyrics-live"), Sense::click_and_drag());
    let mut sizes = if mega { MEGA } else if phone { PHONE } else { PANE };
    let scale = state.prefs.lyrics_scale.clamp(0.8, 1.4) * extra_scale;
    sizes.big *= scale;
    sizes.small *= scale;
    sizes.sub *= scale;
    sizes.gap *= scale;
    paint(ui, live, &resp, state, &state.lyrics.lines, look, bass, sizes, mega, stage, out);
    // On the stage the control keeps its row but is not drawn: it notes
    // itself app-wide (for its menu and the screenshot runs).
    let Some(row) = row.filter(|_| stage.live) else { return false };
    let left = ui.ctx().data(|d| d.get_temp::<f32>(ui.id().with("lyrics-view").with("text-left")));
    control_in(ui, row, Some(left.unwrap_or(live.left() + 12.0)), state, out)
}

/// Air between the lyrics and the control's row under them.
const CONTROL_GAP: f32 = 12.0;

/// `area` less the control's row at its bottom (and the air above it),
/// and that row.
#[cfg(test)]
fn control_row(area: Rect) -> (Rect, Option<Rect>) {
    control_row_sized(area, Size::Xs.height())
}

fn control_row_sized(area: Rect, h: f32) -> (Rect, Option<Rect>) {
    let row = Rect::from_min_max(pos2(area.left(), area.bottom() - h), area.max);
    let lyrics = Rect::from_min_max(area.min, pos2(area.right(), (row.top() - CONTROL_GAP).max(area.top())));
    (lyrics, Some(row))
}

/// The lyrics control in its row under the lyrics, its left edge in line
/// with the text's (`left`, else centred). True opens the lyrics settings.
fn control_in(ui: &mut Ui, row: Rect, left: Option<f32>, state: &ViewState, out: &mut Vec<Command>) -> bool {
    let mut cui = ui.new_child(egui::UiBuilder::new().max_rect(row).id_salt("lyrics-control-edge"));
    super::lyrics_ui::control(&mut cui, state, left, out)
}

/// How `lines` are drawn: the look the settings ask for over real times
/// (syllables or words), or [`CALM`] (whole-line Focus) on line-synced
/// tracks when «Если нет времени слов» is set to «Спокойный Фокус».
fn style_for(prefs: &Prefs, lines: &[LyricLine]) -> Look {
    let look = Look::of(prefs);
    let guessed = LyricsSync::of(lines) == Some(LyricsSync::Line);
    if prefs.wave_syllables_only && guessed {
        return CALM;
    }
    look
}

/// The calm Focus: the line being sung becomes bright as a whole.
const CALM: Look = Look { style: Style::Focus, by: By::Letters };

/// Smooth touch kinetic fling state for manual lyrics scrolling.
#[derive(Clone, Copy, Debug, Default)]
struct LyricsFling {
    /// Smoothed pointer Y velocity during an active drag (dp/s).
    vel: f32,
    /// Active post-release coasting velocity (dp/s).
    coast: f32,
    /// Frame timestamp of the previous fling update.
    last_t: f64,
    /// Timestamp when the pointer last actually moved during a drag.
    last_move_t: f64,
}

/// Centers each individual row of a multi-row galley horizontally within its
/// overall width so wrapped lines stay balanced when center-aligned. When
/// `snap_ppp` is `Some(ppp)` (line at rest), per-row offsets snap to whole
/// physical pixels so resting glyphs stay razor-sharp.
fn center_galley_rows(g: &Arc<Galley>, snap_ppp: Option<f32>) -> Arc<Galley> {
    center_galley_rows_blended(g, snap_ppp.unwrap_or(1.0), if snap_ppp.is_some() { 1.0 } else { 0.0 })
}

/// Like [`center_galley_rows`], blending per-row offsets toward whole physical
/// pixels by `snap_k` (0..1) so settling into rest never snaps on one frame.
fn center_galley_rows_blended(g: &Arc<Galley>, ppp: f32, snap_k: f32) -> Arc<Galley> {
    if g.rows.len() <= 1 {
        return g.clone();
    }
    let w = g.size().x;
    let mut out = (**g).clone();
    let mut bounds = Rect::NOTHING;
    for placed in &mut out.rows {
        let raw_dx = ((w - placed.row.size.x) * 0.5).max(0.0);
        let dx = if snap_k > 0.0 {
            let snapped = (raw_dx * ppp).round() / ppp;
            raw_dx + (snapped - raw_dx) * snap_k
        } else {
            raw_dx
        };
        if dx > 0.01 {
            placed.pos.x += dx;
        }
        bounds = bounds.union(placed.row.visuals.mesh_bounds.translate(placed.pos.to_vec2()));
    }
    if bounds.is_positive() {
        out.mesh_bounds = bounds;
    }
    Arc::new(out)
}


/// Paints `lines` over `rect` (the view, clipped there; the soft bands
/// reach its edges), which `resp` takes the pointer over.
#[allow(clippy::too_many_arguments)]
fn paint(
    ui: &Ui,
    rect: Rect,
    resp: &egui::Response,
    state: &ViewState,
    lines: &[LyricLine],
    look: Look,
    bass: f32,
    sizes: Sizes,
    mega: bool,
    stage: &Stage,
    out: &mut Vec<Command>,
) {
    let _p = crate::prof::scope("lyrics");
    let ctx = ui.ctx().clone();
    let theme = Theme::get(&ctx);
    let s = theme.scheme;
    let id = ui.id().with("lyrics-view");
    let display = cached_display(&ctx, id.with("display"), state.lyrics.track, lines);
    let items: &[DisplayLine] = &display.items;
    if items.is_empty() {
        return;
    }
    let painter = ui.painter_at(rect);
    let now = anim::now(&ctx);
    let playing = state.player.status == Status::Playing;
    // The stage's copy plays a scene's own time, which runs as the scene
    // says: it is taken as it is.
    let heard = if stage.is_copy() { state.player.position_now() } else { clock(&ctx, id.with("clock"), &state.player, now, playing) };
    let pos = steady(&ctx, id.with("steady"), led(heard, state.prefs.lyrics_lead), playing);
    // Text is put on whole pixels where it rests and between them while it
    // moves ([`afloat`]).
    let ppp = painter.pixels_per_point();
    let to_px = |v: f32| (v * ppp).round() / ppp;
    // Each item's motion (its place, focus, wait) is kept under its slot,
    // which stays with the same line when the text is swapped for the same
    // song's (timing made, another source), so nothing moves or dims then.
    // A wait new to a swapped text opens from folded instead of popping
    // open; the first frame of the view shows its state as it is.
    let (slots_state, swapped) = slots(&ctx, id.with("slots"), &display.keys);
    let slot_of: &[u64] = &slots_state.slots;
    let first_frame = swapped.is_none();
    // When the text's timing turns from line times only to real times or
    // back (made timing arrives, «По строкам» picked), the calm Focus and
    // the chosen look fade into each other instead of swapping at once.
    let (look_was, look_mix) = look_change(&ctx, id.with("look"), look, now);

    // Waiting owns the anchor during a break; otherwise follow the last
    // main line. Background voices light up independently while sung. A
    // clicked line is the current one from the click on, while its seek
    // comes back.
    let back = Duration::from_secs_f32((-state.prefs.lyrics_lead.clamp(-0.5, 0.5)).max(0.0));
    let jump_id = id.with("jump");
    let by_pos = current_item(lines, items, pos);
    let (cur, jump) = with_jump(ctx.data(|d| d.get_temp::<Jump>(jump_id)), lines, items, by_pos, pos, back, now);
    match jump {
        Some(j) => {
            ctx.data_mut(|d| d.insert_temp(jump_id, j));
            // Let go of it at the latest when it times out.
            stage.repaint_after(&ctx, Duration::from_secs_f64((j.at + JUMP_HOLD - now).max(0.0) + 0.01));
        }
        None => ctx.data_mut(|d| d.remove::<Jump>(jump_id)),
    }
    // While a click holds its line, everything is painted where the seek
    // will land (its point, with the lead): the clicked line starts as it
    // will go on and the old one keeps its state as it fades, instead of a
    // frame or more of the old position's singing on the new line. Once
    // the seek is back and the painted position is only coming up to its
    // point (a lead behind the sound), it is followed.
    let pos = jump_pos(jump, pos, back, state.prefs.lyrics_lead);
    let ci = cur.unwrap_or(0);
    let active = |i: usize| {
        let l = &lines[i];
        if l.background {
            l.start <= pos && pos < l.end.unwrap_or(l.start + Duration::from_secs(5))
        } else {
            cur.is_some_and(|ci| items[ci] == DisplayLine::Line(i))
        }
    };
    // Slots are laid out at the big size, so nothing moves when a line
    // grows; the drawn size flows inside its slot.
    let wrap = (rect.width() - 24.0).clamp(1.0, 900.0);
    let sub_layout = |line_idx: usize, text: &str| -> Arc<Galley> {
        cached_sub_galley(&painter, id.with(("sub-g", line_idx)), text, wrap, sizes.sub)
    };
    let scale = |l: &LyricLine| if l.background { BG_SCALE } else { 1.0 };
    let breaks_batch = cached_breaks_batch(&painter, id, display.fingerprint, lines, wrap, sizes.big, scale);
    let breaks: &[Arc<Breaks>] = &breaks_batch.breaks;
    let slots: Vec<(f32, f32)> = items
        .iter()
        .map(|item| {
            let DisplayLine::Line(i) = *item else {
                return (wait_height(&state.prefs) * sizes.big / PANE.big, 0.0);
            };
            let l = &lines[i];
            let main = breaks[i].height;
            let extra = sub(l).map_or(0.0, |t| sub_layout(i, t).size().y + 4.0);
            (main, extra)
        })
        .collect();
    // Mega mode: a song of short lines would hug the column's left edge
    // and leave most of it empty, so the block moves towards the middle.
    let (block, block_resting) = if mega {
        let widest = lines
            .iter()
            .enumerate()
            .map(|(i, l)| breaks[i].width.max(sub(l).map_or(0.0, |t| sub_layout(i, t).size().x)))
            .fold(0.0, f32::max);
        // Another text moves the block to its new place on the spatial
        // spring instead of jumping there; a resize (another wrap) moves
        // it at once, with the view.
        let (widest_id, wrap_id) = (id.with("widest"), id.with("widest-wrap"));
        if ctx.data(|d| d.get_temp::<f32>(wrap_id)) != Some(wrap) {
            anim::snap_f32(&ctx, widest_id, widest);
            ctx.data_mut(|d| d.insert_temp(wrap_id, wrap));
        }
        // Its overshoot is kept, so it settles instead of stopping dead
        // at the full width.
        let b = anim::f32(&ctx, widest_id, widest, BLOCK).clamp(0.0, wrap * 1.1);
        (b, (b - widest).abs() < 0.05)
    } else {
        (wrap, true)
    };
    let left_raw = rect.left() + 12.0 + (wrap - block) * 0.5;
    let left = if block_resting { to_px(left_raw) } else { left_raw };
    // The control on the lyrics' bottom edge lines up with the text.
    ctx.data_mut(|d| d.insert_temp(id.with("text-left"), left));
    let wrap = block;
    let gap = sizes.gap;
    let mut tops = Vec::with_capacity(slots.len());
    let mut rooms = Vec::with_capacity(slots.len());
    let mut y = 0.0;
    for (i, (h, extra)) in slots.iter().enumerate() {
        // Background vocals hug the line they belong to.
        if matches!(items[i], DisplayLine::Line(j) if lines[j].background) && i > 0 {
            y -= to_px(gap * 0.6);
        }
        tops.push(y);
        // A wait only takes room while it is happening: it unfolds when it
        // starts and folds away when the singing comes back; one new to a
        // swapped text that is happening already unfolds too (its spring
        // would start where it goes).
        if !first_frame && matches!(items[i], DisplayLine::Interlude { .. }) {
            anim::fraction_starts_at(&ctx, id.with(("wait-room", slot_of[i])), 0.0);
        }
        let keep = match items[i] {
            // On Material's expressive spatial spring: the lines part (and
            // close again) in one soft move, its small overshoot and all
            // (cut off at open and at folded, the lines stopped dead there
            // instead of settling).
            DisplayLine::Interlude { .. } => anim::fraction(
                &ctx,
                id.with(("wait-room", slot_of[i])),
                if cur == Some(i) { 1.0 } else { 0.0 },
                if theme.reduced_motion { WAIT_ROOM.without_bounce() } else { WAIT_ROOM },
            )
            .clamp(-ROOM_OVERSHOOT, 1.0 + ROOM_OVERSHOOT),
            DisplayLine::Line(_) => 1.0,
        };
        // Whole pixels from one item to the next, so with the text at rest
        // every line lies on them; a wait's room moves between them.
        y += to_px(h + extra + gap) * keep;
        // The wait itself (its ring, highlight and pointer) takes the room
        // it has, within its slot.
        rooms.push(keep.clamp(0.0, 1.0));
    }

    // Where the current line rests: at its share of the whole view, with the
    // soft edges always clear of the top band.
    let soft = Soft::of(&state.prefs).text(sizes.small * 1.28 + sizes.gap, sizes.small);
    // The soft edges fade the text over a band at the top and the bottom
    // of what is seen of the view (a view taller than its clip, as in the
    // settings' scene, was cut off by the clip before its band came); the
    // middle stays sharp and no line inside the view is left out.
    let seen = rect.intersect(painter.clip_rect());
    let seen = if seen.is_positive() { seen } else { rect };
    let fade = state.prefs.lyrics_soft_edges.then(|| Fade::of(seen, soft));
    if stage.is_copy() {
        let band = if state.prefs.lyrics_soft_edges { soft.band(seen) } else { 72.0 };
        stage.part(&ctx, Part::LyricsColumn, Rect::from_x_y_ranges(left - 12.0..=left + wrap + 12.0, seen.y_range()));
        stage.part(&ctx, Part::LyricsEdges, Rect::from_min_max(seen.min, pos2(seen.right(), seen.top() + band)));
        stage.part(&ctx, Part::LyricsEdges, Rect::from_min_max(pos2(seen.left(), seen.bottom() - band), seen.max));
    }
    let anchor = rest_at(rect, sizes.anchor, state.prefs.lyrics_soft_edges.then_some(soft), slots[ci].0 * 0.5, sizes.big * 0.4);
    let follow = tops[ci] + slots[ci].0 * 0.5 - anchor;

    // Keep the user's offset, then ease it back over half a second.
    let manual_id = id.with("manual");
    let fling_id = id.with("fling");
    let dragged = stage.live && resp.dragged();
    let mut coasting = false;
    let mut fling = if stage.live {
        ctx.data(|d| d.get_temp::<LyricsFling>(fling_id)).unwrap_or_default()
    } else {
        LyricsFling::default()
    };
    let mut dy = if !stage.live {
        // The stage's scene scrolls it, not the pointer.
        stage.hand
    } else {
        if resp.is_pointer_button_down_on() && ctx.input(|i| i.pointer.primary_pressed()) {
            fling.coast = 0.0;
            fling.vel = 0.0;
            fling.last_t = now;
            fling.last_move_t = now;
        }
        if dragged {
            let raw_dy = ctx.input(|i| i.pointer.delta().y);
            let dt = ((now - fling.last_t) as f32).clamp(1.0 / 240.0, 0.05);
            if raw_dy.abs() > 0.01 {
                let inst_v = (raw_dy / dt).clamp(-4500.0, 4500.0);
                fling.vel = if fling.vel == 0.0 || now - fling.last_move_t > 0.08 {
                    inst_v
                } else {
                    fling.vel * 0.45 + inst_v * 0.55
                };
                fling.last_move_t = now;
            } else if now - fling.last_move_t > 0.05 {
                fling.vel = 0.0;
            }
            fling.coast = 0.0;
            fling.last_t = now;
            raw_dy
        } else if resp.drag_stopped() {
            let fresh = now - fling.last_move_t <= 0.08;
            fling.coast = if fresh && fling.vel.abs() >= 60.0 { fling.vel } else { 0.0 };
            fling.vel = 0.0;
            fling.last_t = now;
            0.0
        } else if fling.coast.abs() >= 8.0 {
            const FRICTION: f32 = 4.2;
            let dt = ((now - fling.last_t) as f32).clamp(1.0 / 240.0, 0.05);
            let decay = (-FRICTION * dt).exp();
            let coast_dy = fling.coast * (1.0 - decay) / FRICTION;
            fling.coast *= decay;
            if fling.coast.abs() < 8.0 {
                fling.coast = 0.0;
            }
            fling.last_t = now;
            coasting = true;
            coast_dy
        } else {
            fling.coast = 0.0;
            0.0
        }
    };
    let mut wheel_hovered = false;
    let mut raw_line_dy = 0.0_f32;
    if stage.live && resp.hovered() {
        wheel_hovered = true;
        // Take unsmoothed mouse-wheel notches directly into our own `HAND`
        // spring so lyrics never double-smooth, while keeping touchpad `Point`
        // deltas from `smooth_scroll_delta.y`.
        raw_line_dy = crate::scroll_wheel::take_y_for_spring(&ctx);
        let smooth_dy = ctx.input(|i| i.smooth_scroll_delta.y);
        let wheel_dy = raw_line_dy + smooth_dy;
        if wheel_dy.abs() > 0.01 {
            fling.coast = 0.0;
            crate::report_scroll_delta(&ctx, wheel_dy);
        }
        dy += wheel_dy;
    }
    // Scrolling stops at the text's ends: the first line (or wait) with
    // room or the last one at the anchor, never into empty space.
    let centre = |i: usize| tops[i] + slots[i].0 * 0.5;
    let first = rooms.iter().position(|r| *r >= ROOMLESS).unwrap_or(0);
    let last = tops.len().saturating_sub(1);
    let prev_manual = ctx.data(|d| d.get_temp::<Manual>(manual_id)).unwrap_or_default();
    let manual = prev_manual.step(
        follow,
        dy,
        now,
        f64::from(state.prefs.lyrics_return_s.max(0.0)),
        (centre(first) - centre(ci), centre(last) - centre(ci)),
    );
    let manual_on = manual.on(now);
    let applied = manual.offset - prev_manual.offset;
    if wheel_hovered {
        if applied.abs() > 0.01 || manual_on || mega || crate::is_phone(&ctx) {
            ctx.input_mut(|i| i.smooth_scroll_delta.y = 0.0);
        } else if raw_line_dy.abs() > 0.01 {
            // Clamped at top/bottom edge on non-mega desktop page: pass the
            // unconsumed wheel notch out to the enclosing page scroll area.
            crate::scroll_wheel::impulse_y(&ctx, raw_line_dy);
        }
    }
    if coasting && applied.abs() < 0.05 {
        fling.coast = 0.0;
    }
    if stage.live {
        ctx.data_mut(|d| d.insert_temp(fling_id, fling));
    }
    ctx.data_mut(|d| d.insert_temp(manual_id, manual));
    if dy != 0.0 || fling.coast.abs() >= 8.0 {
        stage.repaint(&ctx);
    } else if manual_on {
        stage.repaint_after(&ctx, Duration::from_secs_f64((manual.until - now).max(0.0)));
    } else if manual.offset != 0.0 && now < manual.until + 0.5 {
        stage.repaint(&ctx);
    }
    let scroll = follow + manual.shift(now);
    // While directly dragging or coasting by touch, shift the spring by the
    // exact applied delta so scrolling tracks 1:1 without elastic lag.
    if (dragged || coasting) && applied.abs() > 1e-4 {
        if state.prefs.lyrics_cascade {
            for i in 0..items.len() {
                anim::shift_f32(&ctx, id.with(("y", slot_of[i])), -applied);
            }
        } else {
            anim::shift_f32(&ctx, id.with("scroll"), applied);
        }
    }
    // A text swapped for another (the same song's from another source,
    // timing made, a wait more or less) is laid out anew at once: the
    // text's spring is moved by as much as the line it was on moved, so
    // that line stays where it is and only the rest of the way is
    // animated, instead of the whole text jumping there and drifting back.
    let held_id = id.with("held");
    if swapped == Some(true)
        && !state.prefs.lyrics_cascade
        && !manual_on
        && let Some(moved) = held_moved(ctx.data(|d| d.get_temp::<(u64, f32)>(held_id)), slot_of, &tops)
    {
        anim::shift_f32(&ctx, id.with("scroll"), moved);
    }
    ctx.data_mut(|d| d.insert_temp(held_id, (slot_of[ci], tops[ci])));
    // When the view moves or resizes (the window, the layout's span, a card
    // that rises in), the text goes with it at once, kept at its share of
    // the height: the springs are moved with their frame instead of chasing
    // it, so only the text's own moves are animated.
    let frame = (rect.top(), rect.height() * sizes.anchor);
    let frame_id = id.with("frame");
    if let Some(was) = ctx.data(|d| d.get_temp::<(f32, f32)>(frame_id))
        && was != frame
    {
        let (top, anchor) = (frame.0 - was.0, frame.1 - was.1);
        if state.prefs.lyrics_cascade {
            for i in 0..items.len() {
                anim::shift_f32(&ctx, id.with(("y", slot_of[i])), top + anchor);
            }
        } else {
            anim::shift_f32(&ctx, id.with("scroll"), -anchor);
        }
    }
    ctx.data_mut(|d| d.insert_temp(frame_id, frame));

    // While actively scrolling by hand, track sub-pixel without quantization
    // (afloat keeps motion smooth); once settled (even during the manual hold
    // period) target whole physical pixels so lyrics rest razor-sharp.
    let manual_moving = dragged || coasting || dy.abs() > 1e-4;
    let snap_scroll = !manual_on || !manual_moving;
    let together = if !state.prefs.lyrics_cascade {
        let target = if snap_scroll { rect.top() - to_px(rect.top() - scroll) } else { scroll };
        anim::f32(&ctx, id.with("scroll"), target, if manual_on { HAND } else { FOLLOW })
    } else { scroll };

    // Where each item is drawn this frame. In cascade mode, skip spring work
    // for far off-screen lines during manual scrolling to keep long songs silky.
    let margin = rect.height().max(400.0) * 1.5;
    let ys: Vec<f32> = (0..items.len())
        .map(|i| {
            let far = (i as i32 - ci as i32).unsigned_abs().min(8) as f32;
            if state.prefs.lyrics_cascade {
                let raw_y = rect.top() + tops[i] - scroll;
                let target_y = if snap_scroll { to_px(raw_y) } else { raw_y };
                if manual_on && (raw_y + slots[i].0 < rect.top() - margin || raw_y > rect.bottom() + margin) {
                    anim::snap_f32(&ctx, id.with(("y", slot_of[i])), target_y);
                    target_y
                } else {
                    let spring = if manual_on { HAND } else { follow_spring(far) };
                    anim::f32(&ctx, id.with(("y", slot_of[i])), target_y, spring)
                }
            } else {
                rect.top() + tops[i] - together
            }
        })
        .collect();
    // How far each item is from the current one, eased with the focus as
    // the current line changes: the lines' resting brightness follows it,
    // where every other line stepped brighter or dimmer at once the frame
    // the next line came in, right as the lines began to move. Far off-screen
    // lines snap directly so long songs don't touch hundreds of springs/frame.
    let aways: Vec<f32> = (0..items.len())
        .map(|i| {
            let target = (i as f32 - ci as f32).clamp(-9.0, 9.0);
            let near = i.abs_diff(ci) <= 14
                || (ys[i] + slots[i].0 + slots[i].1 >= rect.top() - 180.0 && ys[i] <= rect.bottom() + 180.0);
            if near {
                anim::f32(&ctx, id.with(("away", slot_of[i])), target, AWAY)
            } else {
                anim::snap_f32(&ctx, id.with(("away", slot_of[i])), target);
                target
            }
        })
        .collect();
    let shown = |i: usize| {
        let (slot_h, extra) = slots[i];
        !(ys[i] + slot_h + extra < rect.top() - 60.0 || ys[i] > rect.bottom() + 60.0)
    };
    // One item at most is under the pointer: a folded wait has no room to
    // be hovered in, an unfolding one only the room it has.
    let item_at = |p: Option<egui::Pos2>| {
        p.filter(|p| (left - 8.0..=left + wrap + 8.0).contains(&p.x)).and_then(|p| {
            let hits: Vec<_> = (0..items.len())
                .map(|i| shown(i).then(|| (ys[i], (slots[i].0 + slots[i].1) * rooms[i], rooms[i])))
                .collect();
            hit_target(&hits, p.y, gap * 0.5)
        })
    };
    // Lines further from the current one are a little out of focus
    // ([`Haze::far`]), by how far they are as eased: with the soft edges,
    // unless motion is reduced. Reading through the text by hand clears
    // them all, quickly, and they soften again once it is back.
    let far_soft = fade.is_some() && !theme.reduced_motion;
    let reading = manual_on || manual.shift(now).abs() > 0.5;
    let inspect = if far_soft {
        let spring = if reading { nikgob_motion::tokens::DEFAULT_EFFECTS } else { nikgob_motion::tokens::SLOW_EFFECTS };
        anim::fraction(&ctx, id.with("inspect"), if reading { 1.0 } else { 0.0 }, spring).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let target = if crate::suppress_hover(&ctx) { None } else { item_at(resp.hover_pos()) };
    // A tap on a touch screen ends with the pointer gone, so nothing is
    // hovered in the frame of its click: the click is placed where it was.
    let clicked = if stage.live && resp.clicked() { item_at(resp.interact_pointer_pos().or(resp.hover_pos())) } else { None };
    for (i, item) in items.iter().enumerate() {
        let y = ys[i];
        let (slot_h, extra) = slots[i];
        let room = rooms[i];
        if !shown(i) || room < ROOMLESS {
            continue;
        }
        let is_cur = match *item {
            DisplayLine::Line(j) => active(j),
            DisplayLine::Interlude { .. } => cur == Some(i),
        };
        // 0 → 1 as the line becomes the current one, and back.
        let focus = anim::fraction(
            &ctx,
            id.with(("focus", slot_of[i])),
            if is_cur { 1.0 } else { 0.0 },
            Spring::new(1.0, 170.0),
        )
        .clamp(0.0, 1.0);
        let duet = match *item {
            DisplayLine::Line(j) => lines[j].duet,
            DisplayLine::Interlude { duet, .. } => duet,
        };
        let center_align = state.prefs.lyrics_align_center;
        // The second voice of a duet sings from the other side (unless center-aligned).
        let side = |w: f32| {
            if center_align {
                left + (wrap - w).max(0.0) * 0.5
            } else if duet {
                left + (wrap - w).max(0.0)
            } else {
                left
            }
        };
        // Towards the edges the text fades out. With the soft edges its
        // colour thins by height where it is drawn ([`fade_galley`]), so
        // `edge` leaves the line whole; without them the line fades as one.
        let edge = match fade {
            Some(_) => 1.0,
            None => ((y + slot_h - seen.top()) / 72.0).min((seen.bottom() - y) / 72.0).clamp(0.0, 1.0),
        };
        // What has no height of its own to fade over (the hover's layer, a
        // wait's ring) takes the fade at its middle.
        let whole = fade.map_or(edge, |f| f.at(y + (slot_h + extra) * room * 0.5));
        // A wait that is unfolding or folding has only part of its slot:
        // its highlight and ring take that part and fade with it.
        let slot = Rect::from_min_size(pos2(left, y), vec2(wrap, (slot_h + extra) * room));
        // The hover's state layer fades in and out like any M3 one.
        let hover = anim::fraction_from_rest(
            &ctx,
            id.with(("hover", slot_of[i])),
            0.0,
            if target == Some(i) { 1.0 } else { 0.0 },
            nikgob_motion::tokens::FAST_EFFECTS,
        )
        .clamp(0.0, 1.0);
        if hover > 0.001 {
            // With the text, off the pixel grid: snapped, it would shake
            // against the line as the lines glide.
            crate::components::paint::container_smooth(
                &painter,
                slot.expand2(vec2(10.0, 6.0 * room)),
                crate::components::paint::Radii::all(14.0),
                s.on_surface.gamma_multiply(0.06 * whole * room * hover),
                egui::Stroke::NONE,
            );
        }
        let DisplayLine::Line(j) = *item else {
            if let DisplayLine::Interlude { start, end, .. } = *item {
                let steady_k = sizes.big / PANE.big * state.prefs.lyrics_gap_size.clamp(0.8, 1.5);
                let k = steady_k * room;
                let line = Rect::from_min_size(pos2(side(56.0 * k), y), vec2(56.0 * k, slot_h * room));
                if is_cur {
                    stage.part(&ctx, Part::LyricsPause, line);
                }
                // Never over its neighbours, wherever their springs are.
                let above = if i > 0 { ys[i - 1] + slots[i - 1].0 + slots[i - 1].1 } else { f32::NEG_INFINITY };
                let below = ys.get(i + 1).copied().unwrap_or(f32::INFINITY);
                let room_rect = Rect::from_x_y_ranges(
                    rect.x_range(),
                    (y - gap * 0.5 * room).max(above)..=(y + (slot_h + gap * 0.5) * room).min(below),
                );
                let clipped = painter.with_clip_rect(room_rect.intersect(painter.clip_rect()));
                // The ring comes once its room has begun to open, and goes
                // before the room closes (see [`waiting`]).
                let appear = anim::fraction(
                    &ctx,
                    id.with(("wait-ring", slot_of[i])),
                    if is_cur && room > 0.3 { 1.0 } else { 0.0 },
                    if theme.reduced_motion { WAIT_RING.without_bounce() } else { WAIT_RING },
                )
                .max(0.0);
                waiting(&clipped, line, k, steady_k, start, end, pos, appear, playing, bass, whole, &state.prefs);
            }
            continue;
        };
        let l = &lines[j];
        let rest_sizes = (sizes.small * scale(l), sizes.big * scale(l));
        let size = rest_sizes.0 + (rest_sizes.1 - rest_sizes.0) * focus;
        let galleys = cached_line_galleys(&painter, id.with(("line-g", slot_of[i])), &breaks[j].forced, rest_sizes.0, rest_sizes.1);
        let (small, big) = (&galleys.small, &galleys.big);
        // Between the two resting sizes the size moves every frame.
        let g = if focus <= 0.0 {
            small.clone()
        } else if focus >= 1.0 {
            big.clone()
        } else {
            moving_layout_between(small, big, rest_sizes, focus)
        };
        // Ease horizontal snapping onto whole physical pixels near rest instead
        // of jumping on the single frame `focus` reaches 0 or 1.
        let snap_k = if block_resting {
            smoothstep((focus - 0.92) / 0.08).max(smoothstep((0.08 - focus) / 0.08))
        } else {
            0.0
        };
        let g = if center_align { center_galley_rows_blended(&g, ppp, snap_k) } else { g };
        // In the middle of its slot: on whole pixels at either resting
        // size and evenly from one to the other, so the line is sharp where
        // it rests and never steps on its way there.
        let inset = |g: &Galley| to_px((slot_h - g.size().y) * 0.5);
        let inset = inset(small) + (inset(big) - inset(small)) * focus;
        let raw_x = side(g.size().x);
        let line_x = raw_x + (to_px(raw_x) - raw_x) * snap_k;
        let line = Rect::from_min_size(pos2(line_x, y + inset), g.size());
        if is_cur && !l.background {
            stage.part(&ctx, Part::LyricsLine, line);
        }
        // Brightness of a line at rest: past lines a bit brighter than the
        // ones to come; focus mode pushes the rest far back (from the look
        // before as the look changes), by how far the line is from the
        // current one as eased ([`AWAY`]).
        let rest_in = |style: Style| rest_brightness(style, aways[i]);
        let mut rest = match look_was {
            Some(was) => rest_in(was.style) + (rest_in(look.style) - rest_in(was.style)) * look_mix,
            None => rest_in(look.style),
        };
        if l.background {
            rest *= 0.8;
        }
        rest = 1.0 - (1.0 - rest) * state.prefs.lyrics_dim.clamp(0.0, 1.0);
        let dim = s.on_surface.gamma_multiply(edge * (rest + (1.0 - rest) * focus * 0.4));
        let lit = s.on_surface.gamma_multiply(edge * if l.background { 0.8 } else { 1.0 });

        if let Some(t) = sub(l) {
            let sg = sub_layout(j, t);
            let sg = if center_align { center_galley_rows(&sg, block_resting.then_some(ppp)) } else { sg };
            let c = crate::lerp_color(dim, lit, focus * 0.6).gamma_multiply(0.8);
            let sx = if block_resting { to_px(side(sg.size().x)) } else { side(sg.size().x) };
            fade_galley(&painter, pos2(sx, y + to_px(slot_h + 4.0)), &sg, c, fade);
        }
        let retire_id = id.with(("retire", slot_of[i]));
        let prev_retire = ctx.data(|d| d.get_temp::<RetireState>(retire_id));
        let retiring_active = prev_retire.is_some_and(RetireState::active_retire);
        if !is_cur && focus < 0.01 && !retiring_active {
            // The line under the pointer is read: sharp again.
            let haze = if far_soft { Haze::far(aways[i], hover.max(inspect).max(focus), size, soft.strength) } else { Haze::NONE };
            fade_galley_with(&painter, line.min, &g, dim, fade, haze);
            continue;
        }
        // A line-synced line is sung at a speaking pace (the source label
        // says «по строкам», so it's not passed off as real timing); real word
        // timings are always kept verbatim so overlapping vocals finish
        // naturally at 1.0× speed.
        let next = (!l.background)
            .then(|| lines[j + 1..].iter().find(|n| !n.background).map(|n| n.start))
            .flatten();
        let paced;
        let timed = if l.words.is_empty() {
            paced = paced_words(l, next);
            &paced
        } else {
            l
        };
        let pace = Pace::of(&state.prefs);
        // Build and cache `Timing` once from `big` at `rest_sizes.1` so focus
        // transitions get 100% cache hits and scale front coordinates cleanly.
        let Some(timing) = timing_of(&ctx, timed, big, look, pace, rest_sizes.1) else {
            if state.prefs.lyrics_glow {
                glow(&painter, &g, line, lit, focus * 0.1, fade);
            }
            fade_galley(&painter, line.min, &g, crate::lerp_color(dim, lit, focus), fade);
            continue;
        };
        let scale_x = if focus > 0.0 {
            size / rest_sizes.1.max(f32::EPSILON)
        } else if timing.span_x > f32::EPSILON {
            let g_span: f32 = g.rows.iter().flat_map(|r| &r.row.glyphs).map(|gl| gl.advance_width).sum();
            g_span / timing.span_x
        } else {
            size / rest_sizes.1.max(f32::EPSILON)
        };
        // Where the line is sung up to: tracks `pos` at natural 1.0× speed
        // while current and while retiring, holding highlight brightness until
        // the trailing sweep finishes and then easing `hold` cleanly to 0;
        // a seek freezes it immediately.
        let finish_at = timing.finish_time(look, pace);
        let (retire, hold) = RetireState::step(prev_retire, pos, is_cur, focus, finish_at);
        ctx.data_mut(|d| d.insert_temp(retire_id, retire));
        let sung = retire.sung;
        // The sung part's colour comes in faster than the line's focus, so
        // the first word lights on its beat instead of easing in with it.
        let shine = anim::fraction(
            &ctx,
            id.with(("shine", slot_of[i])),
            if is_cur { 1.0 } else { 0.0 },
            nikgob_motion::tokens::FAST_EFFECTS,
        )
        .clamp(0.0, 1.0);
        // The not-yet-sung part eases with focus from the line's resting
        // brightness to a darker tone (for contrast with the sung part): a
        // fixed tone here made a line dip darker the moment it became
        // current, and jump back when it stopped being so. During retirement,
        // `hold` keeps contrast steady until the trailing sweep finishes.
        let contrast = if is_cur { focus } else { focus.max(hold) };
        let base = s.on_surface.gamma_multiply(edge * (rest + (rest.min(UNSUNG) - rest) * contrast));
        let color = crate::lerp_color(dim, lit, if is_cur { focus.max(shine) } else { focus.max(shine).max(hold) });
        // Focus draws the whole line in that colour, sung or not: there it
        // eases in with the line's focus (as fast as the sung part's, the
        // line went bright in a few frames, well before it had grown).
        let calm = crate::lerp_color(dim, lit, if is_cur { focus } else { focus.max(hold) });
        let draw = |painter: &egui::Painter, look: Look, timing: &Timing| {
            let color = if look.style == Style::Focus { calm } else { color };
            // Reduced motion keeps everything down: karaoke by letters
            // still fills along its front (no word rises), the wave lights
            // its letters one by one without rising, and focus lights the
            // whole line.
            if theme.reduced_motion && look.by == By::Letters && look.style == Style::Focus {
                if state.prefs.lyrics_glow {
                    glow(painter, &g, line, lit, focus * 0.1, fade);
                }
                fade_galley(painter, line.min, &g, color, fade);
            } else {
                timed_line_scaled(painter, &g, line, timing, scale_x, sung, focus, hold, size, look, base, color, &state.prefs, fade);
            }
        };
        match look_was.and_then(|was| Some((was, timing_of(&ctx, timed, big, was, pace, rest_sizes.1)?))) {
            // The look before goes as the new one comes, the line about as
            // opaque as ever between them (see [`look_fades`]).
            Some((was, before)) => {
                let (out, inn) = look_fades(look_mix);
                let mut old = painter.clone();
                old.multiply_opacity(out);
                draw(&old, was, &before);
                let mut new = painter.clone();
                new.multiply_opacity(inn);
                draw(&new, look, &timing);
            }
            None => draw(&painter, look, &timing),
        }
    }
    // A click goes to its line (a wait: to just before the singing): the
    // song seeks there, the line becomes the current one at once and the
    // view settles on it as for any new line; the user's scroll ends.
    if let Some(i) = clicked {
        let to = seek_to(lines, items[i]);
        out.push(Command::Seek(to));
        ctx.data_mut(|d| {
            d.insert_temp(jump_id, Jump { item: items[i], to, at: now });
            d.insert_temp(manual_id, Manual::default());
            d.insert_temp(fling_id, LyricsFling::default());
        });
        ctx.request_repaint();
    }
    // Show a floating "Sync" pill while manually scrolled away so the listener
    // can jump straight back to the active sung line on both phone and desktop.
    let sync_threshold = if crate::is_phone(&ctx) { 24.0 } else { 96.0 };
    if stage.live && manual_on && manual.offset.abs() > sync_threshold {
        let label = match nikgob_core::i18n::locale() {
            nikgob_core::i18n::Locale::Ru => "Синхр.",
            nikgob_core::i18n::Locale::En => "Sync",
        };
        let style = crate::TypeRole::LabelLarge.style();
        let g = crate::typography::layout(&painter, style.job(label, s.on_primary_container));
        let pill_w = 14.0 + 18.0 + 6.0 + g.size().x + 16.0;
        let pill_h = 34.0;
        let pill = Rect::from_center_size(pos2(rect.center().x, rect.bottom() - pill_h * 0.5 - 8.0), vec2(pill_w, pill_h));
        let sync_resp = ui.interact(pill, id.with("sync-pill"), Sense::click());
        let radii = crate::components::Radii::all(pill_h * 0.5);
        let rim = if theme.dark {
            s.on_surface.gamma_multiply(0.10)
        } else {
            s.outline_variant.gamma_multiply(0.35)
        };
        crate::components::paint::shadow(&painter, pill, radii, crate::Elevation::Level2);
        crate::components::paint::container(&painter, pill, radii, s.primary_container, egui::Stroke::new(1.0, rim));
        crate::Icon::Sync
            .widget(false, s.on_primary_container, 18.0)
            .paint_at(ui, Rect::from_center_size(pos2(pill.left() + 14.0 + 9.0, pill.center().y), vec2(18.0, 18.0)));
        painter.galley(pos2(pill.left() + 14.0 + 18.0 + 6.0, pill.center().y - g.size().y * 0.5), g, s.on_primary_container);
        if sync_resp.clicked() {
            ctx.data_mut(|d| {
                d.insert_temp(manual_id, Manual::default());
                d.insert_temp(fling_id, LyricsFling::default());
            });
            ctx.request_repaint();
        }
    }
    if stage.live && !crate::suppress_hover(&ctx) && resp.hovered() {
        ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if playing {
        let on_interlude = cur
            .and_then(|i| items.get(i))
            .is_some_and(|it| matches!(it, DisplayLine::Interlude { .. }));
        if look == CALM && !on_interlude {
            // Whole-line Focus is visually static between line boundaries once
            // springs settle (springs request immediate frames themselves while moving).
            let next_at = lines
                .iter()
                .filter_map(|l| (l.start > pos).then_some(l.start))
                .min();
            let rate = f64::from(state.player.rate.max(0.25));
            let wait = next_at.map_or(Duration::from_millis(250), |t| {
                let s = t.saturating_sub(pos).as_secs_f64() / rate;
                Duration::from_secs_f64(s.clamp(0.016, 0.25))
            });
            stage.repaint_after(&ctx, wait);
        } else {
            stage.repaint(&ctx);
        }
    }
}

/// How far a text laid out anew moved the item the view was on (`held`:
/// its slot and top the frame before), by the items' slots and `tops` now;
/// `None` when it is not there any more.
fn held_moved(held: Option<(u64, f32)>, slot_of: &[u64], tops: &[f32]) -> Option<f32> {
    let (slot, top) = held?;
    let i = slot_of.iter().position(|s| *s == slot)?;
    Some(tops.get(i)? - top)
}

/// The spring the text follows a scroll by hand on: critically damped for
/// velvety wheel glide without harsh micro-snaps.
const HAND: Spring = Spring::new(1.0, 420.0);

/// The spring the text follows the current line on: that of a line's focus
/// ([`AWAY`]), so the line comes to its place as it grows and lights, in
/// one move and without swinging past it.
const FOLLOW: Spring = Spring::new(1.0, 170.0);

/// [`FOLLOW`] for a line `far` lines from the current one, when each line
/// moves on its own: further ones follow more lazily, none past its place.
fn follow_spring(far: f32) -> Spring {
    Spring::new(1.0, (FOLLOW.stiffness - 14.0 * far.max(0.0)).max(70.0))
}

/// The spring a line's distance from the current one eases on (that of
/// its focus, so its brightness moves with the rest of the change).
const AWAY: Spring = Spring::new(1.0, 170.0);

/// How bright a line at rest is under `style`, `away` lines from the
/// current one (before it when negative; fractions between whole lines
/// while the current line changes): lines sung already a bit brighter
/// than the ones to come; focus pushes the rest far back.
fn rest_brightness(style: Style, away: f32) -> f32 {
    let far = away.abs().min(8.0);
    match style {
        Style::Focus => 0.62f32.powf(far).max(0.08) * 0.7,
        _ => (0.42 + 0.08 * (-away).clamp(0.0, 1.0)) * 0.86f32.powf((far - 1.0).max(0.0)),
    }
}

/// The spring mega mode's block of text moves to its new middle on when
/// the text changes.
const BLOCK: Spring = nikgob_motion::tokens::EXPRESSIVE_DEFAULT_SPATIAL;

/// The effects spring one look fades into another on.
const LOOK_FADE: Spring = nikgob_motion::tokens::SLOW_EFFECTS;

/// A change of look ([`look_change`]): the look now, the one before and
/// when it changed.
#[derive(Clone, Copy, Debug)]
struct LookChange {
    now: Look,
    was: Look,
    at: f64,
}

/// The look before `look` while the view fades from it (with how far, 0..1,
/// the fade is), else `None` and 1.
fn look_change(ctx: &egui::Context, id: egui::Id, look: Look, now: f64) -> (Option<Look>, f32) {
    let c = match ctx.data(|d| d.get_temp::<LookChange>(id)) {
        Some(c) if c.now == look => c,
        // A first frame shows its look as it is.
        None => LookChange { now: look, was: look, at: f64::NEG_INFINITY },
        Some(c) => LookChange { now: look, was: c.now, at: now },
    };
    ctx.data_mut(|d| d.insert_temp(id, c));
    let mix = look_mix(c.was, c.now, (now - c.at) as f32);
    if mix < 1.0 {
        ctx.request_repaint();
        (Some(c.was), mix)
    } else {
        (None, 1.0)
    }
}

/// How far (0..1) a fade from look `was` to `now` is `t` seconds after the
/// change: on [`LOOK_FADE`], done once it is within a thousandth.
fn look_mix(was: Look, now: Look, t: f32) -> f32 {
    if was == now || !t.is_finite() {
        return 1.0;
    }
    let mix = (1.0 - LOOK_FADE.solve(1.0, 0.0, t.max(0.0)).0).clamp(0.0, 1.0);
    if mix > 0.999 { 1.0 } else { mix }
}

/// The opacity of the look going and of the one coming at `mix`: the one
/// going stays nearly whole until the new one has come in mostly, so the
/// line (one drawn over the other) never thins out between them.
fn look_fades(mix: f32) -> (f32, f32) {
    let m = mix.clamp(0.0, 1.0);
    (1.0 - m.powi(3), 1.0 - (1.0 - m).powi(3))
}

/// Below this share of its slot a folding wait counts as gone: it takes no
/// pointer and draws nothing.
const ROOMLESS: f32 = 0.01;

/// How far past open or folded a wait's room may swing (its spring's own
/// overshoot is a few hundredths); only a bound for safety.
const ROOM_OVERSHOOT: f32 = 0.1;
/// Unsynced text still gets a readable column in `rect`, with its source
/// kept outside the scroll area (the control in its row under it, in line
/// with the text) so changing providers never requires scrolling to the
/// end. Returns the text's left edge (none for the centred «Текста нет»).
fn plain(ui: &mut Ui, rect: Rect, state: &ViewState, phone: bool, extra_scale: f32) -> Option<f32> {
    let s = Theme::get(ui.ctx()).scheme;
    let base = if phone { PHONE.small } else { MEGA.small };
    let pad = if phone { 12.0 } else { 0.0 };
    let column = Rect::from_center_size(rect.center(), vec2((rect.width() - pad * 2.0).clamp(1.0, 900.0), rect.height()));
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(column).id_salt("mega-plain"));
    if let Some(text) = state.lyrics.plain.as_deref().filter(|t| !t.trim().is_empty()) {
        let scroll = if phone {
            crate::vertical_scroll(&child, "phone-plain-lyrics", false, true)
        } else {
            egui::ScrollArea::vertical()
                .scroll_bar_visibility(egui::containers::scroll_area::ScrollBarVisibility::VisibleWhenNeeded)
                .auto_shrink([false, false])
        };
        scroll.show(&mut child, |ui| {
            let style = style_at(base * state.prefs.lyrics_scale.clamp(0.8, 1.4) * extra_scale);
            if state.prefs.lyrics_align_center {
                ui.with_layout(egui::Layout::top_down(egui::Align::Center), |ui| {
                    ui.label(style.rich_para(text, s.on_surface));
                });
            } else {
                ui.label(style.rich_para(text, s.on_surface));
            }
            ui.add_space(16.0);
        });
    } else if state.lyrics.loading && phone {
        let ind = Rect::from_center_size(rect.center(), vec2(48.0, 48.0));
        let mut iui = child.new_child(
            egui::UiBuilder::new()
                .max_rect(ind)
                .layout(egui::Layout::centered_and_justified(egui::Direction::TopDown))
                .id_salt("phone-lyrics-loading"),
        );
        iui.add(crate::components::LoadingIndicator::new().contained(true).size(48.0));
    } else {
        let text = if state.lyrics.loading { nikgob_core::i18n::lyrics().searching } else { nikgob_core::i18n::lyrics().no_text };
        child.painter().text(rect.center(), Align2::CENTER_CENTER, text, style_at(base).font_id(), s.on_surface_variant);
    }
    let text = state.lyrics.plain.as_deref().is_some_and(|t| !t.trim().is_empty());
    text.then_some(column.left())
}
