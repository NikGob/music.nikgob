//! A flat 70 dp phone track row with a 52 dp thumb at x 14 (radius 6)
//! or, on an album, the number centred in that column. The TitleMedium
//! title starts at x 78 above a BodySmall line. Liked tracks show a heart
//! before ⋮ unless the row has a drag handle. A tap plays, a long press
//! or ⋮ opens the track's menu, and a swipe right plays it next. Queue
//! rows swipe left to leave. The row that plays is a `secondary_container`
//! rectangle, radius 8, inset 8 dp on each side, the full row tall; its
//! text stays in the normal colours and its square cover is dimmed under
//! the live bars.

use egui::{Id, Rect, Response, Sense, Stroke, Ui, UiBuilder, pos2, vec2};
use nikgob_md3e::components::paint::{self, Radii};
use nikgob_md3e::components::{Equalizer, IconButton};
use nikgob_md3e::screens::phone;
use nikgob_md3e::{Icon, Theme, TypeRole};
use nikgob_view::{Status, TrackRow, ViewState};

use crate::{gesture, text};

pub const ROW_H: f32 = 70.0;
/// The thumb, and the column an album's number is centred in.
pub const THUMB: f32 = 52.0;
pub const THUMB_X: f32 = 14.0;
/// Title x: the thumb's right plus 12 dp, so a numbered row lines up.
pub const TITLE_X: f32 = 78.0;
pub const THUMB_R: f32 = 6.0;
/// The playing row's mark: inset on each side, the full row tall, radius 8.
pub const CURRENT_INSET: f32 = 8.0;
pub const CURRENT_R: f32 = 8.0;
const MORE: f32 = 48.0;

/// The 52 dp thumb of a row, centred on its height.
pub fn thumb_rect(row: Rect) -> Rect {
    Rect::from_min_size(pos2(row.left() + THUMB_X, row.center().y - THUMB * 0.5), vec2(THUMB, THUMB))
}

/// The playing row's rectangle: 8 dp in on each side, the full height.
pub fn current_mark(row: Rect) -> Rect {
    Rect::from_min_max(pos2(row.left() + CURRENT_INSET, row.top()), pos2(row.right() - CURRENT_INSET, row.bottom()))
}

/// What sits at the start of the row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lead {
    Cover,
    Number(u32),
}

/// How a row looks and what it can do.
#[derive(Clone, Copy, Debug)]
pub struct Look {
    pub lead: Lead,
    pub playing: bool,
    /// Not playable here now (no file and no source).
    pub muted: bool,
    /// A swipe to the right plays it next.
    pub swipe_next: bool,
    /// A swipe to the left takes it out (of the queue).
    pub swipe_remove: bool,
    /// The ⋮ at the end.
    pub more: bool,
    /// A drag handle at the end (the queue's order).
    pub handle: bool,
}

/// True when an online owner mesh peer can stream missing local tracks.
pub fn has_mesh_peer(state: &ViewState) -> bool {
    state.mesh.nodes.iter().any(|n| n.online && n.scope == nikgob_view::MeshScope::Owner)
}

impl Look {
    #[allow(dead_code)]
    pub fn list(t: &TrackRow, state: &ViewState) -> Self {
        Self::list_with_peer(t, state, has_mesh_peer(state))
    }

    pub fn list_with_peer(t: &TrackRow, state: &ViewState, mesh_peer: bool) -> Self {
        Self {
            lead: Lead::Cover,
            playing: playing(t, state),
            muted: t.source.is_none() && !t.is_downloaded() && !mesh_peer,
            swipe_next: true,
            swipe_remove: false,
            more: true,
            handle: false,
        }
    }

    #[allow(dead_code)]
    pub fn numbered(t: &TrackRow, state: &ViewState) -> Self {
        Self::numbered_with_peer(t, state, has_mesh_peer(state))
    }

    pub fn numbered_with_peer(t: &TrackRow, state: &ViewState, mesh_peer: bool) -> Self {
        Self { lead: Lead::Number(t.track_no), ..Self::list_with_peer(t, state, mesh_peer) }
    }
}

/// `t` is the one playing.
pub fn playing(t: &TrackRow, state: &ViewState) -> bool {
    state.player.current.as_ref().is_some_and(|c| c.id == t.id)
}

#[derive(Default)]
pub struct RowOut {
    pub tap: bool,
    pub menu: bool,
    pub play_next: bool,
    pub remove: bool,
    pub handle: Option<Response>,
}

/// The second line: «Артист • 3:42».
fn supporting(t: &TrackRow) -> String {
    match t.duration {
        Some(d) if !t.artist.is_empty() => format!("{} • {}", t.artist, text::duration(d)),
        Some(d) => text::duration(d),
        None => t.artist.clone(),
    }
}

/// Draws the row of `t` over `rect`.
pub fn track(ui: &mut Ui, rect: Rect, id: Id, t: &TrackRow, look: Look, state: &ViewState) -> RowOut {
    let ctx = ui.ctx().clone();
    let theme = Theme::get(&ctx);
    let s = theme.scheme;
    let body = rect;
    let gesture_rect = if look.handle {
        let trailing = 4.0 + (usize::from(look.more) + 1) as f32 * MORE;
        Rect::from_min_max(body.min, pos2((body.right() - trailing).max(body.left()), body.bottom()))
    } else {
        body
    };
    let g = gesture::row(ui, gesture_rect, id, look.swipe_next, look.swipe_remove);
    let mut out = RowOut { tap: g.tap, menu: g.long, play_next: g.swiped, remove: g.swiped_left, handle: None };
    let live = (g.offset != 0.0).then_some(g.offset);
    let dx = gesture::follow(&ctx, id.with("x"), live, theme.motion.fast_spatial);
    if dx.abs() > 0.5 {
        let k = (dx.abs() / gesture::SWIPE_TRIGGER).clamp(0.0, 1.0);
        let (fill, on, icon) = if dx > 0.0 {
            (s.primary_container, s.on_primary_container, Icon::QueueMusic)
        } else {
            (s.error_container, s.on_error_container, Icon::Delete)
        };
        paint::container(ui.painter(), body, Radii::all(0.0), fill.gamma_multiply(0.4 + 0.6 * k), Stroke::NONE);
        let size = 20.0 + 4.0 * k;
        let c = if dx > 0.0 { pos2(body.left() + 28.0, body.center().y) } else { pos2(body.right() - 28.0, body.center().y) };
        icon.widget(k >= 1.0, on.gamma_multiply(k), size).paint_at(ui, Rect::from_center_size(c, vec2(size, size)));
    }
    let row = body.translate(vec2(dx, 0.0));
    let alpha = if look.muted { 0.38 } else { 1.0 };
    let current = nikgob_md3e::components::anim::fraction(&ctx, id.with("current"), if look.playing { 1.0 } else { 0.0 }, theme.motion.fast_effects);
    if dx.abs() > 0.5 {
        paint::container(ui.painter(), row, Radii::all(0.0), s.surface, Stroke::NONE);
    }
    let mark = current_mark(row);
    if current > 0.01 {
        paint::container(ui.painter(), mark, Radii::all(CURRENT_R), s.secondary_container.gamma_multiply(current), Stroke::NONE);
    }
    let pressed = g.response.is_pointer_button_down_on() && live.is_none();
    let layer = nikgob_md3e::components::anim::fraction(&ctx, id.with("layer"), if pressed { 0.10 } else { 0.0 }, theme.motion.fast_effects);
    let (layer_rect, layer_r) = if current > 0.5 { (mark, Radii::all(CURRENT_R)) } else { (row, Radii::all(0.0)) };
    paint::state_layer(ui.painter(), layer_rect, layer_r, s.on_surface, layer);
    let ink = s.on_surface;
    let quiet = s.on_surface_variant;

    let now_playing = look.playing && state.player.status == Status::Playing;
    match look.lead {
        Lead::Cover => {
            let c = thumb_rect(row);
            let uri = t.cover.as_ref().map(|c| c.uri());
            let mut cui = ui.new_child(UiBuilder::new().max_rect(c));
            cui.multiply_opacity(alpha);
            phone::paint_cover(&cui, c, uri.as_deref(), THUMB_R);
            if look.playing {
                paint::container(ui.painter(), c, Radii::all(THUMB_R), egui::Color32::from_black_alpha(110), Stroke::NONE);
                Equalizer::new(id.with("eq"), egui::Color32::WHITE).size(20.0).playing(now_playing).paint_at(ui, Rect::from_center_size(c.center(), vec2(20.0, 20.0)));
            }
        }
        Lead::Number(n) => {
            let col = Rect::from_min_size(pos2(row.left() + THUMB_X, row.top()), vec2(THUMB, row.height()));
            if look.playing {
                Equalizer::new(id.with("eq"), ink).size(20.0).playing(now_playing).paint_at(ui, Rect::from_center_size(col.center(), vec2(20.0, 20.0)));
            } else if n > 0 {
                ui.painter().text(col.center(), egui::Align2::CENTER_CENTER, n.to_string(), TypeRole::BodyMedium.font_id(), quiet.gamma_multiply(alpha));
            }
        }
    }
    let x = row.left() + TITLE_X;
    let reserved = usize::from(look.more) + usize::from(look.handle);
    let show_heart = t.liked && !look.handle;
    let heart_w = if show_heart { 24.0 } else { 0.0 };
    let text_right = row.right() - 4.0 - reserved as f32 * MORE - heart_w - 8.0;
    let w = (text_right - x).max(16.0);
    let title_style = TypeRole::TitleMedium.style();
    let sub_style = TypeRole::BodySmall.style();
    let top = row.center().y - (title_style.line_height + sub_style.line_height) * 0.5;
    text::paint_line(ui, pos2(x, top), t.title.clone(), title_style, ink.gamma_multiply(alpha), w);
    let mut sx = x;
    let sy = top + title_style.line_height;
    if t.is_downloaded() {
        Icon::DownloadDone
            .widget(true, s.primary.gamma_multiply(alpha), 14.0)
            .paint_at(ui, Rect::from_min_size(pos2(sx, sy + (sub_style.line_height - 14.0) * 0.5), vec2(14.0, 14.0)));
        sx += 18.0;
    }
    text::paint_line(ui, pos2(sx, sy), supporting(t), sub_style, quiet.gamma_multiply(alpha), (text_right - sx).max(16.0));

    let mut end = row.right() - 4.0;
    if look.more {
        let r = Rect::from_min_size(pos2(end - MORE, row.center().y - MORE * 0.5), vec2(MORE, MORE));
        if crate::parts::put(ui, r, IconButton::new(Icon::MoreVert).id_salt(id.with("more"))).clicked() {
            out.menu = true;
        }
        end -= MORE;
    }
    if show_heart {
        let c = pos2(end - 10.0, row.center().y);
        Icon::Favorite
            .widget(true, crate::detail::LIKE_RED.gamma_multiply(alpha), 16.0)
            .paint_at(ui, Rect::from_center_size(c, vec2(16.0, 16.0)));
    }
    if look.handle {
        let r = Rect::from_min_size(pos2(end - MORE, row.center().y - MORE * 0.5), vec2(MORE, MORE));
        let h = ui.interact(r, id.with("handle"), Sense::drag());
        let c = if h.dragged() { s.primary } else { s.on_surface_variant };
        Icon::DragIndicator.widget(false, c, 24.0).paint_at(ui, Rect::from_center_size(r.center(), vec2(24.0, 24.0)));
        out.handle = Some(h);
    }
    if out.menu || out.play_next || out.remove {
        out.tap = false;
    }
    out
}

/// A disc divider above tracks of disc 1, 2, … on multi-disc albums.
pub fn disc_header(ui: &mut Ui, disc: u32) {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::hover());
    if !ui.is_rect_visible(r) {
        return;
    }
    let s = Theme::get(ui.ctx()).scheme;
    let style = TypeRole::LabelLarge.emphasized();
    let label = nikgob_core::i18n::pages::fmt_disc(disc);
    text::paint_line(
        ui,
        pos2(r.left() + THUMB_X, r.center().y - style.line_height * 0.5),
        label,
        style,
        s.primary,
        (r.width() - THUMB_X - 16.0).max(16.0),
    );
}

/// A muted placeholder row for a missing album track (`ReleaseLine::Hole`).
pub fn hole(ui: &mut Ui, rect: Rect, no: u32) {
    let s = Theme::get(ui.ctx()).scheme;
    let alpha = 0.45;
    let col = Rect::from_min_size(pos2(rect.left() + THUMB_X, rect.top()), vec2(THUMB, rect.height()));
    if no > 0 {
        ui.painter().text(col.center(), egui::Align2::CENTER_CENTER, no.to_string(), TypeRole::BodyMedium.font_id(), s.on_surface_variant.gamma_multiply(alpha));
    }
    let title = if no > 0 {
        nikgob_core::i18n::pages::fmt_track_no(no)
    } else {
        nikgob_core::i18n::pages().track_no_number.to_owned()
    };
    let x = rect.left() + TITLE_X;
    let w = (rect.right() - 16.0 - x).max(16.0);
    let ts = TypeRole::TitleSmall.style();
    let ss = TypeRole::BodySmall.style();
    let top = rect.center().y - (ts.line_height + ss.line_height) * 0.5;
    text::paint_line(ui, pos2(x, top), title, ts, s.on_surface.gamma_multiply(alpha), w);
    text::paint_line(ui, pos2(x, top + ts.line_height), nikgob_core::i18n::pages().no_file, ss, s.on_surface_variant.gamma_multiply(alpha), w);
}

/// Outcome of a single-tap streaming track row.
pub struct StreamRowOut {
    pub tap: bool,
    pub play_next: bool,
    pub menu_toggle: bool,
    pub more_rect: Rect,
    pub playing: bool,
}

fn stream_supporting(t: &nikgob_view::StreamTrackRow, numbered: bool) -> String {
    let mut parts: Vec<String> = Vec::new();
    if !t.artist.is_empty() {
        parts.push(t.artist.clone());
    }
    if !numbered
        && let Some(album) = &t.album
        && !album.is_empty()
    {
        parts.push(album.clone());
    }
    if let Some(d) = t.duration {
        parts.push(text::duration(d));
    }
    parts.join(" • ")
}

/// Draws a service track in the same 70 dp row as [`track`].
/// A tap plays, a swipe right plays next, and a long press or ⋮ toggles the menu.
pub fn stream_track(
    ui: &mut Ui,
    rect: Rect,
    id: Id,
    t: &nikgob_view::StreamTrackRow,
    numbered: bool,
    index: usize,
    state: &ViewState,
) -> StreamRowOut {
    let ctx = ui.ctx().clone();
    let theme = Theme::get(&ctx);
    let s = theme.scheme;
    let is_cur = t.track.is_some() && state.player.current.as_ref().is_some_and(|c| Some(c.id) == t.track);
    let plays = phone::stream_row_plays(t, phone::youtube_plays(state));
    let g = gesture::row(ui, rect, id, plays, false);
    let mut tap = plays && g.tap;
    let play_next = plays && g.swiped;
    let mut menu_toggle = g.long;
    let live = (g.offset != 0.0).then_some(g.offset);
    let dx = gesture::follow(&ctx, id.with("x"), live, theme.motion.fast_spatial);
    if dx.abs() > 0.5 {
        let k = (dx.abs() / gesture::SWIPE_TRIGGER).clamp(0.0, 1.0);
        paint::container(ui.painter(), rect, Radii::all(0.0), s.primary_container.gamma_multiply(0.4 + 0.6 * k), Stroke::NONE);
        let size = 20.0 + 4.0 * k;
        let c = pos2(rect.left() + 28.0, rect.center().y);
        Icon::QueueMusic.widget(k >= 1.0, s.on_primary_container.gamma_multiply(k), size).paint_at(ui, Rect::from_center_size(c, vec2(size, size)));
    }
    let row = rect.translate(vec2(dx, 0.0));
    let alpha = if plays { 1.0 } else { 0.38 };
    let current = nikgob_md3e::components::anim::fraction(&ctx, id.with("current"), if is_cur { 1.0 } else { 0.0 }, theme.motion.fast_effects);
    if dx.abs() > 0.5 {
        paint::container(ui.painter(), row, Radii::all(0.0), s.surface, Stroke::NONE);
    }
    let mark = current_mark(row);
    if current > 0.01 {
        paint::container(ui.painter(), mark, Radii::all(CURRENT_R), s.secondary_container.gamma_multiply(current), Stroke::NONE);
    }
    let pressed = g.response.is_pointer_button_down_on() && live.is_none();
    let layer = nikgob_md3e::components::anim::fraction(&ctx, id.with("layer"), if pressed { 0.10 } else { 0.0 }, theme.motion.fast_effects);
    let (layer_rect, layer_r) = if current > 0.5 { (mark, Radii::all(CURRENT_R)) } else { (row, Radii::all(0.0)) };
    paint::state_layer(ui.painter(), layer_rect, layer_r, s.on_surface, layer);
    let now_playing = is_cur && state.player.status == Status::Playing;
    if numbered {
        let col = Rect::from_min_size(pos2(row.left() + THUMB_X, row.top()), vec2(THUMB, row.height()));
        if is_cur {
            Equalizer::new(id.with("eq"), s.on_surface).size(20.0).playing(now_playing).paint_at(ui, Rect::from_center_size(col.center(), vec2(20.0, 20.0)));
        } else {
            let no = if t.track_no > 0 { t.track_no } else { (index + 1) as u32 };
            ui.painter().text(col.center(), egui::Align2::CENTER_CENTER, no.to_string(), TypeRole::BodyMedium.font_id(), s.on_surface_variant.gamma_multiply(alpha));
        }
    } else {
        let c = thumb_rect(row);
        let mut cui = ui.new_child(UiBuilder::new().max_rect(c));
        cui.multiply_opacity(alpha);
        phone::paint_cover(&cui, c, t.cover_url.as_deref(), THUMB_R);
        if is_cur {
            paint::container(ui.painter(), c, Radii::all(THUMB_R), egui::Color32::from_black_alpha(110), Stroke::NONE);
            Equalizer::new(id.with("eq"), egui::Color32::WHITE).size(20.0).playing(now_playing).paint_at(ui, Rect::from_center_size(c.center(), vec2(20.0, 20.0)));
        }
    }
    let x = row.left() + TITLE_X;
    let heart_w = if t.liked { 24.0 } else { 0.0 };
    let text_right = row.right() - 4.0 - MORE - heart_w - 8.0;
    let w = (text_right - x).max(16.0);
    let ts = TypeRole::TitleMedium.style();
    let ss = TypeRole::BodySmall.style();
    let top = row.center().y - (ts.line_height + ss.line_height) * 0.5;
    text::paint_line(ui, pos2(x, top), &t.title, ts, s.on_surface.gamma_multiply(alpha), w);
    let mut sx = x;
    let sy = top + ts.line_height;
    if t.has_local && !t.temporary {
        Icon::DownloadDone
            .widget(true, s.primary.gamma_multiply(alpha), 14.0)
            .paint_at(ui, Rect::from_min_size(pos2(sx, sy + (ss.line_height - 14.0) * 0.5), vec2(14.0, 14.0)));
        sx += 18.0;
    }
    text::paint_line(ui, pos2(sx, sy), stream_supporting(t, numbered), ss, s.on_surface_variant.gamma_multiply(alpha), (text_right - sx).max(16.0));
    let more_rect = Rect::from_min_size(pos2(row.right() - 4.0 - MORE, row.center().y - MORE * 0.5), vec2(MORE, MORE));
    if crate::parts::put(ui, more_rect, IconButton::new(Icon::MoreVert).id_salt(id.with("more"))).clicked() {
        menu_toggle = true;
    }
    if t.liked {
        let c = pos2(row.right() - 4.0 - MORE - 10.0, row.center().y);
        Icon::Favorite
            .widget(true, crate::detail::LIKE_RED.gamma_multiply(alpha), 16.0)
            .paint_at(ui, Rect::from_center_size(c, vec2(16.0, 16.0)));
    }
    if menu_toggle || play_next {
        tap = false;
    }
    StreamRowOut { tap, play_next, menu_toggle, more_rect, playing: is_cur }
}

/// A list of `n` rows `row_h` tall in `ui`'s width, only those in sight
/// drawn, each in a child of its own; returns the list's rect.
pub fn list(ui: &mut Ui, id: impl std::hash::Hash + std::fmt::Debug, n: usize, row_h: f32, mut draw: impl FnMut(&mut Ui, usize, Rect)) -> Rect {
    let width = ui.available_width();
    let (area, _) = ui.allocate_exact_size(vec2(width, n as f32 * row_h), Sense::hover());
    if n == 0 {
        return area;
    }
    let clip = ui.clip_rect();
    let first = ((clip.top() - area.top()) / row_h).floor().max(0.0) as usize;
    let last = (((clip.bottom() - area.top()) / row_h).ceil().max(0.0) as usize + 1).min(n);
    let base = Id::new(id);
    for i in first.min(n)..last.max(first.min(n)) {
        let r = Rect::from_min_size(pos2(area.left(), area.top() + i as f32 * row_h), vec2(width, row_h));
        let mut child = ui.new_child(UiBuilder::new().max_rect(r).id_salt(base.with(i)));
        draw(&mut child, i, r);
    }
    area
}

/// Prefetches covers ~1.5 viewports ahead (10 rows below `clip.bottom()`) and
/// 4 rows above `clip.top()` so unseen track covers decode on background
/// threads before scrolling into view.
pub fn prefetch_covers(
    ui: &Ui,
    area: Rect,
    row_h: f32,
    n: usize,
    mut uri_at: impl FnMut(usize) -> Option<String>,
) {
    if n == 0 || row_h <= 0.0 {
        return;
    }
    let clip = ui.clip_rect();
    let pre_top = clip.top() - 4.0 * row_h;
    let pre_bottom = clip.bottom() + 10.0 * row_h;
    if area.bottom() < pre_top || area.top() > pre_bottom {
        return;
    }
    let pre_first = ((pre_top - area.top()) / row_h).floor().max(0.0) as usize;
    let pre_last = (((pre_bottom - area.top()) / row_h).ceil().max(0.0) as usize).min(n);
    let size = vec2(THUMB, THUMB);
    let ctx = ui.ctx();
    let mut prefetch_range = |range: std::ops::Range<usize>| {
        for i in range {
            if let Some(uri) = uri_at(i) {
                nikgob_md3e::covers::prefetch(ctx, &uri, size);
            }
        }
    };
    if clip.bottom() <= area.top() {
        prefetch_range(0..pre_last);
    } else if clip.top() >= area.bottom() {
        prefetch_range(pre_first.min(n)..n);
    } else {
        let vis_first = (((clip.top() - area.top()) / row_h).floor().max(0.0) as usize).min(n);
        let vis_last = (((clip.bottom() - area.top()) / row_h).ceil().max(0.0) as usize + 1).min(n);
        prefetch_range(pre_first.min(vis_first)..vis_first);
        prefetch_range(vis_last.max(pre_first).min(pre_last)..pre_last);
    }
}

/// The rows in sight of a list at `top` (its first) of `n` rows: the
/// window a long list loads.
pub fn in_sight(clip: Rect, top: f32, row_h: f32, n: usize) -> std::ops::Range<usize> {
    let first = ((clip.top() - top) / row_h).floor().max(0.0) as usize;
    let last = (((clip.bottom() - top) / row_h).ceil().max(0.0) as usize).min(n);
    first.min(last)..last
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_track_matches_library_title_and_liked_heart() {
        use nikgob_view::{RemoteId, Service, SourceKind, StreamTrackRow, TrackId, TrackKind};

        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        nikgob_md3e::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        nikgob_md3e::icons::install(&ctx);
        Theme::default().install(&ctx);
        let state = ViewState::default();
        let row = Rect::from_min_size(pos2(0.0, 0.0), vec2(390.0, ROW_H));
        let local = TrackRow {
            id: TrackId::new(),
            title: "Test track".into(),
            artist: "Artist".into(),
            album: None,
            release_id: None,
            artists: Default::default(),
            disc_no: 1,
            track_no: 1,
            duration: None,
            quality: None,
            source: Some(SourceKind::Youtube),
            has_local: false,
            recording_local: false,
            liked: true,
            cover: None,
            clip: false,
            in_library: true,
            temporary: false,
        };
        let mut stream = StreamTrackRow {
            remote: RemoteId::new(Service::Youtube, "test"),
            title: local.title.clone(),
            artist: local.artist.clone(),
            artists: Default::default(),
            album: None,
            album_id: None,
            duration: None,
            disc_no: 1,
            track_no: 1,
            cover_url: None,
            kind: TrackKind::Song,
            playable: true,
            track: Some(local.id),
            liked: false,
            in_library: true,
            has_local: false,
            temporary: false,
            elsewhere: None,
            also_on: Vec::new(),
        };

        let inspect = |mut frame: egui::FullOutput| {
            frame.textures_delta.clear();
            let title = frame.shapes.iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.text() == local.title => Some(&t.galley.job),
                    _ => None,
                })
                .expect("painted track title");
            let style = TypeRole::TitleMedium.style();
            assert_eq!(title.sections[0].format.font_id, style.font_id());
            assert_eq!(title.first_row_min_height, style.line_height);

            let textures = ctx.tex_manager();
            let textures = textures.read();
            let heart = frame.shapes.iter().find_map(|s| {
                let egui::Shape::Rect(r) = &s.shape else { return None };
                let texture = textures.meta(r.fill_texture_id())?;
                (texture.name == Icon::Favorite.uri(true)).then_some((r.rect, r.fill))
            });
            (title.wrap.max_width, heart)
        };
        let library = inspect(ctx.run_ui(Default::default(), |ui| {
            track(ui, row, Id::new("library"), &local, Look::list(&local, &state), &state);
        }));
        let render_stream = |t: &StreamTrackRow| {
            inspect(ctx.run_ui(Default::default(), |ui| {
                stream_track(ui, row, Id::new("stream"), t, false, 0, &state);
            }))
        };
        let (width, heart) = render_stream(&stream);
        assert_eq!(heart, None);
        stream.liked = true;
        let (liked_width, liked_heart) = render_stream(&stream);
        assert_eq!((liked_width, liked_heart), library);
        assert_eq!(width - liked_width, 24.0);
        let center = pos2(row.right() - 4.0 - MORE - 10.0, row.center().y);
        assert_eq!(liked_heart, Some((Rect::from_center_size(center, vec2(16.0, 16.0)), crate::detail::LIKE_RED)));
    }

    #[test]
    fn the_rows_in_sight() {
        let clip = Rect::from_min_max(pos2(0.0, 100.0), pos2(400.0, 500.0));
        assert_eq!(in_sight(clip, 100.0, 64.0, 1000), 0..7);
        assert_eq!(in_sight(clip, -1180.0, 64.0, 1000), 20..27);
        assert_eq!(in_sight(clip, 100.0, 64.0, 3), 0..3);
        assert_eq!(in_sight(clip, 600.0, 64.0, 3), 0..0);
    }

    #[test]
    fn a_flat_row_lines_the_title_up_with_the_thumb() {
        assert_eq!(ROW_H, 70.0);
        assert_eq!(THUMB_X + THUMB + 12.0, TITLE_X);
        let row = Rect::from_min_size(pos2(10.0, 20.0), vec2(384.0, ROW_H));
        let thumb = thumb_rect(row);
        assert_eq!(thumb.min, pos2(24.0, row.center().y - THUMB * 0.5));
        assert_eq!(thumb.size(), vec2(THUMB, THUMB));
        let mark = current_mark(row);
        assert_eq!(mark.left(), 18.0);
        assert_eq!(mark.right(), 386.0);
        assert_eq!(mark.top(), row.top());
        assert_eq!(mark.bottom(), row.bottom());
        assert_eq!(CURRENT_R, 8.0);
        assert_eq!(THUMB_R, 6.0);
    }
}
