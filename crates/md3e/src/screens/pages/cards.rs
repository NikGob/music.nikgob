//! The pieces of Главная: a shortcut, a mix with its
//! cover and its name on it, the tile of «Любимые», a row of a song, a tile of the day and an album card, each laid
//! out in the rect the page's grid gives it, plus the motion helpers they
//! share (a picture moved or scaled after it was painted, a button that
//! grows in under the pointer).

use std::sync::Arc;

use egui::{Color32, Galley, Id, Pos2, Rect, Response, Sense, Ui, UiBuilder, Vec2, emath::TSTransform, pos2, vec2};
use nikgob_view::{Command, LaneCard, MixCard, PlaylistCard, Route, Shortcut, Status, ViewState};
use nikgob_core::i18n;

use super::home::status_active;
use crate::{
    Icon, Theme, TypeRole, TypeStyle,
    components::{IconButton, Menu, MenuItem, Radii, Shape, Size, Style, TooltipExt, anim, button::Colors, paint},
    tokens::{shape, state},
};

/// Under a mix's tile: 8, its name (24) and a line of its artists (20).
pub const MIX_TEXT_H: f32 = 8.0 + 44.0;
/// A line of a tile's name.
const TITLE_LINE: f32 = 24.0;
/// Under an album's cover: 8, two lines of the title (40) and a line (16).
pub const ALBUM_TEXT_H: f32 = 8.0 + 40.0 + 16.0;

/// Draws `add`, then moves what it painted by `by`. Input keeps the
/// layout's rects (an entrance is over in a moment).
pub fn moved<R>(ui: &mut Ui, by: Vec2, add: impl FnOnce(&mut Ui) -> R) -> R {
    transformed(ui, TSTransform::from_translation(by), by.length() > 1e-3, add)
}

/// Draws `add`, then scales what it painted by `k` around `center`.
pub fn scaled<R>(ui: &mut Ui, center: Pos2, k: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    let t = TSTransform::new(center.to_vec2() * (1.0 - k), k);
    transformed(ui, t, (k - 1.0).abs() > 1e-4, add)
}

fn transformed<R>(ui: &mut Ui, t: TSTransform, apply: bool, add: impl FnOnce(&mut Ui) -> R) -> R {
    let layer = ui.layer_id();
    let start = ui.ctx().graphics(|g| g.get(layer).map_or(egui::layers::ShapeIdx(0), |l| l.next_idx()));
    let r = add(ui);
    if apply {
        ui.ctx().graphics_mut(|g| {
            let list = g.entry(layer);
            let end = list.next_idx();
            list.transform_range(start, end, t);
        });
    }
    r
}

/// An icon button growing in at `slot` from half its size (fast spatial)
/// and fading in (fast effects) while `shown`; the response once it is
/// mostly there.
#[allow(clippy::too_many_arguments)]
pub fn grow_button(ui: &mut Ui, id: Id, shown: bool, slot: Rect, button: IconButton) -> Option<Response> {
    let theme = Theme::get(ui.ctx());
    let target = f32::from(u8::from(shown));
    let k = anim::fraction(ui.ctx(), id.with("fade"), target, theme.motion.fast_effects).clamp(0.0, 1.0);
    if k <= 0.01 {
        return None;
    }
    let grow = anim::f32(ui.ctx(), id.with("grow"), target, theme.motion.fast_spatial);
    let mut child = ui.new_child(UiBuilder::new().max_rect(slot).id_salt(id.with("slot")));
    child.set_opacity(k * ui.opacity());
    let r = scaled(&mut child, slot.center(), 0.5 + 0.5 * grow.max(0.0), |ui| ui.add_enabled(k > 0.5, button));
    Some(r)
}

/// ▶ (⏸ in a square while it plays) in primary.
/// The ⋮ of a card under the pointer (`shown`): a small filled button at
/// `slot` that grows in, as on the mix cards.
pub fn more_button(ui: &mut Ui, id: Id, shown: bool, slot: Rect) -> Option<Response> {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let colors = if let Some(pill) = crate::glass::surface::overlay_pill(&theme) {
        Colors { container: pill.fill, content: pill.fg, border: pill.stroke.color }
    } else {
        Colors { container: s.surface_container_high, content: s.on_surface, border: Color32::TRANSPARENT }
    };
    let button = IconButton::new(Icon::MoreVert).size(Size::S).style(Style::Filled).colors(colors).tooltip(i18n::common().more).id_salt(id.with("more-btn"));
    grow_button(ui, id.with("more"), shown, slot, button)
}

/// Keeps whether the menu of the card `id`'s ⋮ (`more`) is open, for the
/// card to stay as under the pointer (its ⋮ shown) while it is: read next
/// frame from `id.with("more-open")`.
pub fn keep_more_open(ctx: &egui::Context, id: Id, more: Option<&Response>) {
    let open = more.is_some_and(|m| ctx.data(|d| d.get_temp::<bool>(m.id.with("md3e-menu-open"))).unwrap_or(false));
    ctx.data_mut(|d| d.insert_temp(id.with("more-open"), open));
}

fn play_button(playing: bool, size: Size, tip: &str, salt: impl egui::AsId) -> IconButton {
    let s_icon = if playing { Icon::Pause } else { Icon::PlayArrow };
    let mut b = IconButton::new(s_icon).size(size).style(Style::Filled).filled_icon(true).tooltip(tip).id_salt(salt);
    if playing {
        b = b.shape(Shape::Square);
    }
    b
}

/// The press squish, the state layer and the hover of `resp`.
fn feedback(ui: &Ui, id: Id, resp: &Response, depth: f32) -> (f32, f32, bool) {
    let theme = Theme::get(ui.ctx());
    let suppress = crate::suppress_hover(ui.ctx());
    let pressed = resp.is_pointer_button_down_on() && crate::drag_axis(ui.ctx()) == crate::DragAxis::Undecided;
    let squish = anim::f32(ui.ctx(), id.with("squish"), if pressed { depth } else { 1.0 }, theme.motion.fast_spatial);
    let hover = !suppress && (resp.contains_pointer() || resp.has_focus());
    let target = if pressed {
        state::PRESSED
    } else if !suppress && resp.has_focus() {
        state::FOCUS
    } else if hover {
        state::HOVER
    } else {
        0.0
    };
    let layer = anim::fraction(ui.ctx(), id.with("layer"), target, theme.motion.fast_effects);
    (squish, layer, hover)
}

/// `text` in `role`, wrapped to `width` in at most `rows` rows.
fn text(ui: &Ui, s: &str, role: TypeStyle, color: Color32, width: f32, rows: usize) -> Arc<Galley> {
    super::widgets::wrapped(ui, s, role, color, width, rows)
}

fn line_w(ui: &Ui, s: &str, role: TypeStyle) -> f32 {
    crate::typography::layout(ui.painter(), role.job(s, Color32::WHITE)).size().x
}

/// `rect` with its edges on whole pixels, so a card and the cover flush
/// with its edge start on the same pixel in every column of the grid. Its
/// size is rounded on its own: rounding both edges made a card a pixel
/// wider or narrower as a row scrolled (its cover and its text's wrap
/// shook).
pub fn on_pixels(ui: &Ui, rect: Rect) -> Rect {
    pixel_rect(rect, ui.ctx().pixels_per_point())
}

fn pixel_rect(rect: Rect, ppp: f32) -> Rect {
    let ppp = ppp.max(0.01);
    let f = |v: f32| (v * ppp).round() / ppp;
    Rect::from_min_size(pos2(f(rect.min.x), f(rect.min.y)), vec2(f(rect.width()), f(rect.height())))
}

/// A cover in `rect` cut to the outline a container of `radii` has there
/// (the card's own corners where they share an edge), `zoom` times closer.
fn cover_in(ui: &Ui, rect: Rect, uri: Option<&str>, radii: Radii, fallback: Icon, zoom: f32) {
    crate::components::paint_image_shaped(ui, rect, uri, radii, fallback, zoom, &|_, _| false);
}

/// Covers as a 2×2 mosaic (2 apart) in a square of radius `r`; fewer than
/// four: the first alone. Magnified `zoom` times inside.
pub fn mosaic(ui: &Ui, rect: Rect, covers: &[String], r: f32, gap: f32, zoom: f32) {
    if covers.len() < 4 {
        cover_in(ui, rect, covers.first().map(String::as_str), Radii::all(r), Icon::QueueMusic, zoom);
        return;
    }
    let half = (rect.size() - vec2(gap, gap)) * 0.5;
    for (i, uri) in covers.iter().take(4).enumerate() {
        let (col, row) = ((i % 2) as f32, (i / 2) as f32);
        let q = Rect::from_min_size(rect.min + vec2(col * (half.x + gap), row * (half.y + gap)), half);
        let c = match i {
            0 => Radii([r, 0.0, 0.0, 0.0]),
            1 => Radii([0.0, r, 0.0, 0.0]),
            2 => Radii([0.0, 0.0, 0.0, r]),
            _ => Radii([0.0, 0.0, r, 0.0]),
        };
        cover_in(ui, q, Some(uri), c, Icon::QueueMusic, zoom);
    }
}

/// «Серега Пират, mzlff, MORGENSHTERN и другие»: as many whole names as fit
/// in `rows` lines of `width`, in their order — a name that does not fit is
/// skipped for a shorter one after it; «и …» ends the line. With `new`
/// names: «Серега Пират, mzlff и новое: Пошлая Молли».
pub fn names_line(fits: &dyn Fn(&str) -> bool, names: &[String], new: &[String]) -> String {
    let compose = |mine: &[&str], fresh: &[&str], all_mine: bool| -> String {
        let h = i18n::pages();
        let mut s = String::new();
        if fresh.is_empty() {
            match mine {
                [] => {}
                [a] if all_mine => s.push_str(a),
                [a, b] if all_mine => s = format!("{a}{}{b}", h.and),
                _ if all_mine => {
                    let (last, head) = mine.split_last().unwrap_or((&"", &[]));
                    s = format!("{}{}{last}", head.join(", "), h.and);
                }
                _ => s = format!("{}{}{}", mine.join(", "), h.and, h.and_others),
            }
        } else {
            s = format!("{}{}{}{}", mine.join(", "), h.and, h.and_new, fresh.join(", "));
        }
        s
    };
    // The user's own names, with room for the first new one (when even one
    // name and it do not fit, the new one gives way).
    let own = |fresh: &[&str]| -> Vec<&str> {
        let mut mine: Vec<&str> = Vec::new();
        for (k, n) in names.iter().enumerate() {
            let mut trial = mine.clone();
            trial.push(n);
            let all = k + 1 == names.len() && mine.len() + 1 == names.len();
            if fits(&compose(&trial, fresh, all)) {
                mine = trial;
            }
            if fresh.is_empty() && mine.len() >= 3 {
                // Enough: the line says «и другие» after three.
                break;
            }
        }
        mine
    };
    let first_new: Vec<&str> = new.iter().take(1).map(String::as_str).collect();
    let mut mine = own(&first_new);
    if mine.is_empty() && !first_new.is_empty() {
        mine = own(&[]);
    }
    // Not one whole name fits: the first, cut where the line ends.
    if mine.is_empty()
        && let Some(n) = names.first()
    {
        mine.push(n);
    }
    let all_mine = mine.len() == names.len();
    let mut fresh: Vec<&str> = Vec::new();
    for n in new {
        let mut trial = fresh.clone();
        trial.push(n);
        if fits(&compose(&mine, &trial, all_mine)) {
            fresh = trial;
        }
    }
    compose(&mine, &fresh, all_mine)
}

// ---- Shortcut.

/// The track playing now belongs to `sc`.
fn shortcut_playing(state: &ViewState, sc: &Shortcut) -> bool {
    if !status_active(state.player.status) {
        return false;
    }
    let Some(cur) = state.player.current.as_ref() else { return false };
    match sc {
        Shortcut::Release(r) => cur.release_id == Some(r.id),
        Shortcut::Artist(a) => cur.artist_id() == Some(a.id),
        Shortcut::Playlist(p, _) => {
            state.player.context_page == Some(Route::Playlist(p.id))
                || matches!(&state.player.origin, nikgob_view::QueueOrigin::Playlist(name) if name == &p.name)
                || (p.id == nikgob_view::LIKED_PLAYLIST && matches!(state.player.origin, nikgob_view::QueueOrigin::Liked))
        }
    }
}

/// A shortcut: 72 high, the cover flush with the edge (a playlist:
/// a 2×2 mosaic; an artist: a circle 56 inset 8), the name in two lines and
/// a quiet line; the equalizer while it plays. A click opens it, ▶ on the
/// cover plays it.
pub fn shortcut(ui: &mut Ui, cell: Rect, sc: &Shortcut, st: &ViewState, i: usize, out: &mut Vec<Command>) -> Option<Route> {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let ct = crate::glass::surface::card(&theme, 0, false);
    let rt = crate::glass::surface::row(&theme, false);
    let cell = on_pixels(ui, cell);
    let id = ui.id().with(("home-shortcut", i));
    let resp = ui.interact(cell, id, Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
    let (squish, layer, hover) = feedback(ui, id, &resp, 0.98);
    let r = match ct {
        Some(c) => if crate::glass::sea(ui.ctx()) { 14.0 } else { c.radius },
        None => shape::MEDIUM,
    };
    let playing = shortcut_playing(st, sc);
    let (title, sub, route, play) = match sc {
        Shortcut::Release(a) => (
            a.title.clone(),
            a.artist.clone(),
            Route::Release(a.id),
            Command::PlayRelease { id: a.id, start: None, shuffle: false },
        ),
        Shortcut::Playlist(p, _) => {
            let n = u64::from(p.track_count);
            (
                p.display_name().to_owned(),
                format!("{} · {}", i18n::library().playlist_label, i18n::tracks_count(n)),
                Route::Playlist(p.id),
                Command::PlayPlaylist { id: p.id, start: None, shuffle: false },
            )
        }
        Shortcut::Artist(a) => {
            (a.name.clone(), super::widgets::artist_kind(a), Route::Artist(a.id), Command::PlayArtist { id: a.id, shuffle: false })
        }
    };
    let cover = Rect::from_min_size(cell.min, vec2(cell.height(), cell.height()));
    // A phone's quick pick (home::COMPACT_BELOW): a line each for the name
    // and its line, what plays marked on the cover.
    let compact = cell.height() < super::home::SHORTCUT_H - 1.0;
    let clicked_play = scaled(ui, cell.center(), squish, |ui| {
        let hk = (layer / state::HOVER).clamp(0.0, 1.0);
        let card_fill = ct.map_or(s.surface_container, |c| crate::lerp_color(c.fill, c.fill_hover, hk));
        paint::container(ui.painter(), cell, Radii::all(r), card_fill, egui::Stroke::NONE);
        let square_cover = match sc {
            Shortcut::Release(a) => {
                let uri = a.cover.as_ref().map(|c| c.uri());
                cover_in(ui, cover, uri.as_deref(), Radii::sides(r, 0.0), Icon::Album, 1.0);
                true
            }
            Shortcut::Playlist(p, covers) => {
                let uris: Vec<String> = covers.iter().map(|c| c.uri()).collect();
                if uris.len() >= 4 {
                    // The mosaic keeps the tile's corners at the left; its
                    // four pictures meet without a seam.
                    let mid = cover.center();
                    let seam = |a: Pos2, b: Pos2| {
                        let on = |v: f32, m: f32| (v - m).abs() < 0.01;
                        (on(a.x, mid.x) && on(b.x, mid.x)) || (on(a.y, mid.y) && on(b.y, mid.y))
                    };
                    for (k, u) in uris.iter().take(4).enumerate() {
                        let min = pos2(if k % 2 == 0 { cover.left() } else { mid.x }, if k / 2 == 0 { cover.top() } else { mid.y });
                        let max = pos2(if k % 2 == 0 { mid.x } else { cover.right() }, if k / 2 == 0 { mid.y } else { cover.bottom() });
                        let c = match k {
                            0 => Radii([r, 0.0, 0.0, 0.0]),
                            2 => Radii([0.0, 0.0, 0.0, r]),
                            _ => Radii::all(0.0),
                        };
                        crate::components::paint_image_shaped(ui, Rect::from_min_max(min, max), Some(u), c, Icon::QueueMusic, 1.0, &seam);
                    }
                } else {
                    let uri = p.cover.as_ref().map(|c| c.uri()).or_else(|| uris.first().cloned());
                    cover_in(ui, cover, uri.as_deref(), Radii::sides(r, 0.0), Icon::QueueMusic, 1.0);
                }
                true
            }
            Shortcut::Artist(a) => {
                let circle = cover.shrink(8.0);
                super::widgets::artist_picture(ui, a, circle);
                false
            }
        };
        if let Some(c) = ct {
            if square_cover && c.cover_rim.width > 0.0 && c.cover_rim.color.a() > 0 {
                paint::container(ui.painter(), cover, Radii::sides(r, 0.0), Color32::TRANSPARENT, c.cover_rim);
            }
            let stroke = egui::Stroke::new(
                c.stroke.width + (c.stroke_hover.width - c.stroke.width) * hk,
                crate::lerp_color(c.stroke.color, c.stroke_hover.color, hk),
            );
            paint::container(ui.painter(), cell, Radii::all(r), Color32::TRANSPARENT, stroke);
            if layer > state::HOVER {
                paint::state_layer(ui.painter(), cell, Radii::all(r), s.on_surface, layer - state::HOVER);
            }
        } else {
            paint::state_layer(ui.painter(), cell, Radii::all(r), s.on_surface, layer);
        }
        // The name and the line, centred as a block.
        let left = cover.right() + if compact { 12.0 } else { 16.0 };
        let trail = if compact { 12.0 } else if playing { 48.0 } else { 16.0 };
        let w = (cell.right() - trail - left).max(10.0);
        let active_c = rt.map_or(s.primary, |t| t.active_fg);
        let name_c = if playing { active_c } else { s.on_surface };
        let name = text(ui, &title, TypeRole::TitleSmall.style(), name_c, w, if compact { 1 } else { 2 });
        let line = text(ui, &sub, TypeRole::BodySmall.style(), s.on_surface_variant, w, 1);
        let h = name.size().y + line.size().y;
        let y = cell.center().y - h / 2.0;
        ui.painter().galley(pos2(left, y), name.clone(), name_c);
        ui.painter().galley(pos2(left, y + name.size().y), line, s.on_surface_variant);
        if playing && compact {
            let c = cover.center();
            let scrim = rt.map_or(Color32::from_black_alpha(110), |t| t.cover_scrim);
            ui.painter().circle_filled(c, 16.0, scrim);
            let slot = Rect::from_center_size(c, vec2(32.0, 32.0));
            crate::components::Equalizer::new(id.with("eq"), Color32::WHITE).size(18.0).playing(true).paint_at(ui, slot);
        } else if playing {
            let slot = Rect::from_center_size(pos2(cell.right() - 16.0 - 16.0, cell.center().y), vec2(32.0, 32.0));
            crate::components::Equalizer::new(id.with("eq"), active_c).size(20.0).playing(true).paint_at(ui, slot);
        }
        let slot = Rect::from_center_size(cover.center(), vec2(40.0, 40.0));
        grow_button(ui, id.with("play"), hover, slot, play_button(false, Size::S, &i18n::pages::fmt_play_quoted(&title), id.with("play-btn")))
            .is_some_and(|r| r.clicked())
    });
    let menu_route = match sc {
        Shortcut::Release(a) => super::widgets::release_menu(&resp, a, out),
        Shortcut::Artist(a) => {
            super::widgets::artist_menu(&resp, a, out);
            None
        }
        Shortcut::Playlist(p, _) => {
            super::widgets::playlist_menu_at(&resp, p, None, out);
            None
        }
    };
    if clicked_play {
        out.push(play);
        return None;
    }
    if resp.clicked() {
        return Some(route);
    }
    menu_route
}

// ---- Mix.

/// The rows `t` takes in `role` at `width`.
fn rows_at(ui: &Ui, t: &str, role: TypeStyle, width: f32) -> usize {
    let mut job = egui::text::LayoutJob::single_section(t.to_owned(), role.text_format(Color32::WHITE));
    job.wrap.max_width = width;
    crate::typography::layout(ui.painter(), job).rows.len()
}

/// What a click on a mix's card does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MixClick {
    /// Opens its page (▶ plays it).
    List,
    /// Plays it.
    Play,
    /// Starts «Моя волна» with the card's filter (▶ too); its list stays
    /// in ⋮ («Карточки в „Миксах для тебя“»).
    Wave,
}

impl MixClick {
    /// The choices of «Карточки в „Миксах для тебя“», in its order.
    pub const ALL: [Self; 3] = [Self::Wave, Self::List, Self::Play];

    /// What «Карточки в „Миксах для тебя“» is set to. The one choice is kept
    /// in two prefs ([`nikgob_view::Prefs::mix_cards_wave`] and the older
    /// [`nikgob_view::Prefs::mix_click_opens_list`]): the older switch
    /// turned off, a click that plays, was the user's own choice and stays.
    pub fn chosen(prefs: &nikgob_view::Prefs) -> Self {
        if !prefs.mix_click_opens_list {
            Self::Play
        } else if prefs.mix_cards_wave {
            Self::Wave
        } else {
            Self::List
        }
    }

    /// Sets the choice: both prefs at once, so they never disagree.
    pub fn choose(self, prefs: &mut nikgob_view::Prefs) {
        prefs.mix_cards_wave = self == Self::Wave;
        prefs.mix_click_opens_list = self != Self::Play;
    }

    /// How a card that starts no wave answers (what played, a world's
    /// mixes): it opens its list when the cards start waves.
    pub fn listed(prefs: &nikgob_view::Prefs) -> Self {
        match Self::chosen(prefs) {
            Self::Wave => Self::List,
            c => c,
        }
    }

    /// How a card of mix `key` of «Миксы для тебя» answers under `prefs`:
    /// as the choice says; what played and a world's mixes are no wave.
    pub fn of(prefs: &nikgob_view::Prefs, key: nikgob_view::MixKey) -> Self {
        if matches!(key, nikgob_view::MixKey::OnRepeat | nikgob_view::MixKey::World(_)) { Self::listed(prefs) } else { Self::chosen(prefs) }
    }
}

/// A mix of «Миксы для тебя»: the cover of its leading artist's
/// album cut to a Material shape of the mix's own on a tonal tile, its name
/// and its artists in a line each under it, as «Любимые» has them. A click
/// opens its page (of the world `world`'s page for its mixes), plays it or
/// starts its wave (`click`); under the pointer ⋮ at the top and ▶ at the
/// bottom grow in and the cover comes a little closer; while it plays the
/// name is primary and ⏸ stays in a square. With `can_blend` ⋮ offers
/// «Смешать с…» (the sheet of the other profiles).
#[allow(clippy::too_many_arguments)]
pub fn mix(
    ui: &mut Ui,
    cell: Rect,
    l: &LaneCard,
    with_new: bool,
    can_blend: bool,
    playing: bool,
    status: Status,
    click: MixClick,
    world: Option<&str>,
    out: &mut Vec<Command>,
) -> Option<Route> {
    let opens_list = click == MixClick::List;
    let s = Theme::get(ui.ctx()).scheme;
    let theme = Theme::get(ui.ctx());
    let id = ui.id().with(("home-mix", l.key));
    // The texts are fitted to the width before it is put on whole pixels:
    // snapped, it changes by a pixel as the row scrolls, and a line that
    // just fits would change its names back and forth.
    let text_w = cell.width().floor();
    let cell = on_pixels(ui, cell);
    let art = Rect::from_min_size(cell.min, vec2(cell.width(), cell.width()));
    let resp = ui.interact(cell, id, Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
    let menu_open = ui.ctx().data(|d| d.get_temp::<bool>(id.with("more-open"))).unwrap_or(false);
    let (squish, layer, hover) = feedback(ui, id, &resp, 0.96);
    let hover = hover || menu_open;
    let hover_k = anim::fraction(ui.ctx(), id.with("zoom"), f32::from(u8::from(hover)), theme.motion.default_effects);
    let zoom = 1.0 + 0.06 * hover_k;
    // Up to 3 distinct album covers reflecting the mix's songs and artists.
    let mut covers: Vec<String> = Vec::with_capacity(3);
    for c in &l.covers {
        let u = c.uri();
        if !covers.contains(&u) {
            covers.push(u);
            if covers.len() == 3 {
                break;
            }
        }
    }
    let mut r = shape::LARGE;
    let (cut, base_tile) = mix_look(l, &s);
    let layout = mix_layout(l.key, &l.title);
    let (mut tile, mut accent, mut echo) = mix_palette(l, base_tile, &s);
    let mut tile_rim = egui::Stroke::NONE;
    if let Some(tw) = crate::glass::surface::tile_wash(&theme, accent, false, false) {
        r = tw.radius;
        tile = tw.fill;
        let mix_k = if crate::glass::sea(ui.ctx()) { 0.34 } else { 0.45 };
        accent = crate::lerp_color(tw.fill, accent, mix_k);
        echo = crate::lerp_color(tw.fill, echo, mix_k * 0.8);
        tile_rim = if tw.stroke.width > 0.0 && tw.stroke.color.a() > 0 {
            tw.stroke
        } else {
            crate::glass::surface::card(&theme, 0, false).map_or(egui::Stroke::NONE, |c| c.cover_rim)
        };
    }
    // A blend's name too long for its line says a shorter form of it, the
    // whole in the name's tooltip.
    let title_role = TypeRole::TitleMedium.style();
    let full_title = l.title.as_str();
    let title = std::iter::once(full_title)
        .chain(l.short_titles.iter().map(String::as_str))
        .find(|t| rows_at(ui, t, title_role, text_w) <= 1)
        .or_else(|| l.short_titles.last().map(String::as_str))
        .unwrap_or(full_title);
    let mut play = false;
    let mut more: Option<Response> = None;
    // While the mix plays its outline turns, as the player's cover does
    // (the picture stays upright), and comes to rest when it stops.
    let spin = turn_while(ui.ctx(), id, playing && status == Status::Playing, ui.is_rect_visible(cell));
    scaled(ui, art.center(), squish, |ui| {
        paint::container(ui.painter(), art, Radii::all(r), tile, egui::Stroke::NONE);
        paint_mix_artwork(ui, art, r, layout, cut, &covers, tile, accent, echo, &s, zoom, hover_k, spin);
        paint::state_layer(ui.painter(), art, Radii::all(r), s.on_surface, layer);
        if tile_rim.width > 0.0 && tile_rim.color.a() > 0 {
            paint::container(ui.painter(), art, Radii::all(r), Color32::TRANSPARENT, tile_rim);
        }
        let d = Size::M.height();
        let slot = Rect::from_min_size(art.max - vec2(8.0 + d, 8.0 + d), vec2(d, d));
        let tip: std::borrow::Cow<'static, str> = if playing {
            std::borrow::Cow::Borrowed(i18n::pages().pause)
        } else if hover {
            std::borrow::Cow::Owned(i18n::pages::fmt_play_quoted(full_title))
        } else {
            std::borrow::Cow::Borrowed("")
        };
        if let Some(b) = grow_button(ui, id.with("play"), hover || playing, slot, play_button(playing, Size::M, &tip, id.with("play-btn"))) {
            play = b.clicked();
        }
        let m = Size::S.height();
        let slot = Rect::from_min_size(pos2(art.right() - 8.0 - m, art.top() + 8.0), vec2(m, m));
        more = more_button(ui, id, hover, slot);
    });
    let title_c = if playing {
        crate::glass::surface::row(&theme, false).map_or(s.primary, |rt| rt.active_fg)
    } else {
        s.on_surface
    };
    let name = text(ui, title, title_role, title_c, text_w, 1);
    let name_rect = Rect::from_min_size(pos2(cell.left(), art.bottom() + 8.0), vec2(cell.width(), TITLE_LINE));
    ui.painter().galley(name_rect.min, name, title_c);
    // Over the name: the whole of it when it is shortened; elsewhere why
    // the mix is offered.
    if title != full_title && resp.hover_pos().is_some_and(|p| name_rect.contains(p)) {
        resp.clone().md3_tooltip(full_title, None);
    } else if let Some(why) = &l.why {
        resp.clone().md3_tooltip(why, None);
    }
    let role = TypeRole::BodyMedium.style();
    let fits = |t: &str| rows_at(ui, t, role, text_w) <= 1;
    let new: &[String] = if with_new { &l.new_artists } else { &[] };
    let line = names_line(&fits, &l.artists, new);
    let g = text(ui, &line, role, s.on_surface_variant, text_w, 1);
    ui.painter().galley(pos2(cell.left(), name_rect.bottom()), g, s.on_surface_variant);

    if crate::is_card_click_suppressed(ui.ctx()) {
        return None;
    }
    let items = mix_items(l, can_blend, !opens_list, false);
    let wave = click == MixClick::Wave;
    let mut picked = mix_menu(id.with("ctx"), l, &items).context_menu(&resp);
    if let Some(m) = &more {
        picked = picked.or(mix_menu(id.with("more-menu"), l, &items).align_right(true).attach(m));
    }
    let open = Menu::item_rects(ui.ctx(), id.with("more-menu")).is_some();
    ui.ctx().data_mut(|d| d.insert_temp(id.with("more-open"), open));
    let mut nav = picked.and_then(|k| mix_do(ui.ctx(), l, items[k], world, out));
    let card = resp.clicked() && more.as_ref().is_none_or(|m| !m.clicked());
    if card && opens_list && !play {
        nav = Some(mix_route(l, world));
    } else if play || card {
        if playing && status_active(status) {
            out.push(Command::Pause);
        } else if wave {
            out.push(Command::PlayWave { preset: Some(l.key) });
        } else {
            out.push(Command::PlayMix { id: l.id() });
        }
    }
    nav
}

/// One turn of a playing mix's outline takes this long.
pub const MIX_TURN_S: f32 = 14.0;

/// The angle of the outline of the card `id` that turns while `turning`
/// (its mix plays): it speeds up and slows down on the effects spring and
/// stays where it stopped; still with less motion. Out of sight (`seen`
/// false: a row below the window) it asks for no frames.
pub fn turn_while(ctx: &egui::Context, id: Id, turning: bool, seen: bool) -> f32 {
    let theme = Theme::get(ctx);
    let on = turning && !theme.reduced_motion;
    let run = anim::fraction(ctx, id.with("spin-run"), f32::from(u8::from(on)), theme.motion.default_effects);
    let now = anim::now(ctx);
    let spin = ctx.data_mut(|d| {
        let (t, a) = d.get_temp::<(f64, f32)>(id.with("spin")).unwrap_or((now, 0.0));
        let a = (a + run.max(0.0) * ((now - t) as f32).clamp(0.0, 0.1) * std::f32::consts::TAU / MIX_TURN_S) % std::f32::consts::TAU;
        d.insert_temp(id.with("spin"), (now, a));
        a
    });
    if run > 0.001 && seen {
        ctx.request_repaint();
    }
    spin
}

/// A period of the heart of «Любимые»: 66 beats a minute.
const HEART_PERIOD: f32 = 60.0 / 66.0;
/// The spring a beat of the heart is a push of (default spatial).
const HEART_SPRING: nikgob_motion::Spring = nikgob_motion::tokens::EXPRESSIVE_DEFAULT_SPATIAL;
/// A beat lasts until the spring pushed from rest comes back to it: half
/// its damped period, π / (√380 · 0.6).
const HEART_LOBE: f32 = 0.2686;
/// The push that brings the spring to 1 at its crest (55 ms in).
const HEART_PUSH: f32 = 45.5;
/// The softer beat comes this long after the first.
const HEART_SECOND: f32 = 0.24;
/// How much bigger the heart is under the pointer, at a full beat while
/// «Любимые» plays and at a beat for a liked song; never more than
/// `HEART_MAX` together.
const HEART_HOVER: f32 = 0.07;
const HEART_PLAY: f32 = 0.12;
const HEART_LIKED: f32 = 0.12;
const HEART_MAX: f32 = 1.14;
/// How far the heart's colour goes to primary at a full beat.
const HEART_WARM: f32 = 0.28;
/// Gentle remote-playback fallback amplitude when local bass audio is absent.
const HEART_REMOTE_FALLBACK: f32 = 0.55;

/// Real-time bass envelope and beat-onset follower for the «Любимые» heart.
#[derive(Clone, Copy, Debug, Default)]
struct BassPulse {
    /// Slow adaptive rolling bass baseline (0..1) so loud and quiet tracks both punch.
    avg: f32,
    /// Previous frame's bass energy for transient onset detection.
    prev: f32,
    /// Fast-attack / smooth-decay output envelope (0..1).
    level: f32,
}

impl BassPulse {
    fn step(&mut self, bass: f32, dt: f32, active: bool) -> f32 {
        let dt = dt.clamp(0.0, 0.1);
        let bass = if active && bass.is_finite() { bass.clamp(0.0, 1.0) } else { 0.0 };
        let alpha = |tau: f32| if dt <= 0.0 { 0.0 } else { 1.0 - (-dt / tau).exp() };
        if !active {
            self.level += (0.0 - self.level) * alpha(0.14);
            self.avg += (0.0 - self.avg) * alpha(0.35);
            self.prev = 0.0;
            if self.level < 1e-4 {
                self.level = 0.0;
            }
            return self.level;
        }
        self.avg += (bass - self.avg) * alpha(0.45);
        let excess = (bass - self.avg).max(0.0);
        let slope = (bass - self.prev).max(0.0);
        self.prev = bass;
        // Modest low-end body plus punchy transient kick so beats pump organically.
        let body = (bass * 0.50).clamp(0.0, 0.45);
        let kick = (excess * 2.6 + slope * 3.2).clamp(0.0, 1.0);
        let target = (body + kick * 0.85).clamp(0.0, 1.0);
        let tau = if target > self.level { 0.022 } else { 0.16 };
        self.level += (target - self.level) * alpha(tau);
        self.level.clamp(0.0, 1.0)
    }
}

/// One double beat of the heart `dt` seconds after it started: a beat and
/// a softer one after it, each a push of the default spatial spring (a
/// quick rise, a longer give back), 0 before and after.
fn heartbeat_once(dt: f32) -> f32 {
    let push = |u: f32| if (0.0..HEART_LOBE).contains(&u) { HEART_SPRING.solve(0.0, HEART_PUSH, u).0.max(0.0) } else { 0.0 };
    (push(dt) + 0.55 * push(dt - HEART_SECOND)).clamp(0.0, 1.0)
}

/// How much bigger the heart of «Любимые» is at `t` seconds of its beat: a
/// calm heartbeat (66 a minute), a beat and a softer one after it, 0 at
/// rest between them.
pub fn heartbeat(t: f32) -> f32 {
    heartbeat_once(t.rem_euclid(HEART_PERIOD))
}

/// Where in its period the heart's beat is after `dt` more seconds from
/// `phase`. While «Любимые» plays (`song_s`: where the song is) it goes on
/// with the song and catches up with it in a moment after a seek; on a
/// pause it slows with the beat's fade (`run`) and stays where it stopped,
/// so it never jumps.
fn heart_phase(phase: f32, dt: f32, run: f32, song_s: Option<f32>) -> f32 {
    let p = match song_s {
        Some(song) => {
            let p = phase + dt;
            let mut off = (song - p).rem_euclid(HEART_PERIOD);
            if off > HEART_PERIOD / 2.0 {
                off -= HEART_PERIOD;
            }
            p + off * (dt * 8.0).min(1.0)
        }
        None => phase + run.max(0.0) * dt,
    };
    p.rem_euclid(HEART_PERIOD)
}

/// The heart's scale: grown under the pointer (`grow`), with the beat while
/// it plays (`play`) or a liked song's beat (`liked`) over it, never past
/// `HEART_MAX`.
fn heart_scale(grow: f32, play: f32, liked: f32) -> f32 {
    (1.0 + HEART_HOVER * grow + (HEART_PLAY * play).max(HEART_LIKED * liked)).min(HEART_MAX)
}

/// What the card saw of the number of liked songs (`seen`: on which pass and
/// how many) after pass `pass` with `n`, and whether a song was just liked:
/// more than on a pass right before. The first pass of a visit to the page
/// (none right before) and fewer songs beat nothing; a second card drawn on
/// the same pass (a cross-fade) changes nothing.
fn liked_grew(seen: Option<(u64, u32)>, pass: u64, n: u32) -> ((u64, u32), bool) {
    match seen {
        Some(s) if s.0 == pass => (s, false),
        Some((at, was)) => ((pass, n), pass <= at + 2 && n > was),
        None => ((pass, n), false),
    }
}

/// «Моя волна» in «Миксы для тебя», right after «Любимые»: its
/// own tertiary container (the mixes' tiles never take it), a wave across
/// it that runs while the wave plays, its name under it. A click starts
/// the wave (⏸ while it plays, ▶ again after); ▶ grows in under the
/// pointer as on a mix.
pub fn wave(ui: &mut Ui, cell: Rect, playing: bool, ours: bool, status: Status, out: &mut Vec<Command>) {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let id = ui.id().with("home-wave");
    let cell = on_pixels(ui, cell);
    let art = Rect::from_min_size(cell.min, vec2(cell.width(), cell.width()));
    let resp = ui.interact(cell, id, Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
    let (squish, layer, hover) = feedback(ui, id, &resp, 0.96);
    let (r, bg, fg, tile_stroke) = if let Some(tw) = crate::glass::surface::tile_wash(&theme, s.tertiary, false, true) {
        (tw.radius, tw.fill, tw.fg, tw.stroke)
    } else {
        (shape::LARGE, s.tertiary_container, s.on_tertiary_container, egui::Stroke::NONE)
    };
    // The wave runs while it plays (and drifts slowly under the pointer),
    // and settles when it stops.
    let pointed = !crate::suppress_hover(ui.ctx()) && resp.hovered() && !playing;
    let target = if theme.reduced_motion {
        0.0
    } else if playing && status == Status::Playing {
        1.0
    } else if pointed {
        0.35
    } else {
        0.0
    };
    let run = anim::fraction(ui.ctx(), id.with("run"), target, theme.motion.default_effects);
    let now = anim::now(ui.ctx());
    let phase = ui.ctx().data_mut(|d| {
        let (t, p) = d.get_temp::<(f64, f32)>(id.with("phase")).unwrap_or((now, 0.0));
        let p = p + run * ((now - t) as f32).min(0.1) * std::f32::consts::TAU * 0.8;
        d.insert_temp(id.with("phase"), (now, p % std::f32::consts::TAU));
        p
    });
    if run > 0.001 {
        ui.ctx().request_repaint();
    }
    let play = scaled(ui, art.center(), squish, |ui| {
        paint::container(ui.painter(), art, Radii::all(r), bg, tile_stroke);
        // Two periods of a sine across the middle, its swell a little
        // higher while it plays.
        let w = art.width() * 0.62;
        // The swell breathes a little while it plays.
        let breath = 0.5 + 0.5 * (now as f32 * std::f32::consts::TAU * 0.25).sin();
        let amp = art.height() * (0.07 + run * (0.02 + 0.02 * breath));
        let left = art.center().x - w / 2.0;
        let points: Vec<Pos2> = (0..=48)
            .map(|k| {
                let x = k as f32 / 48.0;
                pos2(left + x * w, art.center().y + amp * (x * std::f32::consts::TAU * 2.0 + phase).sin())
            })
            .collect();
        let stroke = (art.width() * 0.045).clamp(4.0, 10.0);
        ui.painter().add(egui::Shape::line(points, egui::Stroke::new(stroke, fg)));
        let dot = stroke * 0.5;
        for x in [left, left + w] {
            let k = (x - left) / w;
            let y = art.center().y + amp * (k * std::f32::consts::TAU * 2.0 + phase).sin();
            ui.painter().circle_filled(pos2(x, y), dot, fg);
        }
        paint::state_layer(ui.painter(), art, Radii::all(r), s.on_surface, layer);
        let d = Size::M.height();
        let slot = Rect::from_min_size(art.max - vec2(8.0 + d, 8.0 + d), vec2(d, d));
        let tip = if playing { i18n::pages().pause } else { &i18n::pages::fmt_play_quoted(i18n::home_recs().my_wave) };
        grow_button(ui, id.with("play"), hover || playing, slot, play_button(playing, Size::M, tip, id.with("play-btn"))).is_some_and(|b| b.clicked())
    });
    let name_c = if playing {
        crate::glass::surface::row(&theme, false).map_or(s.primary, |rt| rt.active_fg)
    } else {
        s.on_surface
    };
    let name = text(ui, i18n::home_recs().my_wave, TypeRole::TitleMedium.style(), name_c, cell.width(), 1);
    ui.painter().galley(pos2(cell.left(), art.bottom() + 8.0), name, name_c);
    if !crate::is_card_click_suppressed(ui.ctx()) && (play || resp.clicked()) {
        out.push(if playing && status_active(status) {
            Command::Pause
        } else if ours {
            Command::TogglePlay
        } else {
            Command::PlayWave { preset: None }
        });
    }
}

/// Expressive composition variants for multi-cover mix tiles so adjacent mixes
/// in a row each have a distinct, balanced silhouette while keeping the two
/// satellite badges well separated from each other and keeping top-right ⋮
/// and bottom-right ▶ clear.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum MixLayout {
    /// Diagonal pair: top-left squircle + lower-right circle across the hero.
    LeftPair,
    /// Wide split crown: top-left squircle + top-right clover over a lowered hero.
    TopDeck,
    /// Editorial top-right leaf + bottom-left rounded card around centered hero.
    Diagonal,
    /// Opposite sides: upper-right circle + lower-left card around centered hero.
    RightArc,
    /// Two wide-fanned album sleeves peeking from behind a foreground hero cutout.
    Cascade,
    /// Bottom-left cookie + mid-right card balanced across an elevated hero.
    BottomPills,
}

impl MixLayout {
    const ALL: [Self; 6] = [
        Self::LeftPair,
        Self::TopDeck,
        Self::Diagonal,
        Self::RightArc,
        Self::Cascade,
        Self::BottomPills,
    ];
}

struct FnvHasher(u64);

impl std::hash::Hasher for FnvHasher {
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= u64::from(b);
            self.0 = self.0.wrapping_mul(0x1000_0000_01b3);
        }
    }

    fn finish(&self) -> u64 {
        let mut x = self.0;
        x ^= x >> 30;
        x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
        x ^= x >> 27;
        x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
        x ^ (x >> 31)
    }
}

/// Deterministic composition picked from a mix's identity and title.
fn mix_layout(key: nikgob_view::MixKey, title: &str) -> MixLayout {
    use std::hash::{Hash, Hasher};
    let mut h = FnvHasher(0xcbf2_9ce4_8422_2325);
    key.hash(&mut h);
    title.hash(&mut h);
    let idx = (h.finish() as usize) % MixLayout::ALL.len();
    MixLayout::ALL[idx]
}

fn paint_badge_rect(ui: &mut Ui, center: Pos2, size: Vec2, radii: Radii, tile: Color32, uri: &str, zoom: f32) {
    let ring = Rect::from_center_size(center, size + vec2(5.0, 5.0));
    let badge = Rect::from_center_size(center, size);
    let outer = Radii([
        radii.0[0] + 2.5,
        radii.0[1] + 2.5,
        radii.0[2] + 2.5,
        radii.0[3] + 2.5,
    ]);
    paint::container(ui.painter(), ring, outer, tile, egui::Stroke::NONE);
    cover_in(ui, badge, Some(uri), radii, Icon::Album, zoom);
}

#[allow(clippy::too_many_arguments)]
fn paint_badge_shape(
    ui: &mut Ui,
    center: Pos2,
    sz: f32,
    shape: nikgob_shapes::MaterialShape,
    angle: f32,
    tile: Color32,
    surface: Color32,
    fg: Color32,
    uri: &str,
) {
    let ring = Rect::from_center_size(center, vec2(sz + 5.0, sz + 5.0));
    let badge = Rect::from_center_size(center, vec2(sz, sz));
    crate::components::paint_shape_avatar_turned(ui, ring, None, "", shape, tile, Color32::TRANSPARENT, angle);
    crate::components::paint_shape_avatar_turned(ui, badge, Some(uri), "", shape, surface, fg, angle);
}

/// Normalized `(center, diameter)` positions of the two satellite covers for
/// each [`MixLayout`] at rest (`hover_k = 0`), kept well separated so badges
/// never crowd or collide.
#[cfg(test)]
fn mix_badge_geometry(layout: MixLayout) -> ((f32, f32, f32), (f32, f32, f32)) {
    match layout {
        MixLayout::LeftPair => ((0.21, 0.22, 0.27), (0.78, 0.68, 0.25)),
        MixLayout::TopDeck => ((0.21, 0.21, 0.26), (0.76, 0.25, 0.25)),
        MixLayout::Diagonal => ((0.76, 0.24, 0.26), (0.22, 0.77, 0.28)),
        MixLayout::RightArc => ((0.78, 0.25, 0.25), (0.20, 0.64, 0.26)),
        MixLayout::Cascade => ((0.23, 0.27, 0.36), (0.77, 0.31, 0.34)),
        MixLayout::BottomPills => ((0.22, 0.78, 0.26), (0.78, 0.40, 0.25)),
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_mix_artwork(
    ui: &mut Ui,
    art: Rect,
    corner_radius: f32,
    layout: MixLayout,
    cut: nikgob_shapes::MaterialShape,
    covers: &[String],
    tile: Color32,
    accent: Color32,
    echo: Color32,
    s: &crate::ColorScheme,
    zoom: f32,
    hover_k: f32,
    spin: f32,
) {
    use nikgob_shapes::MaterialShape as M;
    let w = art.width();
    let h = art.height();
    let fan = 3.5 * hover_k;

    // Expressive tonal backdrop glows tailored to each layout's balance,
    // clipped geometrically to the tile's rounded outline so glows never
    // bleed into square corners.
    {
        let rad = w * 0.62;
        let (p1, p2) = match layout {
            MixLayout::LeftPair => ((0.14, 0.16), (0.88, 0.88)),
            MixLayout::TopDeck => ((0.84, 0.16), (0.16, 0.86)),
            MixLayout::Diagonal => ((0.16, 0.84), (0.86, 0.18)),
            MixLayout::RightArc => ((0.86, 0.45), (0.14, 0.72)),
            MixLayout::Cascade => ((0.50, 0.14), (0.50, 0.90)),
            MixLayout::BottomPills => ((0.20, 0.86), (0.82, 0.20)),
        };
        let clip = paint::rounded_rect_points(art, Radii::all(corner_radius));
        paint::circle_in_clip(ui.painter(), &clip, pos2(art.left() + w * p1.0, art.top() + h * p1.1), rad, accent.gamma_multiply(0.24));
        paint::circle_in_clip(ui.painter(), &clip, pos2(art.left() + w * p2.0, art.top() + h * p2.1), rad * 0.85, echo.gamma_multiply(0.22));
    }

    let placeholder_bg = crate::lerp_color(s.surface_container_high, s.secondary_container, 0.35);
    let multi = covers.len() >= 2;
    let hero_only = |ui: &mut Ui, center: Pos2, scale: f32, halo_offset: f32, cutout: bool| {
        let halo_col = if cutout { tile } else { echo.gamma_multiply(0.42) };
        let halo_rect = Rect::from_center_size(center, art.size() * (scale + 0.06) * zoom);
        crate::components::paint_shape_avatar_turned(ui, halo_rect, None, "", cut, halo_col, Color32::TRANSPARENT, spin + halo_offset);
        let inner = Rect::from_center_size(center, art.size() * scale * zoom);
        crate::components::paint_shape_avatar_turned(
            ui,
            inner,
            covers.first().map(String::as_str),
            "",
            cut,
            placeholder_bg,
            s.on_secondary_container,
            spin,
        );
        if covers.is_empty() {
            let note_sz = (inner.width().min(inner.height()) * 0.36).clamp(18.0, 48.0);
            Icon::MusicNote
                .widget(true, s.on_secondary_container.gamma_multiply(0.72), note_sz)
                .paint_at(ui, Rect::from_center_size(inner.center(), vec2(note_sz, note_sz)));
        }
    };

    if !multi {
        hero_only(ui, art.center(), 0.80, 0.25, false);
        return;
    }

    match layout {
        MixLayout::LeftPair => {
            hero_only(ui, art.center() + vec2(-w * 0.02, h * 0.02), 0.71, 0.25, false);
            if let Some(second) = covers.get(1) {
                let sz = w * 0.27;
                let c = pos2(art.left() + w * 0.21 - fan, art.top() + h * 0.22 - fan);
                paint_badge_rect(ui, c, vec2(sz, sz), Radii::all(sz * 0.28), tile, second, zoom);
            }
            if let Some(third) = covers.get(2) {
                let sz = w * 0.25;
                let c = pos2(art.left() + w * 0.78 + fan * 0.7, art.top() + h * 0.68 + fan * 0.5);
                paint_badge_rect(ui, c, vec2(sz, sz), Radii::all(sz * 0.5), tile, third, zoom);
            }
        }
        MixLayout::TopDeck => {
            hero_only(ui, art.center() + vec2(0.0, h * 0.07), 0.71, -0.22, false);
            if let Some(second) = covers.get(1) {
                let sz = w * 0.26;
                let c = pos2(art.left() + w * 0.21 - fan, art.top() + h * 0.21 - fan);
                paint_badge_rect(ui, c, vec2(sz, sz), Radii::all(sz * 0.34), tile, second, zoom);
            }
            if let Some(third) = covers.get(2) {
                let sz = w * 0.25;
                let c = pos2(art.left() + w * 0.76 + fan * 0.6, art.top() + h * 0.25 - fan * 0.7);
                paint_badge_shape(ui, c, sz, M::Clover4Leaf, -spin * 0.5, tile, placeholder_bg, s.on_secondary_container, third);
            }
        }
        MixLayout::Diagonal => {
            hero_only(ui, art.center(), 0.72, 0.30, false);
            if let Some(second) = covers.get(1) {
                let sz = w * 0.26;
                let c = pos2(art.left() + w * 0.76 + fan * 0.7, art.top() + h * 0.24 - fan * 0.7);
                let leaf = Radii([sz * 0.42, sz * 0.18, sz * 0.42, sz * 0.18]);
                paint_badge_rect(ui, c, vec2(sz, sz), leaf, tile, second, zoom);
            }
            if let Some(third) = covers.get(2) {
                let sz = w * 0.28;
                let c = pos2(art.left() + w * 0.22 - fan, art.top() + h * 0.77 + fan);
                paint_badge_rect(ui, c, vec2(sz, sz), Radii::all(sz * 0.26), tile, third, zoom);
            }
        }
        MixLayout::RightArc => {
            hero_only(ui, art.center(), 0.71, -0.28, false);
            if let Some(second) = covers.get(1) {
                let sz = w * 0.25;
                let c = pos2(art.left() + w * 0.78 + fan * 0.7, art.top() + h * 0.25 - fan * 0.7);
                paint_badge_rect(ui, c, vec2(sz, sz), Radii::all(sz * 0.5), tile, second, zoom);
            }
            if let Some(third) = covers.get(2) {
                let sz = w * 0.26;
                let c = pos2(art.left() + w * 0.20 - fan, art.top() + h * 0.64 + fan * 0.5);
                paint_badge_rect(ui, c, vec2(sz, sz), Radii::all(sz * 0.30), tile, third, zoom);
            }
        }
        MixLayout::Cascade => {
            // Back album sleeves fan out widely behind the foreground hero shape.
            if let Some(second) = covers.get(1) {
                let sz = w * 0.36;
                let c = pos2(art.left() + w * 0.23 - fan * 1.1, art.top() + h * 0.27 - fan * 0.8);
                paint_badge_rect(ui, c, vec2(sz, sz), Radii::all(sz * 0.22), tile, second, zoom);
            }
            if let Some(third) = covers.get(2) {
                let sz = w * 0.34;
                let c = pos2(art.left() + w * 0.77 + fan * 1.1, art.top() + h * 0.31 - fan * 0.5);
                paint_badge_rect(ui, c, vec2(sz, sz), Radii::all(sz * 0.22), tile, third, zoom);
            }
            hero_only(ui, pos2(art.center().x, art.top() + h * 0.58), 0.68, 0.0, true);
        }
        MixLayout::BottomPills => {
            hero_only(ui, art.center() + vec2(0.0, -h * 0.04), 0.71, 0.18, false);
            if let Some(second) = covers.get(1) {
                let sz = w * 0.26;
                let c = pos2(art.left() + w * 0.22 - fan, art.top() + h * 0.78 + fan);
                paint_badge_shape(ui, c, sz, M::Cookie6Sided, -spin * 0.5, tile, placeholder_bg, s.on_secondary_container, second);
            }
            if let Some(third) = covers.get(2) {
                let sz = w * 0.25;
                let c = pos2(art.left() + w * 0.78 + fan * 0.7, art.top() + h * 0.40 - fan * 0.3);
                paint_badge_rect(ui, c, vec2(sz, sz), Radii::all(sz * 0.32), tile, third, zoom);
            }
        }
    }
}

/// The shape a mix's cover is cut to and its tile's colour: its own by
/// its key, the same every day.
fn mix_look(l: &LaneCard, s: &crate::ColorScheme) -> (nikgob_shapes::MaterialShape, Color32) {
    use nikgob_shapes::MaterialShape as M;
    use std::hash::{Hash, Hasher};
    const CUTS: [M; 9] = [M::Cookie9Sided, M::Clover4Leaf, M::Flower, M::Cookie6Sided, M::SoftBurst, M::Puffy, M::Cookie12Sided, M::Sunny, M::Clover8Leaf];
    let mut h = std::collections::hash_map::DefaultHasher::new();
    l.key.hash(&mut h);
    let n = h.finish();
    // The tertiary container is «Моя волна»'s alone.
    let tile = [s.secondary_container, s.surface_container_highest][(n / 16 % 2) as usize];
    (CUTS[(n % CUTS.len() as u64) as usize], tile)
}

/// Derives a cohesive tonal tile palette `(tile, glow_accent, echo_accent)` from
/// the leading cover's ARGB seed blended gently with the active scheme so every
/// mix reflects the color atmosphere of the songs inside it.
fn mix_palette(l: &LaneCard, base_tile: Color32, s: &crate::ColorScheme) -> (Color32, Color32, Color32) {
    let seed = l.covers.iter().find_map(|c| c.seed);
    let Some(argb) = seed else {
        return (base_tile, s.primary_container, s.secondary_container);
    };
    let sr = ((argb >> 16) & 0xff) as u8;
    let sg = ((argb >> 8) & 0xff) as u8;
    let sb = (argb & 0xff) as u8;
    let accent = Color32::from_rgb(sr, sg, sb);
    let tile = crate::lerp_color(base_tile, accent, 0.24);
    let echo = crate::lerp_color(s.primary_container, accent, 0.45);
    (tile, accent, echo)
}

/// «Любимые» in «Миксы для тебя»: the playlist of every liked song itself,
/// a heart on a container of the scheme, its name and its length under it.
/// A click opens the playlist, ▶ plays it; under the pointer ⋮ at the top
/// grows in as on a mix (the playlist's own actions, the right click too);
/// under the pointer the heart grows a little (fast spatial); while it
/// plays the name is primary, ⏸ stays in its square and the heart pulses
/// with the track's live bass energy (`bass`, falling back gently to a soft
/// heartbeat only while remote-playing without local audio), warming toward
/// primary on each hit; a song liked while the page is shown beats it once.
/// With less motion it only grows, without a bounce.
#[allow(clippy::too_many_arguments)]
pub fn liked_playlist(
    ui: &mut Ui,
    cell: Rect,
    p: &PlaylistCard,
    playing: bool,
    status: Status,
    song_s: f32,
    bass: f32,
    remote: bool,
    out: &mut Vec<Command>,
) -> Option<Route> {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let id = ui.id().with("home-liked-playlist");
    let cell = on_pixels(ui, cell);
    let art = Rect::from_min_size(cell.min, vec2(cell.width(), cell.width()));
    let resp = ui.interact(cell, id, Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
    let menu_open = ui.ctx().data(|d| d.get_temp::<bool>(id.with("more-open"))).unwrap_or(false);
    let (squish, layer, hover) = feedback(ui, id, &resp, 0.96);
    let hover = hover || menu_open;
    let now = anim::now(ui.ctx());
    // Under the pointer the heart grows (with less motion the spring does
    // not bounce).
    let grow = anim::fraction(ui.ctx(), id.with("grow"), f32::from(u8::from(hover)), theme.motion.fast_spatial);
    // It pulses to the track's bass beat while «Любимые» plays (with a gentle
    // heartbeat fallback only when remote-playing with no local audio levels).
    let with_song = playing && status == Status::Playing && !theme.reduced_motion;
    let beat_k = anim::fraction(ui.ctx(), id.with("beat"), f32::from(u8::from(with_song)), theme.motion.default_effects).clamp(0.0, 1.0);
    let use_remote_fallback = remote && bass <= 1e-4;
    let (pulse_level, phase) = ui.ctx().data_mut(|d| {
        let (t, mut pulse) = d.get_temp::<(f64, BassPulse)>(id.with("bass-pulse")).unwrap_or((now, BassPulse::default()));
        let dt = ((now - t) as f32).clamp(0.0, 0.1);
        let level = pulse.step(bass, dt, with_song && !use_remote_fallback);
        d.insert_temp(id.with("bass-pulse"), (now, pulse));

        let ph = if use_remote_fallback {
            let song = with_song.then_some(song_s);
            let start = song.map_or(0.0, |s| s.rem_euclid(HEART_PERIOD));
            let (pt, ph) = d.get_temp::<(f64, f32)>(id.with("beat-phase")).unwrap_or((now, start));
            let ph = heart_phase(ph, ((now - pt) as f32).clamp(0.0, 0.1), beat_k, song);
            d.insert_temp(id.with("beat-phase"), (now, ph));
            ph
        } else {
            0.0
        };
        (level, ph)
    });
    let play_beat = if beat_k > 0.001 || pulse_level > 0.001 {
        if use_remote_fallback {
            beat_k * HEART_REMOTE_FALLBACK * heartbeat(phase)
        } else {
            pulse_level * beat_k.max(if with_song { 0.0 } else { 1.0 })
        }
    } else {
        0.0
    };
    // A song liked anywhere while the page is shown beats it once.
    let pass = ui.ctx().cumulative_pass_nr();
    let liked_beat = ui.ctx().data_mut(|d| {
        let (seen, grew) = liked_grew(d.get_temp::<(u64, u32)>(id.with("liked-seen")), pass, p.track_count);
        d.insert_temp(id.with("liked-seen"), seen);
        if grew && !theme.reduced_motion {
            d.insert_temp(id.with("liked-beat"), now);
        }
        let dt = d.get_temp::<f64>(id.with("liked-beat")).map(|t0| (now - t0) as f32);
        match dt {
            Some(dt) if dt < HEART_SECOND + HEART_LOBE => heartbeat_once(dt),
            Some(_) => {
                d.remove::<f64>(id.with("liked-beat"));
                0.0
            }
            None => 0.0,
        }
    });
    // Out of sight (below the window) it asks for no frames.
    let beating = beat_k > 0.001 || pulse_level > 0.001 || ui.ctx().data(|d| d.get_temp::<f64>(id.with("liked-beat")).is_some());
    if beating && ui.is_rect_visible(cell) {
        ui.ctx().request_repaint();
    }
    let (r, tile_bg, base_fg, tile_stroke) = if let Some(tw) = crate::glass::surface::tile_wash(&theme, s.primary, true, false) {
        (tw.radius, tw.fill, tw.fg, tw.stroke)
    } else {
        (shape::LARGE, s.primary_container, s.on_primary_container, egui::Stroke::NONE)
    };
    let heart_k = heart_scale(grow, play_beat, liked_beat);
    let heart_c = crate::lerp_color(base_fg, s.primary, HEART_WARM * play_beat.max(liked_beat).clamp(0.0, 1.0));
    let mut more: Option<Response> = None;
    let play = scaled(ui, art.center(), squish, |ui| {
        paint::container(ui.painter(), art, Radii::all(r), tile_bg, tile_stroke);
        let size = (art.width() * 0.4).clamp(24.0, 96.0);
        let heart = Rect::from_center_size(art.center(), vec2(size, size));
        // The icon is drawn at its size and scaled, so it stays crisp at
        // rest and its raster is not made again on every beat.
        scaled(ui, art.center(), heart_k, |ui| Icon::Favorite.widget(true, heart_c, size).paint_at(ui, heart));
        paint::state_layer(ui.painter(), art, Radii::all(r), s.on_surface, layer);
        let d = Size::M.height();
        let slot = Rect::from_min_size(art.max - vec2(8.0 + d, 8.0 + d), vec2(d, d));
        let display = p.display_name();
        let tip = if playing { i18n::pages().pause.to_owned() } else { i18n::pages::fmt_play_quoted(&display) };
        let clicked = grow_button(ui, id.with("play"), hover || playing, slot, play_button(playing, Size::M, &tip, id.with("play-btn")))
            .is_some_and(|r| r.clicked());
        let m = Size::S.height();
        let slot = Rect::from_min_size(pos2(art.right() - 8.0 - m, art.top() + 8.0), vec2(m, m));
        more = more_button(ui, id, hover, slot);
        clicked
    });
    let name_c = if playing {
        crate::glass::surface::row(&theme, false).map_or(s.primary, |rt| rt.active_fg)
    } else {
        s.on_surface
    };
    let name = text(ui, p.display_name(), TypeRole::TitleMedium.style(), name_c, cell.width(), 1);
    ui.painter().galley(pos2(cell.left(), art.bottom() + 8.0), name, name_c);
    let n = u64::from(p.track_count);
    let count = i18n::tracks_count(n);
    let line = text(ui, &count, TypeRole::BodyMedium.style(), s.on_surface_variant, cell.width(), 1);
    ui.painter().galley(pos2(cell.left(), art.bottom() + 8.0 + TITLE_LINE), line, s.on_surface_variant);
    // ⋮ and the right click: what a playlist's card offers.
    if crate::is_card_click_suppressed(ui.ctx()) {
        return None;
    }
    let rows = || super::widgets::playlist_rows_download(super::widgets::PlaylistMenuOf::default(), p.track_count > 0);
    let (menu, acts) = super::widgets::menu_of(id.with("ctx"), rows());
    let mut picked = menu.context_menu(&resp).and_then(|i| acts.get(i).copied());
    if let Some(m) = &more {
        let (menu, acts) = super::widgets::menu_of(id.with("more-menu"), rows());
        picked = picked.or(menu.align_right(true).attach(m).and_then(|i| acts.get(i).copied()));
    }
    let open = Menu::item_rects(ui.ctx(), id.with("more-menu")).is_some();
    ui.ctx().data_mut(|d| d.insert_temp(id.with("more-open"), open));
    if let Some(act) = picked {
        out.extend(super::widgets::playlist_command(act, p.id));
        return None;
    }
    if play {
        if playing && status_active(status) {
            out.push(Command::Pause);
        } else {
            out.push(Command::PlayPlaylist { id: p.id, start: None, shuffle: false });
        }
        return None;
    }
    let card = resp.clicked() && more.as_ref().is_none_or(|m| !m.clicked());
    card.then_some(Route::Playlist(p.id))
}

/// A frequently played user playlist card in «В ротации», matching the size
/// and interactions of [`liked_playlist`] and [`mix`].
pub fn user_playlist(
    ui: &mut Ui,
    cell: Rect,
    p: &PlaylistCard,
    playing: bool,
    status: Status,
    out: &mut Vec<Command>,
) -> Option<Route> {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let ct = crate::glass::surface::card(&theme, 0, false);
    let id = ui.id().with(("home-user-playlist", p.id));
    let cell = on_pixels(ui, cell);
    let art = Rect::from_min_size(cell.min, vec2(cell.width(), cell.width()));
    let resp = ui.interact(cell, id, Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
    let menu_open = ui.ctx().data(|d| d.get_temp::<bool>(id.with("more-open"))).unwrap_or(false);
    let (squish, layer, hover) = feedback(ui, id, &resp, 0.96);
    let hover = hover || menu_open;
    let r = ct.map_or(shape::LARGE, |c| c.radius);
    let mut more: Option<Response> = None;
    let play = scaled(ui, art.center(), squish, |ui| {
        if let Some(c) = &p.cover {
            cover_in(ui, art, Some(&c.uri()), Radii::all(r), Icon::QueueMusic, 1.0);
        } else if p.covers.len() >= 4 {
            let uris: Vec<String> = p.covers.iter().take(4).map(|c| c.uri()).collect();
            mosaic(ui, art, &uris, r, 2.0, 1.0);
        } else {
            let uri = p.covers.first().map(|c| c.uri());
            cover_in(ui, art, uri.as_deref(), Radii::all(r), Icon::QueueMusic, 1.0);
        }
        paint::state_layer(ui.painter(), art, Radii::all(r), s.on_surface, layer);
        let rim = ct
            .filter(|c| c.cover_rim.width > 0.0 && c.cover_rim.color.a() > 0)
            .map_or_else(|| egui::Stroke::new(1.0, s.outline_variant.gamma_multiply(0.22)), |c| c.cover_rim);
        paint::container(ui.painter(), art, Radii::all(r), Color32::TRANSPARENT, rim);
        let d = Size::M.height();
        let slot = Rect::from_min_size(art.max - vec2(8.0 + d, 8.0 + d), vec2(d, d));
        let display = p.display_name();
        let tip = if playing { i18n::pages().pause.to_owned() } else { i18n::pages::fmt_play_quoted(display) };
        let clicked = grow_button(ui, id.with("play"), hover || playing, slot, play_button(playing, Size::M, &tip, id.with("play-btn")))
            .is_some_and(|r| r.clicked());
        let m = Size::S.height();
        let slot = Rect::from_min_size(pos2(art.right() - 8.0 - m, art.top() + 8.0), vec2(m, m));
        more = more_button(ui, id, hover, slot);
        clicked
    });
    let name_c = if playing {
        crate::glass::surface::row(&theme, false).map_or(s.primary, |rt| rt.active_fg)
    } else {
        s.on_surface
    };
    let name = text(ui, p.display_name(), TypeRole::TitleMedium.style(), name_c, cell.width(), 1);
    ui.painter().galley(pos2(cell.left(), art.bottom() + 8.0), name, name_c);
    let mut sub = i18n::tracks_count(u64::from(p.track_count));
    if let Some(svc) = p.service {
        sub = format!("{} · {sub}", svc.display_name());
    }
    let line = text(ui, &sub, TypeRole::BodyMedium.style(), s.on_surface_variant, cell.width(), 1);
    ui.painter().galley(pos2(cell.left(), art.bottom() + 8.0 + TITLE_LINE), line, s.on_surface_variant);
    if crate::is_card_click_suppressed(ui.ctx()) {
        return None;
    }
    let rows = || super::widgets::playlist_rows_download(super::widgets::PlaylistMenuOf::default(), p.track_count > 0);
    let (menu, acts) = super::widgets::menu_of(id.with("ctx"), rows());
    let mut picked = menu.context_menu(&resp).and_then(|i| acts.get(i).copied());
    if let Some(m) = &more {
        let (menu, acts) = super::widgets::menu_of(id.with("more-menu"), rows());
        picked = picked.or(menu.align_right(true).attach(m).and_then(|i| acts.get(i).copied()));
    }
    let open = Menu::item_rects(ui.ctx(), id.with("more-menu")).is_some();
    ui.ctx().data_mut(|d| d.insert_temp(id.with("more-open"), open));
    if let Some(act) = picked {
        out.extend(super::widgets::playlist_command(act, p.id));
        return None;
    }
    if play {
        if playing && status_active(status) {
            out.push(Command::Pause);
        } else {
            out.push(Command::PlayPlaylist { id: p.id, start: None, shuffle: false });
        }
        return None;
    }
    let card = resp.clicked() && more.as_ref().is_none_or(|m| !m.clicked());
    card.then_some(Route::Playlist(p.id))
}

/// The page of mix `l` (of the world `world`'s page, if any).
pub fn mix_route(l: &LaneCard, world: Option<&str>) -> Route {
    Route::Mix { key: l.key, world: world.map(str::to_owned) }
}

/// An item of a mix's ⋮.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MixItem {
    List,
    Play,
    Shuffle,
    PlayNext,
    Enqueue,
    Save,
    /// «Скачать недостающие»: its songs without a file to «Хочу скачать».
    Download,
    Redraw,
    Blend,
    Hide,
}

/// The items of mix `l`'s ⋮ in the order of the other collections' menus:
/// «Список треков» first with `list`, then play, shuffle, next, the queue
/// │ «Сохранить как плейлист» │ what it lacks │ its own («Другой состав»,
/// «Смешать с…») │ «Не предлагать этот микс». On its page (`on_page`)
/// «Слушать» and «Перемешать» are buttons and are left out. «На повторе»
/// is what played: no other draw of it, and its switch is in Settings; a
/// blend is the user's own for the day; a world's mix is of its page, the
/// world's own; a mix of the day is another one tomorrow (its row is
/// switched off in «Разделы главной»). With `can_blend` it offers «Смешать
/// с…».
pub fn mix_items(l: &LaneCard, can_blend: bool, list: bool, on_page: bool) -> Vec<MixItem> {
    let world = matches!(l.key, nikgob_view::MixKey::World(_));
    let redraw = l.key != nikgob_view::MixKey::OnRepeat && !world;
    let blend = can_blend && l.blend_base.is_some();
    let hide = !matches!(l.key, nikgob_view::MixKey::OnRepeat | nikgob_view::MixKey::Blend(_) | nikgob_view::MixKey::Daily(_)) && !world;
    let mut items = Vec::new();
    if list {
        items.push(MixItem::List);
    }
    if !on_page {
        items.extend([MixItem::Play, MixItem::Shuffle]);
    }
    items.extend([MixItem::PlayNext, MixItem::Enqueue, MixItem::Save]);
    if l.tracks.iter().any(|t| !t.has_local || t.temporary) {
        items.push(MixItem::Download);
    }
    if redraw {
        items.push(MixItem::Redraw);
    }
    if blend {
        items.push(MixItem::Blend);
    }
    if hide {
        items.push(MixItem::Hide);
    }
    items
}

/// The group of a mix's item: a divider stands between two groups.
fn mix_group(item: MixItem) -> u8 {
    match item {
        MixItem::List | MixItem::Play | MixItem::Shuffle | MixItem::PlayNext | MixItem::Enqueue => 0,
        MixItem::Save => 1,
        MixItem::Download => 2,
        MixItem::Redraw | MixItem::Blend => 3,
        MixItem::Hide => 4,
    }
}

/// The menu of `items` (of [`mix_items`]).
pub fn mix_menu(key: Id, l: &LaneCard, items: &[MixItem]) -> Menu {
    let mut m = Menu::new(key);
    for (k, item) in items.iter().enumerate() {
        if k > 0 && mix_group(items[k - 1]) != mix_group(*item) {
            m = m.divider();
        }
        m = m.item(match item {
            MixItem::List => MenuItem::new(i18n::menus().list_tracks).icon(Icon::QueueMusic).shortcut(l.tracks.len().to_string()),
            MixItem::Play => MenuItem::new(i18n::common().play).icon(Icon::PlayArrow),
            MixItem::Shuffle => MenuItem::new(i18n::common().shuffle).icon(Icon::Shuffle),
            MixItem::PlayNext => MenuItem::new(i18n::menus().play_next).icon(Icon::QueueMusic),
            MixItem::Enqueue => MenuItem::new(i18n::menus().to_queue).icon(Icon::QueueMusic),
            MixItem::Save => MenuItem::new(i18n::menus().save_as_playlist).icon(Icon::PlaylistAdd),
            MixItem::Download => MenuItem::new(i18n::menus().download_missing).icon(Icon::Download),
            MixItem::Redraw => MenuItem::new(i18n::menus().redraw_mix).icon(Icon::Refresh),
            MixItem::Blend => MenuItem::new(i18n::menus().blend).icon(Icon::Add),
            MixItem::Hide => MenuItem::new(i18n::menus().hide_mix).icon(Icon::Block),
        });
    }
    m
}

/// Does what `item` of mix `l`'s ⋮ says; «Список треков» opens its page.
pub fn mix_do(ctx: &egui::Context, l: &LaneCard, item: MixItem, world: Option<&str>, out: &mut Vec<Command>) -> Option<Route> {
    let tracks = || l.tracks.iter().map(|t| t.id).collect::<Vec<nikgob_view::TrackId>>();
    match item {
        MixItem::List => return Some(mix_route(l, world)),
        MixItem::Play => out.push(Command::PlayMix { id: l.id() }),
        MixItem::Shuffle => {
            let mut t = tracks();
            shuffle(&mut t);
            out.push(Command::PlayTracks { tracks: t, start: 0, context: l.origin() });
        }
        MixItem::PlayNext => out.push(Command::PlayNext(tracks())),
        MixItem::Enqueue => out.push(Command::Enqueue(tracks())),
        MixItem::Save => out.push(Command::SaveTracksAsPlaylist {
            name: l.origin().save_name().unwrap_or_else(|| l.display_title().into_owned()),
            tracks: tracks(),
        }),
        MixItem::Download => out.push(Command::DownloadTracks(l.tracks.iter().filter(|t| !t.has_local || t.temporary).map(|t| t.id).collect())),
        MixItem::Redraw => out.push(Command::RefreshMix { id: l.id() }),
        MixItem::Blend => {
            if let Some(base) = l.blend_base {
                super::home::open_blend(ctx, base);
            }
        }
        MixItem::Hide => out.push(Command::SetPref(nikgob_view::PrefPatch::HideMix(nikgob_view::HiddenMix { key: l.key, title: l.title.clone() }))),
    }
    None
}

// ---- Song row.

pub struct RowOutput {
    pub response: Response,
    pub clicked: bool,
    /// ♡ was clicked.
    pub liked: bool,
    /// The link of the artist line clicked ([`song_row_linked`]), by index.
    pub link: Option<usize>,
}

/// A song row: 72 high, reaching 8 into the margins so the
/// covers stand on the grid; the cover 56 r8, the title (primary while it
/// plays) and the artist; the hover layer r16. With `liked`, ♡ stays at
/// the right.
#[allow(clippy::too_many_arguments)]
pub fn song_row(
    ui: &mut Ui,
    cell: Rect,
    title: &str,
    artist: &str,
    cover: Option<String>,
    playing: bool,
    liked: Option<bool>,
    salt: impl std::hash::Hash + std::fmt::Debug,
) -> RowOutput {
    song_row_linked(ui, cell, title, artist, &[], cover, playing, liked, salt)
}

/// [`song_row`] with `links` (byte ranges of `artist`) on its artist line:
/// each artist is a link as in a track row, underlined under the pointer.
#[allow(clippy::too_many_arguments)]
pub fn song_row_linked(
    ui: &mut Ui,
    cell: Rect,
    title: &str,
    artist: &str,
    links: &[std::ops::Range<usize>],
    cover: Option<String>,
    playing: bool,
    liked: Option<bool>,
    salt: impl std::hash::Hash + std::fmt::Debug,
) -> RowOutput {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let rt = crate::glass::surface::row(&theme, false);
    let ct = crate::glass::surface::card(&theme, 0, false);
    let id = ui.id().with(("home-row", salt));
    let phone = crate::is_phone(ui.ctx());
    let row = cell.expand2(vec2(8.0, 0.0));
    let resp = ui.interact(row, id, Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
    let (squish, layer, hover) = feedback(ui, id, &resp, 0.98);
    let mut like = false;
    let mut link = None;
    let cover_rect = on_pixels(ui, Rect::from_min_size(pos2(cell.left(), cell.top() + 8.0), vec2(56.0, 56.0)));
    scaled(ui, row.center(), squish, |ui| {
        if let Some(rt) = rt {
            let row_r = Radii::all(rt.radius);
            if playing {
                paint::container(ui.painter(), row, row_r, rt.active_fill, egui::Stroke::NONE);
            }
            let hk = (layer / state::HOVER).clamp(0.0, 1.0);
            if hk > 0.001 {
                paint::container(ui.painter(), row, row_r, rt.hover_fill.gamma_multiply(hk), egui::Stroke::NONE);
            }
        } else {
            paint::state_layer(ui.painter(), row, Radii::all(shape::LARGE), s.on_surface, layer);
        }
        cover_in(ui, cover_rect, cover.as_deref(), Radii::all(8.0), Icon::MusicNote, 1.0);
        if let Some(c) = ct
            && c.cover_rim.width > 0.0
            && c.cover_rim.color.a() > 0
        {
            paint::container(ui.painter(), cover_rect, Radii::all(8.0), Color32::TRANSPARENT, c.cover_rim);
        }
        if hover && !phone {
            let scrim = rt.map_or(Color32::from_black_alpha(128), |t| t.cover_scrim);
            ui.painter().rect_filled(cover_rect, egui::CornerRadius::same(8), scrim);
            Icon::PlayArrow
                .widget(true, Color32::WHITE, 26.0)
                .paint_at(ui, Rect::from_center_size(cover_rect.center(), vec2(26.0, 26.0)));
        }
        let left = cover_rect.right() + 16.0;
        let trail = if liked.is_some() { 56.0 } else { 8.0 };
        let w = (row.right() - trail - left).max(10.0);
        let tc = if playing { rt.map_or(s.primary, |t| t.active_fg) } else { s.on_surface };
        let t = text(ui, title, TypeRole::BodyLarge.style(), tc, w, 1);
        let a = text(ui, artist, TypeRole::BodyMedium.style(), s.on_surface_variant, w, 1);
        let y = cell.center().y - (t.size().y + a.size().y) / 2.0;
        let th = t.size().y;
        ui.painter().galley(pos2(left, y), t, tc);
        // The artists are links, as in a track row.
        link = crate::components::links::interact_links(ui, id.with("links"), &a, pos2(left, y + th), links, s.on_surface_variant).0;
        ui.painter().galley(pos2(left, y + th), a, s.on_surface_variant);
        if let Some(on) = liked {
            let slot = Rect::from_center_size(pos2(row.right() - 8.0 - 20.0, cell.center().y), vec2(40.0, 40.0));
            let b = IconButton::new(Icon::Favorite)
                .size(Size::S)
                .style(Style::Standard)
                .filled_icon(on)
                .selected(on)
                .tooltip(super::like_label(on))
                .id_salt(id.with("like"));
            like = ui.put(slot, b).clicked();
        }
    });
    if crate::is_card_click_suppressed(ui.ctx()) {
        return RowOutput { clicked: false, liked: false, link: None, response: resp };
    }
    let cover_play = resp.clicked()
        && !resp.double_clicked()
        && resp.interact_pointer_pos().is_some_and(|p| cover_rect.contains(p));
    let activated = if phone { resp.clicked() } else { resp.double_clicked() || cover_play };
    RowOutput { clicked: activated && !like && link.is_none(), liked: like, link, response: resp }
}

// ---- Tile of the day.

/// A tile of «Подборки дня»: 112 high on surface_container, the
/// cover flush with the edge (an artist: a circle 88 inset 12), the kicker,
/// the title in up to two lines and the length. A click plays or pauses.
/// While active, ⏸ stays over the cover and the equalizer stays beside
/// the highlighted title, as on a shortcut. ⋮ and right click open [`of_day_rows`].
pub fn of_day(ui: &mut Ui, cell: Rect, m: &MixCard, photo: Option<&str>, i: usize, playing: bool, out: &mut Vec<Command>) {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let ct = crate::glass::surface::card(&theme, 0, false);
    let rt = crate::glass::surface::row(&theme, false);
    let id = ui.id().with(("home-of-day", i));
    let cell = on_pixels(ui, cell);
    let resp = ui.interact(cell, id, Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
    let menu_open = ui.ctx().data(|d| d.get_temp::<bool>(id.with("more-open"))).unwrap_or(false);
    let (squish, layer, hover) = feedback(ui, id, &resp, 0.98);
    let hover = hover || menu_open;
    let r = ct.map_or(shape::LARGE, |c| c.radius);
    let cover = Rect::from_min_size(cell.min, vec2(cell.height(), cell.height()));
    let first = m.covers.first().map(|c| c.uri());
    let mut more = None;
    let play = scaled(ui, cell.center(), squish, |ui| {
        let hk = (layer / state::HOVER).clamp(0.0, 1.0);
        let fill = ct.map_or(s.surface_container, |c| crate::lerp_color(c.fill, c.fill_hover, hk));
        paint::container(ui.painter(), cell, Radii::all(r), fill, egui::Stroke::NONE);
        if let Some(p) = photo {
            // The artist's portrait in a circle; its initials while the
            // picture loads and if it cannot be drawn (never a generic
            // person).
            let circle = cover.shrink(12.0);
            super::widgets::artist_face(ui, &m.title, Some(p), circle);
        } else if let Some(c) = ct {
            let pad = 6.0;
            let inset_cover = cover.shrink(pad);
            let cr = crate::glass::concentric(r, pad, 6.0);
            cover_in(ui, inset_cover, first.as_deref(), Radii::all(cr), Icon::QueueMusic, 1.0);
            if c.cover_rim.width > 0.0 && c.cover_rim.color.a() > 0 {
                paint::container(ui.painter(), inset_cover, Radii::all(cr), Color32::TRANSPARENT, c.cover_rim);
            }
        } else {
            cover_in(ui, cover, first.as_deref(), Radii::sides(r, 0.0), Icon::QueueMusic, 1.0);
        }
        if let Some(c) = ct {
            let stroke = egui::Stroke::new(
                c.stroke.width + (c.stroke_hover.width - c.stroke.width) * hk,
                crate::lerp_color(c.stroke.color, c.stroke_hover.color, hk),
            );
            paint::container(ui.painter(), cell, Radii::all(r), Color32::TRANSPARENT, stroke);
            if layer > state::HOVER {
                paint::state_layer(ui.painter(), cell, Radii::all(r), s.on_surface, layer - state::HOVER);
            }
        } else {
            paint::state_layer(ui.painter(), cell, Radii::all(r), s.on_surface, layer);
        }
        let left = cover.right() + 16.0;
        let trail = if playing { 48.0 } else { 16.0 };
        let w = (cell.right() - trail - left).max(10.0);
        let active_c = rt.map_or(s.primary, |t| t.active_fg);
        let title_c = if playing { active_c } else { s.on_surface };
        let k = text(ui, &kicker_case(&m.kicker), TypeRole::LabelMedium.style(), s.on_surface_variant, w, 1);
        let title = m.title.as_str();
        let t = text(ui, title, TypeRole::TitleMedium.style(), title_c, w, 2);
        let d = text(ui, &m.subtitle, TypeRole::BodyMedium.style(), s.on_surface_variant, w, 1);
        let h = k.size().y + 4.0 + t.size().y + d.size().y;
        let mut y = cell.center().y - h / 2.0;
        let (kh, tth) = (k.size().y, t.size().y);
        ui.painter().galley(pos2(left, y), k, s.on_surface_variant);
        y += kh + 4.0;
        ui.painter().galley(pos2(left, y), t, title_c);
        y += tth;
        ui.painter().galley(pos2(left, y), d, s.on_surface_variant);
        if playing {
            let slot = Rect::from_center_size(pos2(cell.right() - 16.0 - 16.0, cell.center().y), vec2(32.0, 32.0));
            crate::components::Equalizer::new(id.with("eq"), active_c).size(20.0).playing(true).paint_at(ui, slot);
        }
        let slot = Rect::from_center_size(cover.center(), vec2(40.0, 40.0));
        let tip: std::borrow::Cow<'static, str> = if playing {
            std::borrow::Cow::Borrowed(i18n::pages().pause)
        } else if hover {
            std::borrow::Cow::Owned(i18n::pages::fmt_play_quoted(title))
        } else {
            std::borrow::Cow::Borrowed("")
        };
        let clicked = grow_button(ui, id.with("play"), hover || playing, slot, play_button(playing, Size::S, &tip, id.with("play-btn")))
            .is_some_and(|r| r.clicked());
        let d = Size::S.height();
        more = more_button(ui, id, hover, Rect::from_min_size(pos2(cell.right() - 8.0 - d, cell.top() + 8.0), vec2(d, d)));
        clicked
    });
    keep_more_open(ui.ctx(), id, more.as_ref());
    if crate::is_card_click_suppressed(ui.ctx()) {
        return;
    }
    let mut picked = None;
    if let Some(b) = &more {
        picked = of_day_menu(id.with("more-menu")).align_right(true).attach(b);
    }
    if !Menu::context_idle(&resp, id.with("ctx")) {
        picked = picked.or(of_day_menu(id.with("ctx")).context_menu(&resp));
    }
    let more_clicked = more.as_ref().is_some_and(Response::clicked);
    match picked.and_then(|k| of_day_rows().get(k).copied()) {
        Some(OfDayItem::Play) => out.push(Command::PlayMix { id: m.id }),
        Some(OfDayItem::Next) => out.push(Command::PlayMixNext { id: m.id }),
        Some(OfDayItem::Queue) => out.push(Command::EnqueueMix { id: m.id }),
        Some(OfDayItem::Download) => out.push(Command::DownloadMix { id: m.id }),
        None if play || (resp.clicked() && !more_clicked) => {
            out.push(if playing { Command::Pause } else { Command::PlayMix { id: m.id } });
        }
        None => {}
    }
}

/// An item of a tile of the day's menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OfDayItem {
    Play,
    /// «Сыграть следующим» / «В очередь»: its songs, as a mix card's.
    Next,
    Queue,
    /// «Скачать недостающие»: its songs without a file to «Хочу скачать».
    Download,
}

/// The menu of a tile of the day: play it, its songs next or
/// to the queue (as a mix card's menu has them), and what it lacks (the
/// runtime knows which of its songs those are).
pub fn of_day_rows() -> [OfDayItem; 4] {
    [OfDayItem::Play, OfDayItem::Next, OfDayItem::Queue, OfDayItem::Download]
}

fn of_day_menu(key: Id) -> Menu {
    Menu::new(key)
        .item(MenuItem::new(i18n::common().play).icon(Icon::PlayArrow))
        .item(MenuItem::new(i18n::menus().play_next).icon(Icon::QueueMusic))
        .item(MenuItem::new(i18n::menus().to_queue).icon(Icon::QueueMusic))
        .divider()
        .item(MenuItem::new(i18n::menus().download_missing).icon(Icon::Download))
}

// ---- Album.

pub struct AlbumOutput {
    pub response: Response,
    pub clicked: bool,
    pub play: bool,
    /// Its ⋮ under the pointer, for the album's menu (the same as its
    /// right click).
    pub more: Option<Response>,
}

/// An album card: the cover r16 without a container, the
/// title in two lines and «Artist · tail» where the tail («слушал 5 из 52»,
/// «8 окт.») is never cut. A click opens it; ▶ 56 on the cover plays it;
/// ⋮ grows in at its top right.
pub fn album(ui: &mut Ui, cell: Rect, title: &str, artist: &str, tail: &str, cover: Option<String>, salt: impl std::hash::Hash + std::fmt::Debug) -> AlbumOutput {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let ct = crate::glass::surface::card(&theme, 0, false);
    let id = ui.id().with(("home-album", salt));
    let cell = on_pixels(ui, cell);
    let art = Rect::from_min_size(cell.min, vec2(cell.width(), cell.width()));
    let resp = ui.interact(cell, id, Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
    let menu_open = ui.ctx().data(|d| d.get_temp::<bool>(id.with("more-open"))).unwrap_or(false);
    let (squish, layer, hover) = feedback(ui, id, &resp, 0.96);
    let hover = hover || menu_open;
    let r = ct.map_or(shape::LARGE, |c| c.radius);
    let mut more = None;
    let play = scaled(ui, art.center(), squish, |ui| {
        cover_in(ui, art, cover.as_deref(), Radii::all(r), Icon::Album, 1.0);
        paint::state_layer(ui.painter(), art, Radii::all(r), s.on_surface, layer);
        let rim = ct
            .filter(|c| c.cover_rim.width > 0.0 && c.cover_rim.color.a() > 0)
            .map_or_else(|| egui::Stroke::new(1.0, s.outline_variant.gamma_multiply(0.22)), |c| c.cover_rim);
        paint::container(ui.painter(), art, Radii::all(r), Color32::TRANSPARENT, rim);
        let d = Size::M.height();
        let slot = Rect::from_min_size(art.max - vec2(8.0 + d, 8.0 + d), vec2(d, d));
        let clicked = grow_button(ui, id.with("play"), hover, slot, play_button(false, Size::M, &i18n::pages::fmt_play_quoted(title), id.with("play-btn")))
            .is_some_and(|r| r.clicked());
        let m = Size::S.height();
        more = more_button(ui, id, hover, Rect::from_min_size(pos2(art.right() - 8.0 - m, art.top() + 8.0), vec2(m, m)));
        clicked
    });
    keep_more_open(ui.ctx(), id, more.as_ref());
    let w = cell.width();
    let t = text(ui, title, TypeRole::TitleSmall.style(), s.on_surface, w, 2);
    // The line under the title follows it: right under a one-line title.
    let th = t.size().y.clamp(20.0, 40.0);
    ui.painter().galley(pos2(cell.left(), art.bottom() + 8.0), t, s.on_surface);
    let role = TypeRole::BodySmall.style();
    let y = art.bottom() + 8.0 + th;
    if tail.is_empty() {
        let a = text(ui, artist, role, s.on_surface_variant, w, 1);
        ui.painter().galley(pos2(cell.left(), y), a, s.on_surface_variant);
    } else {
        let tail = format!(" · {tail}");
        let tw = line_w(ui, &tail, role);
        let a = text(ui, artist, role, s.on_surface_variant, (w - tw).max(24.0), 1);
        let aw = a.size().x;
        ui.painter().galley(pos2(cell.left(), y), a, s.on_surface_variant);
        let tg = text(ui, &tail, role, s.on_surface_variant, tw + 1.0, 1);
        ui.painter().galley(pos2(cell.left() + aw, y), tg, s.on_surface_variant);
    }
    let more_clicked = more.as_ref().is_some_and(Response::clicked);
    if crate::is_card_click_suppressed(ui.ctx()) {
        return AlbumOutput { clicked: false, play: false, response: resp, more: None };
    }
    AlbumOutput { clicked: resp.clicked() && !play && !more_clicked, play, response: resp, more }
}

/// What happened on a circular artist card: opened or ▶ played.
pub struct ArtistOutput {
    pub clicked: bool,
    pub play: bool,
}

/// Circular artist card for endless-feed artist shelves: full-circle portrait
/// (or expressive tonal Material shape + initials if no image exists), hover
/// play button in bottom-right, centered name and subtitle below.
pub fn artist(
    ui: &mut Ui,
    cell: Rect,
    card: &nikgob_view::ArtistCard,
    sub: &str,
    salt: impl std::hash::Hash + std::fmt::Debug,
) -> ArtistOutput {
    let s = Theme::get(ui.ctx()).scheme;
    let id = ui.id().with(("home-artist", salt));
    let cell = on_pixels(ui, cell);
    let art = Rect::from_min_size(cell.min, vec2(cell.width(), cell.width()));
    let resp = ui.interact(cell, id, Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
    let (squish, layer, hover) = feedback(ui, id, &resp, 0.96);
    let r = art.width() * 0.5;
    let play = scaled(ui, art.center(), squish, |ui| {
        // The photo in a circle, or the initials in the artist's shape while
        // it loads and when it does not (never a generic person).
        super::widgets::artist_picture(ui, card, art);
        paint::state_layer(ui.painter(), art, Radii::all(r), s.on_surface, layer);
        let d = Size::M.height();
        let slot = Rect::from_min_size(art.max - vec2(6.0 + d, 6.0 + d), vec2(d, d));
        grow_button(
            ui,
            id.with("play"),
            hover,
            slot,
            play_button(false, Size::M, &i18n::pages::fmt_play_quoted(&card.name), id.with("play-btn")),
        )
        .is_some_and(|r| r.clicked())
    });
    let w = cell.width();
    let t = text(ui, &card.name, TypeRole::TitleSmall.style(), s.on_surface, w, 2);
    let th = t.size().y.clamp(20.0, 40.0);
    let tx = (cell.center().x - t.size().x * 0.5).max(cell.left());
    ui.painter().galley(pos2(tx, art.bottom() + 8.0), t, s.on_surface);
    if !sub.is_empty() {
        let a = text(ui, sub, TypeRole::BodySmall.style(), s.on_surface_variant, w, 1);
        let ax = (cell.center().x - a.size().x * 0.5).max(cell.left());
        ui.painter().galley(pos2(ax, art.bottom() + 8.0 + th), a, s.on_surface_variant);
    }
    let enabled = !crate::is_card_click_suppressed(ui.ctx());
    ArtistOutput { clicked: enabled && resp.clicked() && !play, play: enabled && play }
}

/// Shuffles `items` in place (a xorshift seeded by the clock: a menu's
/// «Перемешать» needs no more).
pub fn shuffle<T>(items: &mut [T]) {
    let mut x = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0x9e37_79b9, |d| d.as_nanos() as u64) | 1;
    for i in (1..items.len()).rev() {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        items.swap(i, (x % (i as u64 + 1)) as usize);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tile of the day plays next and to the queue as a mix card does,
    /// its download last.
    #[test]
    fn a_tile_of_the_day_plays_next_and_queues() {
        assert_eq!(of_day_rows(), [OfDayItem::Play, OfDayItem::Next, OfDayItem::Queue, OfDayItem::Download]);
    }

    /// An all-capital kicker reads in the tiles' case; one in its own case stays.
    #[test]
    fn a_kicker_reads_as_the_tiles_write_theirs() {
        assert_eq!(kicker_case("НА ВЕЧЕР"), "На вечер");
        assert_eq!(kicker_case("По годам"), "По годам");
        assert_eq!(kicker_case("Потому что нравится Кино"), "Потому что нравится Кино");
        assert_eq!(kicker_case(""), "");
    }

    /// The heart beats twice a period (the second softer), rests between
    /// the beats, and never shrinks.
    #[test]
    fn the_heart_beats_and_rests() {
        let period = 60.0 / 66.0;
        let samples: Vec<f32> = (0..1000).map(|k| heartbeat(k as f32 * period / 1000.0)).collect();
        assert!(samples.iter().all(|v| (0.0..=1.0).contains(v)), "between 0 and 1");
        assert!(samples.iter().cloned().fold(0.0, f32::max) > 0.95, "a full beat");
        let rest = samples.iter().filter(|v| **v < 1e-6).count();
        assert!(rest > 400, "it rests most of the period: {rest}");
        assert_eq!(heartbeat(0.0), heartbeat(period * 3.0), "the same every period");
        let second = heartbeat(0.24 + 0.1);
        assert!(second > 0.3 && second < 0.7, "a softer second beat: {second}");
    }

    /// A beat is a push of the spring: it rises quickly (the crest about
    /// 55 ms in), gives back slower, never goes below rest, and one double
    /// beat is over in about half a second.
    #[test]
    fn a_beat_rises_quickly_and_gives_back_slowly() {
        let crest = (0..300).map(|k| k as f32 / 1000.0).fold((0.0, 0.0), |(at, v), t| {
            let x = heartbeat_once(t);
            if x > v { (t, x) } else { (at, v) }
        });
        assert!((0.045..0.065).contains(&crest.0), "the crest comes soon: {crest:?}");
        assert!(crest.1 > 0.97 && crest.1 <= 1.0, "a full beat: {crest:?}");
        assert!(crest.0 < HEART_LOBE - crest.0, "it gives back slower than it rises");
        assert_eq!(heartbeat_once(-0.01), 0.0, "nothing before it starts");
        assert_eq!(heartbeat_once(HEART_SECOND + HEART_LOBE + 0.01), 0.0, "nothing after it");
        assert!((0..600).all(|k| heartbeat_once(k as f32 / 1000.0) >= 0.0), "never below rest");
        assert!(heartbeat_once(HEART_SECOND + HEART_LOBE - 0.002) < 0.02, "a beat ends at rest");
    }

    /// The heart grows 7 % under the pointer, 12 % at a full bass hit or liked
    /// song's beat, and together never past 14 %.
    #[test]
    fn the_heart_grows_within_its_cap() {
        assert_eq!(heart_scale(0.0, 0.0, 0.0), 1.0);
        assert!((heart_scale(1.0, 0.0, 0.0) - 1.07).abs() < 1e-6);
        assert!((heart_scale(0.0, 1.0, 0.0) - 1.12).abs() < 1e-6);
        assert!((heart_scale(0.0, 0.0, 1.0) - 1.12).abs() < 1e-6);
        assert!((heart_scale(1.0, 1.0, 1.0) - HEART_MAX).abs() < 1e-6, "capped");
        // The spring's overshoot under the pointer stays under the cap too.
        assert!(heart_scale(1.1, 1.0, 0.0) <= HEART_MAX);
    }

    /// Real-time bass energy punches the heart quickly on beat hits, relaxes
    /// smoothly between beats, stays calm on silence or steady hum, and decays
    /// to rest on pause.
    #[test]
    fn bass_pulse_tracks_beats_and_relaxes_cleanly() {
        let dt = 1.0 / 60.0;
        let mut p = BassPulse::default();
        // Silence stays completely at rest.
        for _ in 0..30 {
            assert_eq!(p.step(0.0, dt, true), 0.0);
        }
        // Steady low hum settles to a modest body level, well below a beat kick.
        let mut hum = 0.0;
        for _ in 0..120 {
            hum = p.step(0.25, dt, true);
        }
        assert!(hum > 0.05 && hum < 0.25, "steady hum stays modest: {hum}");
        // A sudden kick drum spikes quickly within 3 frames.
        let mut peak = 0.0_f32;
        for _ in 0..3 {
            peak = peak.max(p.step(0.75, dt, true));
        }
        assert!(peak > 0.70 && peak <= 1.0, "kick punches hard: {peak}");
        // Between beats, it decays smoothly back down toward the baseline.
        let mut after_gap = peak;
        for _ in 0..20 {
            after_gap = p.step(0.20, dt, true);
        }
        assert!(after_gap < peak * 0.5, "decays between beats: peak={peak}, after={after_gap}");
        // Pausing smoothly relaxes to 0 and clamps non-finite/out-of-range inputs.
        assert!((0.0..=1.0).contains(&p.step(f32::NAN, dt, true)));
        assert!((0.0..=1.0).contains(&p.step(5.0, dt, true)));
        let mut paused = 1.0;
        for _ in 0..90 {
            paused = p.step(0.8, dt, false);
        }
        assert_eq!(paused, 0.0, "paused settles to zero");
    }

    /// A song liked on the next passes beats the heart once; a song taken
    /// out, the first pass of a visit and a second card on the same pass
    /// beat nothing.
    #[test]
    fn a_liked_song_beats_the_heart_once() {
        let (seen, grew) = liked_grew(None, 10, 5);
        assert!(!grew, "the first pass of a visit");
        let (seen, grew) = liked_grew(Some(seen), 11, 6);
        assert!(grew, "a song liked");
        let (seen, grew) = liked_grew(Some(seen), 12, 6);
        assert!(!grew, "once");
        let (seen, grew) = liked_grew(Some(seen), 13, 5);
        assert!(!grew, "a song taken out");
        assert_eq!(seen, (13, 5));
        let (seen, grew) = liked_grew(Some(seen), 13, 9);
        assert!(!grew, "a second card on the same pass");
        assert_eq!(seen, (13, 5), "the first card's count stays");
        let (_, grew) = liked_grew(Some(seen), 40, 9);
        assert!(!grew, "liked while the page was not shown");
    }

    /// The beat goes on with the song, catches up after a seek in a moment
    /// rather than at once, and on a pause slows and stays where it stopped.
    #[test]
    fn the_beat_follows_the_song_without_jumps() {
        let dt = 1.0 / 60.0;
        let wrap = |d: f32| {
            let d = d.rem_euclid(HEART_PERIOD);
            if d > HEART_PERIOD / 2.0 { d - HEART_PERIOD } else { d }
        };
        // In time: it keeps in time.
        let (mut ph, mut song) = (0.3, 0.3);
        for _ in 0..120 {
            song += dt;
            ph = heart_phase(ph, dt, 1.0, Some(song));
        }
        assert!(wrap(song - ph).abs() < 1e-3, "in time with the song");
        // A seek: not at once, in time within a second.
        song += 0.4;
        let first = heart_phase(ph, dt, 1.0, Some(song + dt));
        assert!(wrap(first - ph).abs() < 0.1, "no jump: {}", wrap(first - ph));
        for _ in 0..60 {
            song += dt;
            ph = heart_phase(ph, dt, 1.0, Some(song));
        }
        assert!(wrap(song - ph).abs() < 0.01, "caught up: {}", wrap(song - ph));
        // A pause: it moves only as fast as the beat's fade, then stays.
        let half = heart_phase(ph, dt, 0.5, None);
        assert!((wrap(half - ph) - 0.5 * dt).abs() < 1e-5);
        assert!((heart_phase(ph, dt, 0.0, None) - ph).abs() < 1e-6, "stays");
    }

    /// A card sliding along a row by fractions of a pixel keeps its size on
    /// whole pixels; only where it starts moves.
    #[test]
    fn a_sliding_card_keeps_its_size() {
        for ppp in [1.0, 1.25, 1.5, 2.0] {
            let mut sizes = Vec::new();
            for k in 0..40 {
                let x = 100.0 + k as f32 * 0.137;
                let r = pixel_rect(Rect::from_min_size(pos2(x, 50.3), vec2(199.11, 260.6)), ppp);
                sizes.push((r.width(), r.height()));
                assert!(((r.min.x * ppp) - (r.min.x * ppp).round()).abs() < 1e-3);
            }
            let (w0, h0) = sizes[0];
            assert!(sizes.iter().all(|(w, h)| (w - w0).abs() < 1e-3 && (h - h0).abs() < 1e-3), "at {ppp}: {sizes:?}");
        }
    }

    /// «Карточки в „Миксах для тебя“»: by default a card starts its wave;
    /// what played and a world's mix never do (they open their list).
    #[test]
    fn mix_cards_start_waves_by_default() {
        use nikgob_view::MixKey as K;
        let p = nikgob_view::Prefs::default();
        assert!(p.mix_cards_wave);
        assert_eq!(MixClick::chosen(&p), MixClick::Wave);
        assert_eq!(MixClick::of(&p, K::Calm), MixClick::Wave);
        assert_eq!(MixClick::of(&p, K::Genre(2)), MixClick::Wave);
        assert_eq!(MixClick::of(&p, K::OnRepeat), MixClick::List);
        assert_eq!(MixClick::of(&p, K::World(nikgob_view::WorldMix::Best)), MixClick::List);
    }

    /// The one choice: what it shows is what every card does, whatever the
    /// two prefs it is kept in held before; the older switch turned off (a
    /// click that plays) is kept as that choice.
    #[test]
    fn the_mix_card_choice_is_what_the_cards_do() {
        use nikgob_view::MixKey as K;
        for (wave, list) in [(true, true), (true, false), (false, true), (false, false)] {
            let mut p = nikgob_view::Prefs { mix_cards_wave: wave, mix_click_opens_list: list, ..Default::default() };
            let shown = MixClick::chosen(&p);
            assert_eq!(MixClick::of(&p, K::Calm), shown, "{wave} {list}");
            assert_eq!(MixClick::of(&p, K::OnRepeat), MixClick::listed(&p));
            if !list {
                assert_eq!(shown, MixClick::Play, "the older switch off plays");
            }
            for c in MixClick::ALL {
                c.choose(&mut p);
                assert_eq!(MixClick::chosen(&p), c);
                assert_eq!(MixClick::of(&p, K::Calm), c);
                let no_wave = if c == MixClick::Wave { MixClick::List } else { c };
                assert_eq!(MixClick::of(&p, K::World(nikgob_view::WorldMix::Best)), no_wave);
            }
        }
    }

    /// A mix's ⋮ is in the order of the other collections' menus:
    /// «Слушать» first on the card, «В очередь», «Скачать недостающие»
    /// while a song has no file; on its page without its buttons.
    #[test]
    fn a_mix_menu_is_in_the_order_of_the_other_menus() {
        let song = |has_local: bool| nikgob_view::TrackRow {
            id: nikgob_view::TrackId::new(), title: "Song".into(), artist: "Artist".into(),
            album: None, release_id: None, artists: Default::default(), disc_no: 1, track_no: 1,
            duration: None, quality: None, source: None, has_local, recording_local: false, liked: false, cover: None, clip: false, in_library: true, temporary: false,
        };
        let l = LaneCard {
            key: nikgob_view::MixKey::OnRepeat,
            title: "Mix".into(),
            mix_title: None,
            short_titles: Vec::new(),
            artists: Vec::new(),
            new_artists: Vec::new(),
            covers: Vec::new(),
            new_cover: None,
            tracks: vec![song(true), song(false)],
            new_tracks: Vec::new(),
            blend_base: None,
            queue: None,
            why: None,
        };
        let card = mix_items(&l, false, false, false);
        assert_eq!(card, [MixItem::Play, MixItem::Shuffle, MixItem::PlayNext, MixItem::Enqueue, MixItem::Save, MixItem::Download]);
        let page = mix_items(&l, false, false, true);
        assert_eq!(page, [MixItem::PlayNext, MixItem::Enqueue, MixItem::Save, MixItem::Download]);
        let all_here = LaneCard { tracks: vec![song(true)], ..l };
        assert!(!mix_items(&all_here, false, true, false).contains(&MixItem::Download));
        assert_eq!(mix_items(&all_here, false, true, false)[0], MixItem::List);
    }

    #[test]
    fn names_are_whole_and_a_long_one_is_skipped() {
        let names: Vec<String> = ["Radwimps", "Christopher Larkin", "OMORI", "Kevin Penkin"].iter().map(|s| (*s).to_owned()).collect();
        // Room for about 45 characters.
        let fits = |t: &str| t.chars().count() <= 45;
        assert_eq!(names_line(&fits, &names, &[]), "Radwimps, Christopher Larkin, OMORI и другие");
        let fits = |t: &str| t.chars().count() <= 30;
        // «Christopher Larkin» does not fit: the shorter ones after it do.
        assert_eq!(names_line(&fits, &names, &[]), "Radwimps, OMORI и другие");
        let two: Vec<String> = vec!["Eve".into(), "Ado".into()];
        assert_eq!(names_line(&|_| true, &two, &[]), "Eve и Ado");
        let new: Vec<String> = vec!["Пошлая Молли".into()];
        let mine: Vec<String> = vec!["Серега Пират".into(), "mzlff".into()];
        assert_eq!(names_line(&|t| t.chars().count() <= 60, &mine, &new), "Серега Пират, mzlff и новое: Пошлая Молли");
    }

    /// A new name too long for the line («Песни на японском» with «С
    /// новым») no longer takes the user's own names with it.
    #[test]
    fn a_long_new_name_leaves_the_own_names() {
        let mine: Vec<String> = ["Eve", "ammo", "大原ゆい子", "Ado"].iter().map(|s| (*s).to_owned()).collect();
        let new: Vec<String> = vec!["ヨルシカ / n-buna Official Channel and Friends".into()];
        let fits = |t: &str| t.chars().count() <= 40;
        assert_eq!(names_line(&fits, &mine, &new), "Eve, ammo, 大原ゆい子 и другие");
        // Not even one whole name: the first, for the line to cut.
        let long: Vec<String> = vec!["A name longer than any line could ever hold".into()];
        assert_eq!(names_line(&|t| t.chars().count() <= 10, &long, &[]), "A name longer than any line could ever hold");
    }

    #[test]
    fn mix_layouts_are_deterministic_and_varied_across_mixes() {
        use nikgob_view::MixKey as K;
        assert_eq!(mix_layout(K::Calm, "Спокойное"), mix_layout(K::Calm, "Спокойное"));
        let samples = [
            (K::Everything, "Всё вперемешку"),
            (K::Calm, "Спокойное"),
            (K::Lively, "Погромче"),
            (K::OnRepeat, "На повторе"),
            (K::Genre(0), "Рок"),
            (K::Genre(1), "Электроника"),
            (K::Genre(2), "Инди"),
            (K::Genre(3), "Джаз"),
            (K::Genre(4), "Поп"),
            (K::Profile(0), "Микс дня 1"),
            (K::Profile(1), "Микс дня 2"),
            (K::Profile(2), "Микс дня 3"),
        ];
        let unique: std::collections::HashSet<MixLayout> =
            samples.iter().map(|(k, t)| mix_layout(*k, t)).collect();
        assert!(unique.len() >= 4, "expected varied layouts across mixes, got: {unique:?}");
    }

    #[test]
    fn mix_satellite_badges_stay_well_separated_in_all_layouts() {
        for layout in MixLayout::ALL {
            let ((x1, y1, d1), (x2, y2, d2)) = mix_badge_geometry(layout);
            let r1 = d1 * 0.5;
            let r2 = d2 * 0.5;
            let edge_gap = (x1 - x2).hypot(y1 - y2) - (r1 + r2);
            assert!(
                edge_gap >= 0.18,
                "{layout:?}: satellite covers too close (edge gap {edge_gap:.3})"
            );
            for (x, y, r) in [(x1, y1, r1), (x2, y2, r2)] {
                assert!(
                    x - r >= 0.0 && x + r <= 1.0 && y - r >= 0.0 && y + r <= 1.0,
                    "{layout:?}: badge ({x:.2}, {y:.2}, r={r:.2}) clips outside tile"
                );
            }
        }
    }

    #[test]
    fn mix_artwork_glows_stay_strictly_inside_rounded_corners() {
        let ctx = egui::Context::default();
        let art = Rect::from_min_size(pos2(12.0, 12.0), vec2(180.0, 180.0));
        let corner_r = shape::LARGE;
        let scheme = Theme::get(&ctx).scheme;
        for layout in MixLayout::ALL {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                paint_mix_artwork(
                    ui,
                    art,
                    corner_r,
                    layout,
                    nikgob_shapes::MaterialShape::Cookie9Sided,
                    &[],
                    scheme.secondary_container,
                    scheme.primary,
                    scheme.tertiary,
                    &scheme,
                    1.0,
                    0.0,
                    0.0,
                );
            });
            out.textures_delta.clear();
            let corners = [
                (art.left() + corner_r, art.top() + corner_r),
                (art.right() - corner_r, art.top() + corner_r),
                (art.right() - corner_r, art.bottom() - corner_r),
                (art.left() + corner_r, art.bottom() - corner_r),
            ];
            let mut glow_paths = 0usize;
            for shape in &out.shapes {
                if let egui::Shape::Path(p) = &shape.shape {
                    glow_paths += 1;
                    for &pt in &p.points {
                        assert!(
                            pt.x >= art.left() - 1e-3 && pt.x <= art.right() + 1e-3
                                && pt.y >= art.top() - 1e-3 && pt.y <= art.bottom() + 1e-3,
                            "{layout:?}: point {pt:?} outside tile {art:?}"
                        );
                        for (idx, &(cx, cy)) in corners.iter().enumerate() {
                            let in_quad = match idx {
                                0 => pt.x < cx && pt.y < cy,
                                1 => pt.x > cx && pt.y < cy,
                                2 => pt.x > cx && pt.y > cy,
                                _ => pt.x < cx && pt.y > cy,
                            };
                            if in_quad {
                                let d = (pt.x - cx).hypot(pt.y - cy);
                                assert!(d <= corner_r + 0.1, "{layout:?}: glow point {pt:?} bleeds into square corner (dist {d} > {corner_r})");
                            }
                        }
                    }
                }
            }
            assert!(glow_paths >= 2, "{layout:?}: expected both clipped glow polygons");
        }
    }
}


/// A tile's kicker as the tiles of the day write theirs: a capital, the
/// rest small («НА ВЕЧЕР» of the daylist reads «На вечер» beside «По
/// годам»). One written in its own case (a name in it) stays as it is.
pub fn kicker_case(kicker: &str) -> String {
    if kicker.chars().any(char::is_lowercase) {
        return kicker.to_owned();
    }
    let lower = kicker.to_lowercase();
    let mut chars = lower.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}
