//! Mobile detail pages: local album, playlist, artist, service album /
//! playlist / artist, and mix. Every detail page opens with a soft tonal
//! top wash, a centred rounded cover (or round artist photo, or 2×2 mix
//! mosaic), title/artist/facts that fade cleanly into the top bar on scroll,
//! balanced full-pill Play + Shuffle actions with compact circular utility
//! buttons, and flat single-tap 70 dp track rows.

use std::borrow::Borrow;
use std::collections::HashMap;
use std::time::Duration;

use egui::epaint::{Mesh, Vertex};
use egui::{Color32, Id, Pos2, Rect, Sense, Stroke, Ui, pos2, vec2};
use nikgob_core::i18n::{self, Locale, common_in, detail as i18n_detail, detail_in, menus_in, mobile_in, pages as i18n_pages, streams_ui, streams_ui_in};
use nikgob_md3e::components::paint::{self, Radii};
use nikgob_md3e::components::{AssistChip, Button, LoadingIndicator, Menu, MenuItem, Style, anim};
use nikgob_md3e::screens::phone;
use nikgob_md3e::{Icon, Theme, TypeRole};
use nikgob_shapes::MaterialShape;
use nikgob_view::{
    ArtistId, Command, Cover, LIKED_PLAYLIST, LikeTarget, MeshPins, MixKey, PlaylistId, QueueOrigin, RadioSeed,
    ReleaseDetail, ReleaseId, ReleaseLine, ReleaseType, RemoteId, Route, SearchPick, SearchTrack, StreamAlbumCard,
    StreamPage, StreamTrackRow, TrackId, ViewState, WishlistStatus,
};

use crate::parts::{self, PageOut, Picture};
use crate::rows::{self, Look};
use crate::{PageFrame, text};

/// Scrolled this far past the picture the top bar fills in with the title.
const SOLID_AFTER: f32 = 16.0;

const COVER: f32 = 220.0;
const COVER_R: f32 = 20.0;
const ARTIST_PIC: f32 = 168.0;
const UNDER_BAR: f32 = 4.0;
const UNDER_COVER: f32 = 16.0;
const TEXT_PAD: f32 = 24.0;
const PILL_H: f32 = 48.0;
const PILL_GAP: f32 = 10.0;
const UTIL_D: f32 = 44.0;
const UTIL_GAP: f32 = 12.0;
const UTIL_ICON: f32 = 22.0;

/// What a tap on a track of an album plays: the album from it, as the
/// page shows it (the user's songs, or the whole album).
pub fn album_play_as(d: &ReleaseDetail, whole: bool, start: Option<TrackId>, shuffle: bool) -> Command {
    let id = d.card.id;
    match (d.partial, whole) {
        (false, _) => Command::PlayRelease { id, start, shuffle },
        (true, true) => Command::PlayReleaseWhole { id, start, shuffle },
        (true, false) => Command::PlayReleaseMine { id, start, shuffle },
    }
}

/// Width of two equal full-pill buttons inside a page `width` wide (16 dp
/// outer margins, 10 dp between them).
fn pill_pair_width(width: f32) -> f32 {
    ((width - 32.0 - PILL_GAP) * 0.5).max(80.0)
}

/// Left edge of `n` circular 44 dp utility buttons centred in `width`.
fn util_origin(width: f32, n: usize) -> f32 {
    if n == 0 {
        return width * 0.5;
    }
    let span = n as f32 * UTIL_D + (n - 1) as f32 * UTIL_GAP;
    (width - span) * 0.5
}

/// Soft vertical tonal wash behind a detail header, fading cleanly into the
/// page surface.
fn paint_header_wash(ui: &Ui, top_y: f32, height: f32) {
    let s = Theme::get(ui.ctx()).scheme;
    let rect = Rect::from_min_size(pos2(ui.max_rect().left(), top_y), vec2(ui.available_width(), height));
    let top_color = s.primary_container.gamma_multiply(0.28);
    let mid_color = s.primary_container.gamma_multiply(0.08);
    let bot_color = Color32::TRANSPARENT;
    let mid_y = rect.top() + rect.height() * 0.62;
    let mut mesh = Mesh::default();
    let v = |pos: Pos2, color: Color32| Vertex { pos, uv: Pos2::ZERO, color };
    mesh.vertices.extend([
        v(pos2(rect.left(), rect.top()), top_color),
        v(pos2(rect.right(), rect.top()), top_color),
        v(pos2(rect.left(), mid_y), mid_color),
        v(pos2(rect.right(), mid_y), mid_color),
        v(pos2(rect.left(), rect.bottom()), bot_color),
        v(pos2(rect.right(), rect.bottom()), bot_color),
    ]);
    mesh.indices.extend([0, 1, 2, 1, 3, 2, 2, 3, 4, 3, 5, 4]);
    ui.painter().add(egui::Shape::mesh(mesh));
}

/// The scroll of a detail page and the floating top bar over it: ← always
/// shown, and the title fades in once the cover has scrolled under the bar.
fn page(
    ui: &mut Ui,
    frame: PageFrame,
    id: impl std::hash::Hash + std::fmt::Debug,
    title: &str,
    picture: f32,
    mut body: impl FnMut(&mut Ui),
) -> PageOut {
    let mut out = PageOut::default();
    let bar = Rect::from_min_size(frame.rect.min, vec2(frame.rect.width(), frame.top + parts::BAR_H));
    let bar_key = ui.id().with(("bar-solid-last", &id));
    if !frame.reset && ui.ctx().data(|d| d.get_temp::<bool>(bar_key).unwrap_or(false)) {
        nikgob_md3e::add_occluded_rect(ui.ctx(), bar);
    }
    let drag = !nikgob_md3e::is_horizontal_drag(ui.ctx());
    let o = crate::scroll_drag(ui, id, frame.reset, drag).show(ui, |ui| {
        body(ui);
        ui.add_space(24.0 + frame.bottom_pad);
    });
    let solid = ((o.state.offset.y - picture - SOLID_AFTER) / 48.0).clamp(0.0, 1.0);
    ui.ctx().data_mut(|d| d.insert_temp(bar_key, solid > 0.01));
    if parts::top_bar(ui, frame.rect, frame.top, title, solid, true) {
        out.back = true;
    }
    out
}

enum HeadArt<'a> {
    Cover(Option<&'a str>),
    Mosaic(&'a [String]),
    Liked,
    Round { uri: Option<&'a str>, initials: String },
}

struct HeaderSpec<'a> {
    art: HeadArt<'a>,
    title: &'a str,
    artist: Option<&'a str>,
    artist_clickable: bool,
    meta: &'a str,
    secondary: Option<&'a str>,
}

/// Paints the tonal top wash, cover/mosaic/avatar, centred title, optional
/// clickable artist, and one or two metadata lines. Returns whether the
/// artist line was tapped.
fn paint_head(ui: &mut Ui, top: f32, id: Id, h: &HeaderSpec<'_>) -> bool {
    let s = Theme::get(ui.ctx()).scheme;
    let width = ui.available_width();
    let wash_top = ui.cursor().top();
    let pic_h = match h.art {
        HeadArt::Round { .. } => ARTIST_PIC,
        HeadArt::Cover(_) | HeadArt::Mosaic(_) | HeadArt::Liked => COVER,
    };
    paint_header_wash(ui, wash_top, top + parts::BAR_H + pic_h + 150.0);

    ui.add_space(top + parts::BAR_H + UNDER_BAR);
    let (r, _) = ui.allocate_exact_size(vec2(width, pic_h), Sense::hover());
    let pic = Rect::from_center_size(r.center(), vec2(pic_h, pic_h));
    match &h.art {
        HeadArt::Cover(uri) => {
            paint::shadow(ui.painter(), pic, Radii::all(COVER_R), nikgob_md3e::Elevation::Level1);
            phone::paint_cover(ui, pic, *uri, COVER_R);
        }
        HeadArt::Mosaic(covers) => {
            paint::shadow(ui.painter(), pic, Radii::all(COVER_R), nikgob_md3e::Elevation::Level1);
            phone::paint_mosaic(ui, pic, covers, COVER_R);
        }
        HeadArt::Liked => {
            paint::shadow(ui.painter(), pic, Radii::all(COVER_R), nikgob_md3e::Elevation::Level1);
            parts::paint_liked_tile(ui, pic, COVER_R);
        }
        HeadArt::Round { uri, initials } => {
            paint::shadow(ui.painter(), pic, Radii::all(pic_h * 0.5), nikgob_md3e::Elevation::Level1);
            phone::paint_shape_avatar(ui, pic, *uri, initials, MaterialShape::Circle, s.primary_container, s.on_primary_container);
        }
    }
    ui.add_space(UNDER_COVER);

    let max_w = (width - TEXT_PAD * 2.0).max(80.0);
    let g = text::centred(ui, h.title, TypeRole::HeadlineSmall.emphasized(), s.on_surface, max_w, 2);
    let (r, _) = ui.allocate_exact_size(vec2(width, g.size().y), Sense::hover());
    ui.painter().galley(pos2(r.center().x, r.top()), g, s.on_surface);

    let mut artist_tapped = false;
    if let Some(name) = h.artist.filter(|a| !a.is_empty()) {
        ui.add_space(3.0);
        let color = if h.artist_clickable { s.primary } else { s.on_surface_variant };
        let style = if h.artist_clickable { TypeRole::TitleMedium.emphasized() } else { TypeRole::TitleMedium.style() };
        let g = text::centred(ui, name, style, color, max_w, 1);
        let (r, _) = ui.allocate_exact_size(vec2(width, g.size().y), Sense::hover());
        if h.artist_clickable {
            let hit = Rect::from_center_size(r.center(), vec2(g.size().x + 20.0, r.height() + 10.0));
            artist_tapped = ui.interact(hit, id.with("artist"), Sense::click()).clicked();
        }
        ui.painter().galley(pos2(r.center().x, r.top()), g, color);
    }
    if !h.meta.is_empty() {
        ui.add_space(4.0);
        centred_line(ui, h.meta, TypeRole::BodyMedium.style(), s.on_surface_variant, max_w);
    }
    if let Some(sec) = h.secondary.filter(|x| !x.is_empty()) {
        ui.add_space(2.0);
        centred_line(ui, sec, TypeRole::BodySmall.style(), s.on_surface_variant.gamma_multiply(0.85), max_w);
    }
    ui.add_space(16.0);
    artist_tapped
}

fn centred_line(ui: &mut Ui, line: &str, style: nikgob_md3e::TypeStyle, color: Color32, max_w: f32) {
    let width = ui.available_width();
    let g = text::centred(ui, line, style, color, max_w, 2);
    let (r, _) = ui.allocate_exact_size(vec2(width, g.size().y), Sense::hover());
    ui.painter().galley(pos2(r.center().x, r.top()), g, color);
}

/// Primary Play (Filled) + Shuffle (Tonal) full-pill pair across the phone
/// width. Returns `(play_clicked, shuffle_clicked)`.
fn play_shuffle_row(ui: &mut Ui, id: Id, enabled: bool, loc: i18n::Locale) -> (bool, bool) {
    let s = Theme::get(ui.ctx()).scheme;
    let width = ui.available_width();
    let (r, _) = ui.allocate_exact_size(vec2(width, PILL_H), Sense::hover());
    let bw = pill_pair_width(width);
    let left = Rect::from_min_size(pos2(r.left() + 16.0, r.top()), vec2(bw, PILL_H));
    let right = Rect::from_min_size(pos2(left.right() + PILL_GAP, r.top()), vec2(bw, PILL_H));
    let labels = i18n::common_in(loc);
    let play = pill_button(ui, left, id.with("play"), Icon::PlayArrow, labels.play, s.primary, s.on_primary, enabled);
    let shuffle = pill_button(ui, right, id.with("shuffle"), Icon::Shuffle, labels.shuffle, s.secondary_container, s.on_secondary_container, enabled);
    ui.add_space(10.0);
    (play, shuffle)
}

#[allow(clippy::too_many_arguments)]
fn pill_button(
    ui: &mut Ui,
    rect: Rect,
    id: Id,
    icon: Icon,
    label: &str,
    fill: Color32,
    ink: Color32,
    enabled: bool,
) -> bool {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let resp = ui.interact(rect, id, sense);
    let a = if enabled { 1.0 } else { 0.38 };
    let radii = Radii::all(rect.height() * 0.5);
    paint::container(ui.painter(), rect, radii, fill.gamma_multiply(a), Stroke::NONE);
    if enabled {
        let theme = Theme::get(ui.ctx());
        let layer = anim::fraction(ui.ctx(), id.with("l"), if resp.is_pointer_button_down_on() { 0.12 } else { 0.0 }, theme.motion.fast_effects);
        paint::state_layer(ui.painter(), rect, radii, ink, layer);
    }
    let style = TypeRole::LabelLarge.emphasized();
    let max_text = (rect.width() - 24.0 - 20.0 - 8.0).max(16.0);
    let g = text::line(ui, label, style, ink.gamma_multiply(a), max_text);
    let icon_sz = 20.0;
    let gap = 8.0;
    let total_w = icon_sz + gap + g.size().x;
    let x0 = rect.center().x - total_w * 0.5;
    let ic = Rect::from_center_size(pos2(x0 + icon_sz * 0.5, rect.center().y), vec2(icon_sz, icon_sz));
    icon.widget(true, ink.gamma_multiply(a), icon_sz).paint_at(ui, ic);
    ui.painter().galley(pos2(x0 + icon_sz + gap, rect.center().y - g.size().y * 0.5), g, ink.gamma_multiply(a));
    enabled && resp.clicked()
}

struct UtilBtn {
    icon: Icon,
    active: bool,
    enabled: bool,
}

impl UtilBtn {
    fn new(icon: Icon) -> Self {
        Self { icon, active: false, enabled: true }
    }
    fn active(mut self, on: bool) -> Self {
        self.active = on;
        self
    }
    fn enabled(mut self, on: bool) -> Self {
        self.enabled = on;
        self
    }
}

/// Vivid red tint for liked hearts across mobile surfaces.
pub(crate) const LIKE_RED: Color32 = Color32::from_rgb(0xE8, 0x45, 0x45);

/// Centred row of compact 44 dp circular tonal utility buttons. Returns their
/// responses in order so menus can attach directly to the ⋮ button.
fn util_row(ui: &mut Ui, id: Id, btns: &[UtilBtn]) -> Vec<egui::Response> {
    let s = Theme::get(ui.ctx()).scheme;
    let width = ui.available_width();
    let (r, _) = ui.allocate_exact_size(vec2(width, 48.0), Sense::hover());
    let x0 = r.left() + util_origin(width, btns.len());
    let mut out = Vec::with_capacity(btns.len());
    for (i, b) in btns.iter().enumerate() {
        let rect = Rect::from_min_size(pos2(x0 + i as f32 * (UTIL_D + UTIL_GAP), r.center().y - UTIL_D * 0.5), vec2(UTIL_D, UTIL_D));
        let (fill, ink) = if b.icon == Icon::Favorite && b.active {
            (LIKE_RED.gamma_multiply(0.20), LIKE_RED)
        } else if b.active {
            (s.primary_container, s.on_primary_container)
        } else {
            (s.surface_container_high, s.on_surface)
        };
        out.push(circle(ui, rect, id.with(("u", i)), b.icon, b.active, fill, ink, UTIL_ICON, b.enabled));
    }
    ui.add_space(12.0);
    out
}

#[allow(clippy::too_many_arguments)]
fn circle(ui: &mut Ui, rect: Rect, id: Id, icon: Icon, filled: bool, fill: Color32, ink: Color32, icon_size: f32, enabled: bool) -> egui::Response {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let hit = Rect::from_center_size(rect.center(), vec2(48.0, 48.0));
    let resp = ui.interact(hit, id, sense);
    let a = if enabled { 1.0 } else { 0.38 };
    let radii = Radii::all(rect.height() * 0.5);
    paint::container(ui.painter(), rect, radii, fill.gamma_multiply(a), Stroke::NONE);
    if enabled {
        let theme = Theme::get(ui.ctx());
        let layer = anim::fraction(ui.ctx(), id.with("l"), if resp.is_pointer_button_down_on() { 0.10 } else { 0.0 }, theme.motion.fast_effects);
        paint::state_layer(ui.painter(), rect, radii, ink, layer);
    }
    icon.widget(filled, ink.gamma_multiply(a), icon_size).paint_at(ui, Rect::from_center_size(rect.center(), vec2(icon_size, icon_size)));
    resp
}

fn release_type_label(t: ReleaseType, loc: Locale) -> &'static str {
    let d = detail_in(loc);
    match t {
        ReleaseType::Album => d.type_album,
        ReleaseType::Single => d.type_single,
        ReleaseType::Ep => "EP",
        ReleaseType::Compilation => d.type_compilation,
        _ => d.type_release,
    }
}

fn format_quality_for_pref(quality: &str, show_bitrate: bool) -> String {
    if show_bitrate { quality.to_owned() } else { nikgob_view::strip_bitrate(quality).to_owned() }
}

/// The tracks of a page as flat 64 dp rows: a tap plays `play(i)`, a swipe
/// to the right plays the song next, a long press or ⋮ opens its menu.
#[allow(clippy::too_many_arguments)]
fn track_list(
    ui: &mut Ui,
    id: &str,
    tracks: &[nikgob_view::TrackRow],
    numbered: bool,
    here: &Route,
    state: &ViewState,
    play: impl Fn(usize) -> Command,
    out: &mut Vec<Command>,
    page: &mut PageOut,
) {
    let has_mesh_peer = rows::has_mesh_peer(state);
    let area = rows::list(ui, id, tracks.len(), rows::ROW_H, |ui, i, r| {
        let t = &tracks[i];
        let look = if numbered { Look::numbered_with_peer(t, state, has_mesh_peer) } else { Look::list_with_peer(t, state, has_mesh_peer) };
        let o = rows::track(ui, r, Id::new((id, i)), t, look, state);
        if o.tap {
            out.push(if look.playing { Command::TogglePlay } else { play(i) });
        }
        if o.play_next {
            out.push(Command::PlayNext(vec![t.id]));
        }
        if o.menu {
            page.menu = Some((t.clone(), here.clone()));
        }
    });
    if !numbered {
        rows::prefetch_covers(ui, area, rows::ROW_H, tracks.len(), |i| tracks[i].cover.as_ref().map(|c| c.uri()));
    }
}

/// Renders an album's lines (supporting `ReleaseLine::Hole` and multi-disc
/// headers `Диск 1`, `Диск 2`, …).
#[allow(clippy::too_many_arguments)]
fn album_lines(
    ui: &mut Ui,
    id: &str,
    d: &ReleaseDetail,
    lines: &[ReleaseLine],
    whole: bool,
    here: &Route,
    state: &ViewState,
    out: &mut Vec<Command>,
    page: &mut PageOut,
) {
    let has_mesh_peer = rows::has_mesh_peer(state);
    let disc_of = |l: &ReleaseLine| match *l {
        ReleaseLine::Track(i) => d.tracks[i].disc_no.max(1),
        ReleaseLine::Hole { disc, .. } => disc.max(1),
    };
    let multi_disc = lines.first().is_some_and(|first| {
        let d0 = disc_of(first);
        lines.iter().any(|l| disc_of(l) != d0)
    });
    if !multi_disc {
        rows::list(ui, id, lines.len(), rows::ROW_H, |ui, j, r| match lines[j] {
            ReleaseLine::Track(i) => {
                let t = &d.tracks[i];
                let look = Look::numbered_with_peer(t, state, has_mesh_peer);
                let o = rows::track(ui, r, Id::new((id, j)), t, look, state);
                if o.tap {
                    out.push(if look.playing { Command::TogglePlay } else { album_play_as(d, whole, Some(t.id), false) });
                }
                if o.play_next {
                    out.push(Command::PlayNext(vec![t.id]));
                }
                if o.menu {
                    page.menu = Some((t.clone(), here.clone()));
                }
            }
            ReleaseLine::Hole { no, .. } => rows::hole(ui, r, no),
        });
        return;
    }
    let mut cur_disc = 0u32;
    for (j, line) in lines.iter().enumerate() {
        let disc = disc_of(line);
        if disc != cur_disc {
            cur_disc = disc;
            rows::disc_header(ui, disc);
        }
        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), rows::ROW_H), Sense::hover());
        if !ui.is_rect_visible(r) {
            continue;
        }
        match *line {
            ReleaseLine::Track(i) => {
                let t = &d.tracks[i];
                let look = Look::numbered_with_peer(t, state, has_mesh_peer);
                let o = rows::track(ui, r, Id::new((id, j)), t, look, state);
                if o.tap {
                    out.push(if look.playing { Command::TogglePlay } else { album_play_as(d, whole, Some(t.id), false) });
                }
                if o.play_next {
                    out.push(Command::PlayNext(vec![t.id]));
                }
                if o.menu {
                    page.menu = Some((t.clone(), here.clone()));
                }
            }
            ReleaseLine::Hole { no, .. } => rows::hole(ui, r, no),
        }
    }
}

/// Draws a streaming track and its ⋮ menu. Returns `true` for a tap, swipe or menu pick.
#[allow(clippy::too_many_arguments)]
pub(crate) fn stream_track_row(
    ui: &mut Ui,
    r: Rect,
    row_id: Id,
    t: &StreamTrackRow,
    numbered: bool,
    index: usize,
    on_album: Option<&RemoteId>,
    state: &ViewState,
    play: impl FnOnce() -> Command,
    out: &mut Vec<Command>,
    page: &mut PageOut,
) -> bool {
    let mut interacted = false;
    let o = rows::stream_track(ui, r, row_id, t, numbered, index, state);
    if o.tap {
        out.push(if o.playing { Command::TogglePlay } else { play() });
        interacted = true;
    }
    if o.play_next {
        out.push(Command::PlayStreamNext(vec![t.remote.clone()]));
        interacted = true;
    }
    #[derive(Clone, Copy)]
    enum Popup {
        Actions,
        Playlists,
    }
    let open_key = row_id.with(("st-menu-open", &t.remote));
    let mut popup = ui.ctx().data(|d| d.get_temp::<Popup>(open_key));
    if o.menu_toggle {
        popup = popup.is_none().then_some(Popup::Actions);
    }
    if popup.is_none() && !o.menu_toggle {
        return interacted;
    }
    let loc = state.prefs.resolved_locale();
    if let Some(Popup::Actions) = popup {
        #[derive(Clone, Copy)]
        enum Act {
            Like,
            Next,
            Queue,
            Playlist,
            AddToLibrary,
            RemoveFromLibrary(TrackId),
            Radio,
            Download,
            SaveYoutube,
            Album,
            Artist,
            Share,
        }
        let m = i18n::menus_in(loc);
        let tiles = i18n::mobile_in(loc);
        let mut items = vec![
            (if t.liked { m.unlike } else { m.like }, Icon::Favorite, Act::Like),
            (tiles.tile_play_next, Icon::QueueMusic, Act::Next),
            (tiles.tile_to_queue, Icon::Add, Act::Queue),
            (m.to_playlist, Icon::PlaylistAdd, Act::Playlist),
        ];
        if !t.has_local && !t.liked {
            if !t.in_library {
                items.push((m.to_library, Icon::LibraryMusic, Act::AddToLibrary));
            } else if let Some(track) = t.track {
                items.push((m.out_of_library, Icon::LibraryMusic, Act::RemoveFromLibrary(track)));
            }
        }
        items.push((m.radio_by_track, Icon::Radio, Act::Radio));
        if !t.has_local || t.temporary {
            items.push((m.download, Icon::Download, Act::Download));
        }
        if !t.has_local && phone::youtube_available(state) {
            items.push((i18n::downloads_in(loc).save_from_youtube, Icon::Download, Act::SaveYoutube));
        }
        if t.album_id.as_ref().is_some_and(|a| on_album != Some(a)) {
            items.push((m.to_album, Icon::Album, Act::Album));
        }
        if t.artist_id().is_some() {
            items.push((m.to_artist, Icon::Person, Act::Artist));
        }
        items.push((m.share, Icon::Share, Act::Share));
        let mut menu = Menu::new(row_id.with("st-menu")).align_right(true);
        for &(label, icon, _) in &items {
            menu = menu.item(MenuItem::new(label).icon(icon));
        }
        let mut open = true;
        let pick = menu.popup(ui.ctx(), o.more_rect, &mut open);
        popup = open.then_some(Popup::Actions);
        if let Some(&(_, _, act)) = pick.and_then(|i| items.get(i)) {
            interacted = true;
            match act {
                Act::Like => out.push(Command::LikeStream { track: t.remote.clone(), on: !t.liked }),
                Act::Next => out.push(Command::PlayStreamNext(vec![t.remote.clone()])),
                Act::Queue => out.push(Command::EnqueueStream(vec![t.remote.clone()])),
                Act::Playlist => {
                    popup = Some(Popup::Playlists);
                    ui.ctx().request_repaint();
                }
                Act::AddToLibrary => out.push(Command::StreamInLibrary { track: t.remote.clone(), on: true }),
                Act::RemoveFromLibrary(track) => out.push(Command::TrackInLibrary { track, on: false }),
                Act::Radio => {
                    let seed = match t.track {
                        Some(id) => RadioSeed::Track(id),
                        None => RadioSeed::Stream(t.remote.clone()),
                    };
                    out.push(Command::StartRadio { seed });
                }
                Act::Share => out.push(Command::Share(nikgob_view::ShareTarget::StreamTrack(t.remote.clone()))),
                Act::Download => out.push(Command::DownloadStream { tracks: vec![t.remote.clone()] }),
                Act::SaveYoutube => match t.track {
                    Some(track_id) => out.push(Command::SaveTrackFromYoutube(track_id)),
                    None => out.push(Command::SaveStreamFromYoutube(vec![t.remote.clone()])),
                },
                Act::Album => {
                    if let Some(a) = &t.album_id {
                        page.nav = Some(Route::Stream(StreamPage::Album(a.clone())));
                    }
                }
                Act::Artist => {
                    if let Some(a) = t.artist_id() {
                        page.nav = Some(Route::Stream(StreamPage::Artist(a.clone())));
                    }
                }
            }
        }
    } else if let Some(Popup::Playlists) = popup {
        let mut menu = Menu::new(row_id.with("st-pl-menu"))
            .align_right(true)
            .item(MenuItem::new(i18n::pages_in(loc).liked_short).icon(Icon::Favorite));
        let mut playlists = state.library.playlists.iter().filter(|p| !p.pinned && p.id != LIKED_PLAYLIST);
        for p in playlists.clone() {
            menu = menu.item(MenuItem::new(p.display_name_in(loc)).icon(Icon::QueueMusic));
        }
        let mut open = true;
        if let Some(pick) = menu.popup(ui.ctx(), o.more_rect, &mut open) {
            interacted = true;
            if pick == 0 {
                out.push(Command::LikeStream { track: t.remote.clone(), on: true });
            } else if let Some(p) = playlists.nth(pick - 1) {
                out.push(Command::AddStreamToPlaylist(p.id, vec![t.remote.clone()]));
            }
        }
        popup = open.then_some(Popup::Playlists);
    }
    ui.ctx().data_mut(|d| match popup {
        Some(active) => {
            d.insert_temp(open_key, active);
        }
        None => d.remove::<Popup>(open_key),
    });
    interacted
}

/// Renders single-tap service tracks with optional disc headers and a menu per row.
#[allow(clippy::too_many_arguments)]
fn stream_track_list(
    ui: &mut Ui,
    id: &str,
    tracks: &[StreamTrackRow],
    numbered: bool,
    on_album: Option<&RemoteId>,
    state: &ViewState,
    play: impl Fn(usize) -> Command,
    out: &mut Vec<Command>,
    page: &mut PageOut,
) {
    let multi_disc = numbered
        && tracks.first().is_some_and(|first| {
            let d0 = first.disc_no.max(1);
            tracks.iter().any(|t| t.disc_no.max(1) != d0)
        });
    let mut draw_row = |ui: &mut Ui, i: usize, r: Rect| {
        stream_track_row(ui, r, Id::new((id, i)), &tracks[i], numbered, i, on_album, state, || play(i), out, page);
    };

    if !multi_disc {
        let area = rows::list(ui, id, tracks.len(), rows::ROW_H, draw_row);
        if !numbered && state.prefs.allow_bg_enrichment() {
            rows::prefetch_covers(ui, area, rows::ROW_H, tracks.len(), |i| tracks[i].cover_url.clone());
        }
    } else {
        let mut cur_disc = 0u32;
        for (i, t) in tracks.iter().enumerate() {
            let disc = t.disc_no.max(1);
            if disc != cur_disc {
                cur_disc = disc;
                rows::disc_header(ui, disc);
            }
            let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), rows::ROW_H), Sense::hover());
            if ui.is_rect_visible(r) {
                draw_row(ui, i, r);
            }
        }
    }
}

pub fn album(ui: &mut Ui, frame: PageFrame, id: ReleaseId, state: &ViewState, out: &mut Vec<Command>) -> PageOut {
    let d = state.release.as_ref().filter(|d| d.card.id == id);
    let mut inner = PageOut::default();
    let title = d.map_or("", |d| d.card.title.as_str());
    let mut bar = page(ui, frame, ("phone-album", id), title, COVER, |ui| {
        let Some(d) = d else {
            ui.add_space(frame.top + parts::BAR_H);
            parts::loading(ui);
            return;
        };
        let c = &d.card;
        let whole = d.partial && phone::visit_whole(ui.ctx(), id).unwrap_or(d.open_whole);
        let mine = d.partial && !whole;
        let (lines, _) = if mine { (d.mine_lines(), None) } else { d.all_lines() };
        let shown = || lines.iter().filter_map(|line| match *line {
            ReleaseLine::Track(i) => Some(&d.tracks[i]),
            ReleaseLine::Hole { .. } => None,
        });
        let n = lines.len() as u32;
        let local = shown().filter(|t| t.is_downloaded() && !t.temporary).count() as u32;
        let lacking = n.saturating_sub(local);
        let length: Duration = if mine { shown().filter_map(|t| t.duration).sum() } else { d.total_duration };
        let missing = lacking > 0 && !(d.partial && whole);

        let loc = state.prefs.resolved_locale();
        let uri = c.cover.as_ref().map(Cover::uri);
        let when = phone::fmt_album_date(d.released, c.year, state.prefs.album_date);
        let mut meta_parts = vec![release_type_label(c.release_type, loc).to_owned()];
        if let Some(w) = when {
            meta_parts.push(w);
        }
        meta_parts.push(text::tracks_in(loc, u64::from(n)));
        if !length.is_zero() {
            meta_parts.push(text::total_in(loc, length));
        }
        let meta = meta_parts.join(" • ");

        let mut sec_parts = Vec::new();
        if !(d.partial && whole) {
            if local > 0 && lacking > 0 {
                sec_parts.push(i18n_detail::fmt_downloaded_missing(local, lacking));
            } else if local == 0 {
                sec_parts.push(i18n_pages().stream.to_owned());
            }
        }
        if let Some(q) = &d.quality {
            let formatted = format_quality_for_pref(q, state.prefs.show_bitrate);
            if !formatted.is_empty() {
                sec_parts.push(formatted);
            }
        }
        if let Some(lbl) = &d.label
            && !lbl.is_empty()
        {
            sec_parts.push(lbl.clone());
        }
        let secondary = (!sec_parts.is_empty()).then(|| sec_parts.join(" • "));

        let artist_tapped = paint_head(
            ui,
            frame.top,
            Id::new(("album-head", id)),
            &HeaderSpec {
                art: HeadArt::Cover(uri.as_deref()),
                title: &c.title,
                artist: (!c.artist.is_empty()).then_some(c.artist.as_str()),
                artist_clickable: c.artist_id().is_some(),
                meta: &meta,
                secondary: secondary.as_deref(),
            },
        );
        if artist_tapped && let Some(a) = c.artist_id() {
            inner.nav = Some(Route::Artist(a));
        }

        let enabled = shown().next().is_some();
        let (play, shuffle) = play_shuffle_row(ui, Id::new(("album-ps", id)), enabled, state.prefs.resolved_locale());
        if play {
            out.push(album_play_as(d, whole, None, false));
        }
        if shuffle {
            out.push(album_play_as(d, whole, None, true));
        }

        // Utility buttons: Like, optional Download missing, optional Add whole, More ⋮.
        let wish_status = state
            .downloads
            .wishlist
            .items
            .iter()
            .find(|w| w.release == Some(id))
            .map(|w| w.status);
        let mut util_btns = vec![UtilBtn::new(Icon::Favorite).active(d.liked)];
        let dl_idx = if missing {
            let queued = matches!(
                wish_status,
                Some(WishlistStatus::New | WishlistStatus::Searching | WishlistStatus::Confirm | WishlistStatus::Downloading)
            );
            util_btns.push(UtilBtn::new(if queued { Icon::HourglassEmpty } else { Icon::Download }).active(queued));
            Some(util_btns.len() - 1)
        } else if local > 0 {
            // Fully downloaded album: show clear checked downloaded indicator.
            util_btns.push(UtilBtn::new(Icon::DownloadDone).active(true).enabled(false));
            None
        } else {
            None
        };
        let add_idx = if d.partial {
            util_btns.push(UtilBtn::new(Icon::LibraryMusic));
            Some(util_btns.len() - 1)
        } else {
            None
        };
        let more_idx = util_btns.len();
        util_btns.push(UtilBtn::new(Icon::MoreVert));

        let resp = util_row(ui, Id::new(("album-util", id)), &util_btns);
        if resp[0].clicked() {
            out.push(Command::Like(LikeTarget::Release(id), !d.liked));
        }
        if let Some(i) = dl_idx
            && resp[i].clicked()
        {
            match wish_status {
                Some(WishlistStatus::Waiting | WishlistStatus::Dismissed) | None => {
                    out.push(Command::DownloadRelease(id));
                }
                Some(_) => inner.nav = Some(Route::Downloads(nikgob_view::DownloadsTab::Wishlist)),
            }
        }
        if let Some(i) = add_idx
            && resp[i].clicked()
        {
            out.push(Command::AddWholeAlbum { id, on: true });
        }

        if !Menu::attach_idle(&resp[more_idx], ("album-menu", id)) {
            let has_unlocal = shown().any(|t| !t.is_downloaded());
            let can_save_yt = missing && has_unlocal && phone::youtube_available(state);

            #[derive(Clone, Copy)]
            enum AlbumMenu {
                Next,
                Queue,
                Radio,
                SaveYoutube,
                AddWhole,
                KeepMine,
            }
            let m = mobile_in(loc);
            let mn = menus_in(loc);
            let mut menu = Menu::new(("album-menu", id)).align_center(true);
            let mut acts = Vec::new();
            menu = menu.item(MenuItem::new(m.tile_play_next).icon(Icon::QueueMusic).enabled(enabled));
            acts.push(AlbumMenu::Next);
            menu = menu.item(MenuItem::new(m.tile_to_queue).icon(Icon::PlaylistAdd).enabled(enabled));
            acts.push(AlbumMenu::Queue);
            menu = menu.item(MenuItem::new(mn.radio_by_album).icon(Icon::Radio).enabled(enabled));
            acts.push(AlbumMenu::Radio);
            if can_save_yt {
                menu = menu.item(MenuItem::new(i18n::downloads_in(loc).save_from_youtube).icon(Icon::Download));
                acts.push(AlbumMenu::SaveYoutube);
            }
            if d.partial {
                menu = menu.item(MenuItem::new(mn.add_album).icon(Icon::LibraryMusic));
                acts.push(AlbumMenu::AddWhole);
            } else if d.added_whole {
                menu = menu.item(MenuItem::new(mn.keep_mine).icon(Icon::LibraryMusic));
                acts.push(AlbumMenu::KeepMine);
            }
            if let Some(pick) = menu.attach(&resp[more_idx])
                && let Some(act) = acts.get(pick).copied()
            {
                match act {
                    AlbumMenu::Next => out.push(Command::PlayReleaseNext(id)),
                    AlbumMenu::Queue => out.push(Command::EnqueueRelease(id)),
                    AlbumMenu::Radio => out.push(Command::StartRadio { seed: RadioSeed::Album(id) }),
                    AlbumMenu::SaveYoutube => out.push(Command::SaveReleaseFromYoutube(id)),
                    AlbumMenu::AddWhole => out.push(Command::AddWholeAlbum { id, on: true }),
                    AlbumMenu::KeepMine => out.push(Command::AddWholeAlbum { id, on: false }),
                }
            }
        }

        if d.partial {
            let all_count = d.all_lines().0.len();
            let labels = [i18n_detail::fmt_my_tracks(d.mine_lines().len()), i18n_detail::fmt_whole_album(all_count)];
            let refs = [labels[0].as_str(), labels[1].as_str()];
            let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 48.0), Sense::hover());
            let bar = row.shrink2(vec2(12.0, 0.0));
            if let Some(i) = crate::settings::segmented_bar(ui, ("phone-rel-view", id), bar, &refs, usize::from(whole)) {
                phone::show_whole(ui.ctx(), id, i == 1);
            }
            ui.add_space(10.0);
        }

        let here = Route::Release(id);
        album_lines(ui, "album-tracks", d, &lines, whole, &here, state, out, &mut inner);
    });
    bar.nav = inner.nav;
    bar.menu = inner.menu;
    bar
}

/// The playlist is among what this phone keeps (its «Избранное»).
fn pinned(pins: &MeshPins, id: PlaylistId) -> bool {
    if id == LIKED_PLAYLIST { pins.liked } else { pins.playlists.contains(&id) }
}

/// The pins with the playlist kept or let go.
pub fn toggle_pin(pins: &MeshPins, id: PlaylistId) -> MeshPins {
    let mut p = pins.clone();
    if id == LIKED_PLAYLIST {
        p.liked = !p.liked;
    } else if let Some(i) = p.playlists.iter().position(|x| *x == id) {
        p.playlists.remove(i);
    } else {
        p.playlists.push(id);
    }
    p
}

/// What a pick of the playlist's ⋮ menu asks for, as commands.
///
/// The rows are: 0 «Следующим», 1 «В очередь», 2 «Радио по плейлисту», 3 «Поделиться», 4
/// «Докачать недостающие» (only when tracks are missing), then «Скачать на
/// телефон». A frame in which the menu is closed (`None`) asks for nothing:
/// matching on `Some(i)` is what keeps an idle fully-downloaded playlist
/// from sending `DownloadTracks` (an `x if x == idx` arm matched `None` as
/// well, sixty times a second).
#[allow(clippy::too_many_arguments)]
fn playlist_menu_commands(
    pick: Option<usize>,
    empty: bool,
    has_missing: bool,
    can_toggle_pin: bool,
    id: PlaylistId,
    missing_ids: impl FnOnce() -> Vec<TrackId>,
    node_id: &str,
    pins: &MeshPins,
) -> Vec<Command> {
    let Some(i) = pick else { return Vec::new() };
    let idx_pin = if has_missing { 5 } else { 4 };
    match i {
        0 if !empty => vec![Command::PlayPlaylistNext(id)],
        1 if !empty => vec![Command::EnqueuePlaylist(id)],
        2 if !empty => vec![Command::StartRadio { seed: RadioSeed::Playlist(id) }],
        3 if !empty => vec![Command::Share(nikgob_view::ShareTarget::Playlist(id))],
        i if has_missing && i == 4 => vec![Command::DownloadTracks(missing_ids())],
        i if i == idx_pin && can_toggle_pin => vec![Command::MeshSetPins {
            node_id: node_id.to_owned(),
            pins: toggle_pin(pins, id),
        }],
        _ => Vec::new(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MissingAction {
    /// At least `n` missing tracks are not yet queued in wishlist.
    Download(usize),
    /// All missing tracks are in wishlist and `n` await user confirmation.
    Confirm(usize),
    /// All missing tracks are already queued/active in wishlist.
    InWishlist(usize),
}

fn playlist_missing_action(
    tracks: &[nikgob_view::TrackRow],
    wishlist: &[nikgob_view::WishlistRow],
) -> Option<MissingAction> {
    // A track-specific row takes precedence over a whole-release request.
    // Preserve the first matching status when duplicate requests exist.
    let mut by_track = HashMap::new();
    let mut by_release = HashMap::new();
    for w in wishlist {
        if let Some(id) = w.track {
            by_track.entry(id).or_insert(w.status);
        } else if let Some(id) = w.release {
            by_release.entry(id).or_insert(w.status);
        }
    }
    let mut missing_total = 0usize;
    let mut unqueued = 0usize;
    let mut confirm = 0usize;
    for t in tracks.iter().filter(|t| !t.is_downloaded() || t.temporary) {
        missing_total += 1;
        let status = by_track.get(&t.id).or_else(|| t.release_id.and_then(|id| by_release.get(&id))).copied();
        match status {
            Some(WishlistStatus::Confirm) => confirm += 1,
            Some(
                WishlistStatus::New
                | WishlistStatus::Waiting
                | WishlistStatus::Searching
                | WishlistStatus::Downloading,
            ) => {}
            _ => unqueued += 1,
        }
    }
    if missing_total == 0 {
        None
    } else if unqueued > 0 {
        Some(MissingAction::Download(unqueued))
    } else if confirm > 0 {
        Some(MissingAction::Confirm(confirm))
    } else {
        Some(MissingAction::InWishlist(missing_total))
    }
}

const CHIP_ROW_H: f32 = 48.0;
const CHIP_GAP: f32 = 8.0;

/// Hit rectangles relative to the strip. Each 32 dp visual is centred in a
/// full touch row, including when a long translation needs a second row.
fn download_chip_rects(width: f32, filter_w: Option<f32>, action_w: f32) -> (Option<Rect>, Rect) {
    let available = (width - 32.0).max(0.0);
    let centred = |w: f32, y| {
        let w = w.min(available);
        Rect::from_min_size(pos2((width - w) * 0.5, y), vec2(w, CHIP_ROW_H))
    };
    let Some(filter_w) = filter_w else {
        return (None, centred(action_w, 0.0));
    };
    let span = filter_w + CHIP_GAP + action_w;
    if span > available {
        return (Some(centred(filter_w, 0.0)), centred(action_w, CHIP_ROW_H));
    }
    let left = (width - span) * 0.5;
    let filter = Rect::from_min_size(pos2(left, 0.0), vec2(filter_w, CHIP_ROW_H));
    let action = Rect::from_min_size(pos2(filter.right() + CHIP_GAP, 0.0), vec2(action_w, CHIP_ROW_H));
    (Some(filter), action)
}

fn download_chips(
    ui: &mut Ui,
    id: PlaylistId,
    only_downloaded: bool,
    action: MissingAction,
    download_all: bool,
    loc: Locale,
) -> (bool, bool) {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let width = ui.available_width();
    let m = mobile_in(loc);
    let (icon, label, n) = match action {
        MissingAction::Download(n) => {
            (Icon::Download, if download_all { m.download_all } else { m.download_missing }, n)
        }
        MissingAction::Confirm(n) => (Icon::Check, m.confirm_downloads, n),
        MissingAction::InWishlist(n) => (Icon::HourglassEmpty, m.in_wishlist, n),
    };
    // Keep the 12 dp label at its natural tracking so a single missing track
    // and the full filter label can share a row on a 390 dp phone.
    let mut style = TypeRole::LabelMedium.style();
    style.tracking = 0.0;
    // Two 8 dp insets, plus a 16 dp icon and 4 dp gap on each occupied side.
    const ACTION_PAD: f32 = 36.0;
    const FILTER_PAD: f32 = ACTION_PAD + 20.0;
    let filter = only_downloaded.then(|| {
        text::line(ui, i18n::home_recs_in(loc).only_downloaded, style, s.on_secondary_container, width - 32.0 - FILTER_PAD)
    });
    let label = text::line(ui, format!("{label} ({n})"), style, s.primary, width - 32.0 - ACTION_PAD);
    let (filter_rect, action_rect) =
        download_chip_rects(width, filter.as_ref().map(|g| g.size().x + FILTER_PAD), label.size().x + ACTION_PAD);
    let (strip, _) = ui.allocate_exact_size(vec2(width, action_rect.bottom()), Sense::hover());
    let draw = |hit: Rect, key: Id, glyph: Icon, text: std::sync::Arc<egui::Galley>, selected: bool| {
        let hit = hit.translate(strip.min.to_vec2());
        let resp = ui.interact(hit, key, Sense::click());
        resp.widget_info(|| {
            if selected {
                egui::WidgetInfo::selected(egui::WidgetType::Button, true, true, text.text())
            } else {
                egui::WidgetInfo::labeled(egui::WidgetType::Button, true, text.text())
            }
        });
        let visual = hit.shrink2(vec2(0.0, 8.0));
        let (bg, ink, stroke, radius) = if selected {
            (s.secondary_container, s.on_secondary_container, Stroke::NONE, 16.0)
        } else {
            (s.surface_container_low, s.primary, Stroke::new(1.0, s.outline_variant), 12.0)
        };
        let radii = Radii::all(radius);
        paint::container(ui.painter(), visual, radii, bg, stroke);
        let opacity = if resp.is_pointer_button_down_on() {
            0.10
        } else if resp.hovered() {
            0.08
        } else {
            0.0
        };
        let layer = anim::fraction(ui.ctx(), key.with("layer"), opacity, theme.motion.fast_effects);
        paint::state_layer(ui.painter(), visual, radii, ink, layer);
        if resp.has_focus() {
            paint::focus_ring(ui.painter(), visual, radii, s.secondary);
        }
        let cy = visual.center().y;
        let slot = |x| Rect::from_center_size(pos2(x, cy), vec2(16.0, 16.0));
        glyph.widget(true, ink, 16.0).paint_at(ui, slot(visual.left() + 16.0));
        ui.painter().galley(pos2(visual.left() + 28.0, cy - text.size().y * 0.5), text, ink);
        if selected {
            Icon::Close.widget(false, ink, 16.0).paint_at(ui, slot(visual.right() - 16.0));
        }
        resp.clicked()
    };
    let clear = filter_rect
        .zip(filter)
        .is_some_and(|(rect, text)| draw(rect, Id::new(("pl-dl-only-chip", id)), Icon::DownloadDone, text, true));
    (clear, draw(action_rect, Id::new(("pl-dl-missing", id)), icon, label, false))
}

pub fn playlist(ui: &mut Ui, frame: PageFrame, id: PlaylistId, state: &ViewState, out: &mut Vec<Command>) -> PageOut {
    let d = state.playlist.as_ref().filter(|d| d.card.id == id);
    let mut inner = PageOut::default();
    let title = d.map_or("", |d| d.card.display_name());
    let mut bar = page(ui, frame, ("phone-playlist", id), title, COVER, |ui| {
        let Some(d) = d else {
            ui.add_space(frame.top + parts::BAR_H);
            parts::loading(ui);
            return;
        };
        let uri = d.card.cover.as_ref().map(Cover::uri);
        let mosaic: Vec<String> = d.card.covers.iter().map(Cover::uri).collect();
        let art = if id == LIKED_PLAYLIST {
            HeadArt::Liked
        } else if mosaic.len() >= 2 {
            HeadArt::Mosaic(&mosaic)
        } else {
            HeadArt::Cover(uri.as_deref())
        };
        let loc = state.prefs.resolved_locale();
        let m = mobile_in(loc);
        let c_str = common_in(loc);
        let mn = menus_in(loc);
        let meta = if d.total_duration.is_zero() {
            text::tracks_in(loc, d.tracks.len() as u64)
        } else {
            format!("{} • {}", text::tracks_in(loc, d.tracks.len() as u64), text::total_in(loc, d.total_duration))
        };
        let empty = d.tracks.is_empty();
        let local_count = d.tracks.iter().filter(|t| t.is_downloaded() && !t.temporary).count();
        let missing_ids = || d.tracks.iter().filter(|t| !t.is_downloaded() || t.temporary).map(|t| t.id).collect();
        let has_missing = local_count < d.tracks.len();
        let all_downloaded = !empty && !has_missing;
        let pins = &state.mesh.this.pins;
        let favorites_profile = matches!(state.mesh.this.profile, nikgob_view::MeshProfile::Favorites { .. });
        let auto_kept = state.mesh.paired && matches!(state.mesh.this.profile, nikgob_view::MeshProfile::Full | nikgob_view::MeshProfile::Library);
        let kept = pinned(pins, id);
        let downloaded_state = all_downloaded || auto_kept || (favorites_profile && kept);
        let mut sec_parts = Vec::new();
        if all_downloaded {
            sec_parts.push(m.downloaded.to_owned());
        } else if local_count > 0 {
            sec_parts.push(nikgob_core::i18n::mobile::fmt_downloaded_of_in(loc, local_count, d.tracks.len()));
        }
        if let Some(l) = &d.sync {
            sec_parts.push(l.remote.service.display_name().to_owned());
        }
        let secondary = (!sec_parts.is_empty()).then(|| sec_parts.join(" • "));

        paint_head(
            ui,
            frame.top,
            Id::new(("pl-head", id)),
            &HeaderSpec {
                art,
                title: d.card.display_name(),
                artist: None,
                artist_clickable: false,
                meta: &meta,
                secondary: secondary.as_deref(),
            },
        );
        // Primary action row: [ Play ] [ Shuffle ] [ ⋮ ]
        let s = Theme::get(ui.ctx()).scheme;
        let width = ui.available_width();
        let (row, _) = ui.allocate_exact_size(vec2(width, PILL_H), Sense::hover());
        let more_d = PILL_H;
        let bw = ((width - 32.0 - more_d - PILL_GAP * 2.0) * 0.5).max(72.0);
        let left = Rect::from_min_size(pos2(row.left() + 16.0, row.top()), vec2(bw, PILL_H));
        let mid = Rect::from_min_size(pos2(left.right() + PILL_GAP, row.top()), vec2(bw, PILL_H));
        let more = Rect::from_min_size(pos2(mid.right() + PILL_GAP, row.top()), vec2(more_d, more_d));
        if pill_button(ui, left, Id::new(("pl-ps", id, "play")), Icon::PlayArrow, c_str.play, s.primary, s.on_primary, !empty) {
            out.push(Command::PlayPlaylist { id, start: None, shuffle: false });
        }
        if pill_button(ui, mid, Id::new(("pl-ps", id, "shuffle")), Icon::Shuffle, c_str.shuffle, s.secondary_container, s.on_secondary_container, !empty) {
            out.push(Command::PlayPlaylist { id, start: None, shuffle: true });
        }
        let more_resp = circle(ui, more, Id::new(("pl-util", id, "more")), Icon::MoreVert, false, s.surface_container_high, s.on_surface, UTIL_ICON, true);

        if has_missing && let Some(action) = playlist_missing_action(&d.tracks, &state.downloads.wishlist.items) {
            let only_downloaded = state.prefs.library_only_downloaded && !state.network_offline;
            let download_all = local_count == 0 && action == MissingAction::Download(d.tracks.len());
            let (clear, picked) = download_chips(ui, id, only_downloaded, action, download_all, loc);
            if clear {
                out.push(Command::SetPref(nikgob_view::PrefPatch::LibraryOnlyDownloaded(false)));
            }
            if picked {
                match action {
                    MissingAction::Download(_) => out.push(Command::DownloadTracks(missing_ids())),
                    MissingAction::Confirm(_) => inner.nav = Some(Route::Downloads(nikgob_view::DownloadsTab::Confirm)),
                    MissingAction::InWishlist(_) => inner.nav = Some(Route::Downloads(nikgob_view::DownloadsTab::Wishlist)),
                }
            }
        } else {
            ui.add_space(12.0);
        }

        if !Menu::attach_idle(&more_resp, ("pl-menu", id)) {
            let can_toggle_pin = state.mesh.paired && favorites_profile;
            let mut menu = Menu::new(("pl-menu", id))
                .align_right(true)
                .item(MenuItem::new(m.tile_play_next).icon(Icon::QueueMusic).enabled(!empty))
                .item(MenuItem::new(m.tile_to_queue).icon(Icon::PlaylistAdd).enabled(!empty))
                .item(MenuItem::new(mn.radio_by_playlist).icon(Icon::Radio).enabled(!empty))
                .item(MenuItem::new(mn.share).icon(Icon::Share).enabled(!empty));
            // «Докачать недостающие» sits at index 4, and the pin row after it.
            if has_missing {
                menu = menu.item(MenuItem::new(m.download_missing).icon(Icon::Download));
            }
            if state.mesh.paired || all_downloaded {
                let pin_label = match (downloaded_state, can_toggle_pin) {
                    (true, true) => m.pin_remove,
                    (false, true) => m.pin_download,
                    (true, false) => m.pin_downloaded,
                    (false, false) => m.pin_not_downloaded,
                };
                menu = menu.item(
                    MenuItem::new(pin_label)
                        .icon(if downloaded_state { Icon::DownloadDone } else { Icon::Download })
                        .enabled(can_toggle_pin),
                );
            }
            // A closed menu reports no pick. (The old arm read `x if x ==
            // idx_dl_missing`, true on every idle frame of a fully-downloaded
            // playlist — `None == None` — and sent `DownloadTracks` 60 times a
            // second.)
            let pick = menu.attach(&more_resp);
            out.extend(playlist_menu_commands(
                pick,
                empty,
                has_missing,
                can_toggle_pin,
                id,
                missing_ids,
                &state.mesh.this.id,
                pins,
            ));
        }

        let here = Route::Playlist(id);
        track_list(ui, "pl-tracks", &d.tracks, false, &here, state, |i| Command::PlayPlaylist { id, start: Some(d.tracks[i].id), shuffle: false }, out, &mut inner);
    });
    bar.nav = inner.nav;
    bar.menu = inner.menu;
    bar
}

fn shuffle_with_time<T>(items: &mut [T], time: f64) {
    let seed = time.to_bits() ^ 0x9e37_79b9_7f4a_7c15;
    nikgob_core::fisher_yates_shuffle(items, seed);
}

fn discography_loading_row(ui: &mut Ui, label: &str) {
    let s = Theme::get(ui.ctx()).scheme;
    let width = ui.available_width();
    let max_text = (width - 32.0 - 24.0 - 10.0).max(64.0);
    let g = text::centred(ui, label, TypeRole::BodyMedium.style(), s.on_surface_variant, max_text, 2);
    let row_h = (g.size().y + 20.0).max(48.0);
    let (row, _) = ui.allocate_exact_size(vec2(width, row_h), Sense::hover());
    let total_w = 24.0 + 10.0 + g.size().x;
    let x0 = (row.center().x - total_w * 0.5).max(row.left() + 16.0);
    let spin = Rect::from_center_size(pos2(x0 + 12.0, row.center().y), vec2(24.0, 24.0));
    parts::put(ui, spin, LoadingIndicator::new().size(24.0));
    ui.painter().galley(
        pos2(x0 + 34.0 + g.size().x * 0.5, row.center().y - g.size().y * 0.5),
        g,
        s.on_surface_variant,
    );
}

fn append_badge(artist: &mut String, badge: &str) {
    if !artist.is_empty() {
        artist.push_str(" • ");
    }
    artist.push_str(badge);
}

pub fn artist(ui: &mut Ui, frame: PageFrame, id: ArtistId, state: &ViewState, out: &mut Vec<Command>) -> PageOut {
    let d = state.artist.as_ref().filter(|d| d.card.id == id);
    let mut inner = PageOut::default();
    let title = d.map_or("", |d| d.card.name.as_str());
    let mut bar = page(ui, frame, ("phone-artist", id), title, ARTIST_PIC, |ui| {
        let Some(d) = d else {
            ui.add_space(frame.top + parts::BAR_H);
            parts::loading(ui);
            return;
        };
        let c = &d.card;
        let uri = c.image.as_ref().map(Cover::uri);
        let loc = state.prefs.resolved_locale();
        let meta = if c.track_count > 0 { text::tracks_in(loc, u64::from(c.track_count)) } else { String::new() };
        paint_head(
            ui,
            frame.top,
            Id::new(("ar-head", id)),
            &HeaderSpec {
                art: HeadArt::Round { uri: uri.as_deref(), initials: text::initials(&c.name) },
                title: &c.name,
                artist: c.latin.as_deref(),
                artist_clickable: false,
                meta: &meta,
                secondary: None,
            },
        );
        let has_tracks = c.track_count > 0 || !d.top_tracks.is_empty() || !d.popular_tracks.is_empty();
        let (play, shuffle) = play_shuffle_row(ui, Id::new(("ar-ps", id)), has_tracks, loc);
        if play || shuffle {
            out.push(Command::PlayArtist { id, shuffle });
        }
        let resp = util_row(
            ui,
            Id::new(("ar-util", id)),
            &[
                UtilBtn::new(Icon::Favorite).active(d.liked),
                UtilBtn::new(Icon::Radio).enabled(has_tracks),
            ],
        );
        if resp[0].clicked() {
            out.push(Command::Like(LikeTarget::Artist(id), !d.liked));
        }
        if resp[1].clicked() {
            out.push(Command::StartRadio { seed: RadioSeed::Artist(id) });
        }

        let here = Route::Artist(id);
        let detail_strings = i18n::detail_in(loc);
        let showing_popular_loading = d.popular_tracks.is_empty() && d.top_tracks.is_empty() && d.discography.loading;
        if !d.popular_tracks.is_empty() {
            parts::section_head(ui, detail_strings.popular_tracks);
            let picks: Vec<SearchPick> = d.popular_tracks.iter().map(SearchTrack::pick).collect();
            let context = QueueOrigin::Artist(c.name.clone());
            let has_mesh_peer = rows::has_mesh_peer(state);
            let allow_web_prefetch = state.prefs.allow_bg_enrichment();
            let area = rows::list(ui, "ar-popular", d.popular_tracks.len(), rows::ROW_H, |ui, i, r| match &d.popular_tracks[i] {
                SearchTrack::Library(t) => {
                    let look = Look::list_with_peer(t, state, has_mesh_peer);
                    let display = (!t.is_downloaded() && t.in_library).then(|| {
                        let mut copy = t.clone();
                        append_badge(&mut copy.artist, detail_strings.badge_in_library);
                        copy
                    });
                    let shown = display.as_ref().unwrap_or(t);
                    let o = rows::track(ui, r, Id::new(("ar-pop-lib", i)), shown, look, state);
                    if o.tap {
                        out.push(if look.playing {
                            Command::TogglePlay
                        } else {
                            Command::PlaySearch {
                                tracks: picks.clone(),
                                start: i,
                                context: context.clone(),
                            }
                        });
                    }
                    if o.play_next {
                        out.push(Command::PlayNext(vec![t.id]));
                    }
                    if o.menu {
                        inner.menu = Some((t.clone(), here.clone()));
                    }
                }
                SearchTrack::Stream(t) => {
                    let mut shown = t.clone();
                    shown.album = None;
                    if !t.has_local || t.temporary {
                        let badge = if t.in_library { detail_strings.badge_in_library } else { detail_strings.badge_stream };
                        append_badge(&mut shown.artist, badge);
                    }
                    stream_track_row(
                        ui,
                        r,
                        Id::new(("ar-pop-st", i)),
                        &shown,
                        false,
                        i,
                        None,
                        state,
                        || Command::PlaySearch {
                            tracks: picks.clone(),
                            start: i,
                            context: context.clone(),
                        },
                        out,
                        &mut inner,
                    );
                }
            });
            rows::prefetch_covers(ui, area, rows::ROW_H, d.popular_tracks.len(), |i| match &d.popular_tracks[i] {
                SearchTrack::Library(t) => t
                    .cover
                    .as_ref()
                    .filter(|c| allow_web_prefetch || c.web_url().is_none())
                    .map(|c| c.uri()),
                SearchTrack::Stream(t) => allow_web_prefetch.then(|| t.cover_url.clone()).flatten(),
            });
        } else if !d.top_tracks.is_empty() {
            parts::section_head(ui, detail_strings.popular_tracks);
            let top = &d.top_tracks[..d.top_tracks.len().min(5)];
            let ids: Vec<TrackId> = top.iter().map(|t| t.id).collect();
            let context = QueueOrigin::Artist(c.name.clone());
            track_list(ui, "ar-top", top, false, &here, state, |i| Command::PlayTracks { tracks: ids.clone(), start: i, context: context.clone() }, out, &mut inner);
        } else if showing_popular_loading {
            parts::section_head(ui, detail_strings.popular_tracks);
            discography_loading_row(ui, detail_strings.discography_loading);
        }
        let m = i18n::mobile_in(loc);
        for (name, releases) in [(m.chip_albums, &d.albums), (m.singles_eps, &d.singles_eps)] {
            if releases.is_empty() {
                continue;
            }
            parts::section_head(ui, name);
            parts::grid2_prefetch(
                ui,
                name,
                releases.len(),
                |ctx, i, sz| {
                    if let Some(c) = &releases[i].cover {
                        nikgob_md3e::covers::prefetch(ctx, &c.uri(), sz);
                    }
                },
                |ui, i, r| {
                    let rel = &releases[i];
                    let uri = rel.cover.as_ref().map(Cover::uri);
                    let sub = rel.year.map(|y| y.to_string()).unwrap_or_default();
                    if parts::grid_card(ui, r, Id::new(("ar-rel", rel.id)), uri.as_deref(), &rel.title, &sub, Picture::Square).clicked() {
                        inner.nav = Some(Route::Release(rel.id));
                    }
                },
            );
        }
        if !d.discography.albums.is_empty() {
            parts::section_head(ui, detail_strings.not_in_library);
            stream_album_grid(ui, "ar-disco", &d.discography.albums, state.prefs.allow_bg_enrichment(), &mut inner);
        } else if d.discography.loading && !showing_popular_loading {
            parts::section_head(ui, detail_strings.not_in_library);
            discography_loading_row(ui, detail_strings.discography_loading);
        } else if let Some(err) = &d.discography.error {
            parts::section_head(ui, detail_strings.not_in_library);
            parts::error(ui, detail_strings.discography_error);
            let trimmed = err.trim();
            if !trimmed.is_empty() && trimmed != detail_strings.discography_error {
                let s = Theme::get(ui.ctx()).scheme;
                let width = (ui.available_width() - 32.0).max(1.0);
                centred_line(ui, trimmed, TypeRole::BodySmall.style(), s.on_surface_variant, width);
                ui.add_space(8.0);
            }
            ui.vertical_centered(|ui| {
                if ui
                    .add(
                        Button::new(detail_strings.discography_retry)
                            .icon(Icon::Refresh)
                            .style(Style::Tonal)
                            .id_salt(("ar-disco-retry", id)),
                    )
                    .clicked()
                {
                    out.push(Command::LoadDiscography(id));
                }
            });
        }
    });
    bar.nav = inner.nav;
    bar.menu = inner.menu;
    bar
}

fn stream_album_grid(
    ui: &mut Ui,
    id: &str,
    albums: &[impl Borrow<StreamAlbumCard>],
    allow_web_prefetch: bool,
    inner: &mut PageOut,
) {
    parts::grid2_prefetch(
        ui,
        id,
        albums.len(),
        |ctx, i, sz| {
            let a: &StreamAlbumCard = albums[i].borrow();
            if allow_web_prefetch && let Some(u) = &a.cover_url {
                nikgob_md3e::covers::prefetch(ctx, u, sz);
            }
        },
        |ui, i, r| {
            let a: &StreamAlbumCard = albums[i].borrow();
            let mut sub_parts = Vec::new();
            if let Some(y) = a.year {
                sub_parts.push(y.to_string());
            }
            if let Some(have) = a.have.label() {
                sub_parts.push(have);
            }
            let sub = sub_parts.join(" • ");
            if parts::grid_card(ui, r, Id::new((id, &a.remote)), a.cover_url.as_deref(), &a.title, &sub, Picture::Square).clicked() {
                inner.nav = Some(Route::Stream(StreamPage::Album(a.remote.clone())));
            }
        },
    );
}

/// Service album, playlist, or artist page (`Route::Stream`).
pub fn stream(ui: &mut Ui, frame: PageFrame, target: &StreamPage, state: &ViewState, out: &mut Vec<Command>) -> PageOut {
    let view = state.stream_page.as_ref().filter(|v| &v.page == target);
    let title = view.map_or("", |v| v.title.as_str());
    let pic = match target {
        StreamPage::Artist(_) => ARTIST_PIC,
        StreamPage::Album(_) | StreamPage::Playlist(_) => COVER,
    };
    let mut inner = PageOut::default();
    let mut bar = page(ui, frame, ("phone-stream", target), title, pic, |ui| {
        let Some(v) = view.filter(|v| !v.loading) else {
            ui.add_space(frame.top + parts::BAR_H);
            parts::loading(ui);
            return;
        };
        if let Some(err) = &v.error {
            let loc = state.prefs.resolved_locale();
            ui.add_space(frame.top + parts::BAR_H + 16.0);
            parts::error(ui, err);
            ui.vertical_centered(|ui| {
                if ui.add(Button::new(common_in(loc).retry).style(Style::Tonal).icon(Icon::Refresh).id_salt("phone-st-retry")).clicked() {
                    out.push(Command::LoadStream(target.clone()));
                }
            });
            return;
        }
        match target {
            StreamPage::Album(id) => stream_album_body(ui, frame.top, id, v, state, out, &mut inner),
            StreamPage::Playlist(id) => stream_playlist_body(ui, frame.top, id, v, state, out, &mut inner),
            StreamPage::Artist(id) => stream_artist_body(ui, frame.top, id, v, state, out, &mut inner),
        }
    });
    bar.nav = inner.nav;
    bar.menu = inner.menu;
    bar
}

fn stream_album_body(
    ui: &mut Ui,
    top: f32,
    id: &RemoteId,
    v: &nikgob_view::StreamPageView,
    state: &ViewState,
    out: &mut Vec<Command>,
    inner: &mut PageOut,
) {
    let loc = state.prefs.resolved_locale();
    let when = phone::fmt_album_date(v.released, v.year, state.prefs.album_date);
    let mut meta_parts = Vec::new();
    if let Some(rt) = v.release_type {
        meta_parts.push(release_type_label(rt, loc).to_owned());
    }
    if let Some(w) = when {
        meta_parts.push(w);
    }
    meta_parts.push(text::tracks_in(loc, v.tracks.len() as u64));
    if !v.total_duration.is_zero() {
        meta_parts.push(text::total_in(loc, v.total_duration));
    }
    let meta = meta_parts.join(" • ");
    let mut sec_parts = vec![id.service.display_name().to_owned()];
    if let Some(have) = v.have.files_label() {
        sec_parts.push(have);
    }
    let secondary = sec_parts.join(" • ");

    let artist_id = v.subtitle_artists.main().cloned();
    let artist_tapped = paint_head(
        ui,
        top,
        Id::new(("st-album-head", id)),
        &HeaderSpec {
            art: HeadArt::Cover(v.cover_url.as_deref()),
            title: &v.title,
            artist: (!v.subtitle.is_empty()).then_some(v.subtitle.as_str()),
            artist_clickable: artist_id.is_some(),
            meta: &meta,
            secondary: Some(&secondary),
        },
    );
    if artist_tapped && let Some(a) = artist_id {
        inner.nav = Some(Route::Stream(StreamPage::Artist(a)));
    }

    if let Some(rel) = v.release.filter(|_| v.have.in_library > 0 || v.library.as_ref().is_some_and(|l| l.1.in_library > 0)) {
        ui.vertical_centered(|ui| {
            if ui.add(AssistChip::new(streams_ui_in(loc).open_in_library).icon(Icon::LibraryMusic).id_salt(("phone-st-lib", id))).clicked() {
                inner.nav = Some(Route::Release(rel));
            }
        });
        ui.add_space(10.0);
    }

    let enabled = !v.tracks.is_empty();
    let (play, shuffle) = play_shuffle_row(ui, Id::new(("st-album-ps", id)), enabled, state.prefs.resolved_locale());
    if play {
        out.push(Command::PlayStreamAlbum { id: id.clone(), start: None, shuffle: false });
    }
    if shuffle {
        out.push(Command::PlayStreamAlbum { id: id.clone(), start: None, shuffle: true });
    }

    let local = v.tracks.iter().filter(|t| t.has_local && !t.temporary).count();
    let all_local = v.have.complete() || (!v.tracks.is_empty() && local == v.tracks.len());
    let wish_status = v.release.and_then(|rel| state.downloads.wishlist.items.iter().find(|w| w.release == Some(rel)).map(|w| w.status));
    let dl_queued = matches!(
        wish_status,
        Some(WishlistStatus::New | WishlistStatus::Searching | WishlistStatus::Confirm | WishlistStatus::Downloading)
    );
    let dl_icon = if all_local {
        Icon::DownloadDone
    } else if dl_queued {
        Icon::HourglassEmpty
    } else {
        Icon::Download
    };
    let resp = util_row(
        ui,
        Id::new(("st-album-util", id)),
        &[
            UtilBtn::new(Icon::Favorite).active(v.liked),
            UtilBtn::new(dl_icon).active(all_local || dl_queued).enabled(!all_local),
            UtilBtn::new(Icon::MoreVert),
        ],
    );
    if resp[0].clicked() {
        out.push(Command::LikeStreamAlbum { album: id.clone(), on: !v.liked });
    }
    if resp[1].clicked() {
        if dl_queued {
            inner.nav = Some(Route::Downloads(nikgob_view::DownloadsTab::Wishlist));
        } else {
            out.push(Command::DownloadStreamAlbum(id.clone()));
        }
    }
    if !Menu::attach_idle(&resp[2], ("st-album-menu", id)) {
        let remotes = || v.tracks.iter().map(|t| t.remote.clone()).collect();
        let has_unlocal = v.tracks.iter().any(|t| !t.has_local);
        let can_save_yt = enabled && has_unlocal && phone::youtube_available(state);
        #[derive(Clone, Copy)]
        enum StAlbumMenu {
            Next,
            Queue,
            Radio,
            SaveYoutube,
        }
        let m = mobile_in(loc);
        let mn = menus_in(loc);
        let mut menu = Menu::new(("st-album-menu", id)).align_center(true);
        let mut acts = Vec::new();
        menu = menu.item(MenuItem::new(m.tile_play_next).icon(Icon::QueueMusic).enabled(enabled));
        acts.push(StAlbumMenu::Next);
        menu = menu.item(MenuItem::new(m.tile_to_queue).icon(Icon::PlaylistAdd).enabled(enabled));
        acts.push(StAlbumMenu::Queue);
        menu = menu.item(MenuItem::new(mn.radio_by_album).icon(Icon::Radio).enabled(enabled));
        acts.push(StAlbumMenu::Radio);
        if can_save_yt {
            menu = menu.item(MenuItem::new(i18n::downloads_in(loc).save_from_youtube).icon(Icon::Download));
            acts.push(StAlbumMenu::SaveYoutube);
        }
        if let Some(pick) = menu.attach(&resp[2])
            && let Some(act) = acts.get(pick).copied()
        {
            match act {
                StAlbumMenu::Next => out.push(Command::PlayStreamNext(remotes())),
                StAlbumMenu::Queue => out.push(Command::EnqueueStream(remotes())),
                StAlbumMenu::Radio => out.push(Command::StartRadio { seed: RadioSeed::StreamAlbum(id.clone()) }),
                StAlbumMenu::SaveYoutube => out.push(Command::SaveStreamFromYoutube(remotes())),
            }
        }
    }

    stream_track_list(
        ui,
        "phone-st-album-tracks",
        &v.tracks,
        true,
        Some(id),
        state,
        |i| Command::PlayStreamAlbum { id: id.clone(), start: Some(v.tracks[i].remote.clone()), shuffle: false },
        out,
        inner,
    );
}

fn stream_playlist_body(
    ui: &mut Ui,
    top: f32,
    id: &RemoteId,
    v: &nikgob_view::StreamPageView,
    state: &ViewState,
    out: &mut Vec<Command>,
    inner: &mut PageOut,
) {
    let loc = state.prefs.resolved_locale();
    let mut meta_parts = vec![text::tracks_in(loc, v.tracks.len() as u64)];
    if !v.total_duration.is_zero() {
        meta_parts.push(text::total_in(loc, v.total_duration));
    }
    let meta = meta_parts.join(" • ");
    paint_head(
        ui,
        top,
        Id::new(("st-pl-head", id)),
        &HeaderSpec {
            art: HeadArt::Cover(v.cover_url.as_deref()),
            title: &v.title,
            artist: (!v.subtitle.is_empty()).then_some(v.subtitle.as_str()),
            artist_clickable: false,
            meta: &meta,
            secondary: Some(id.service.display_name()),
        },
    );
    let enabled = !v.tracks.is_empty();
    let (play, shuffle) = play_shuffle_row(ui, Id::new(("st-pl-ps", id)), enabled, state.prefs.resolved_locale());
    if play {
        out.push(Command::PlayStreamPlaylist { id: id.clone(), start: None, shuffle: false });
    }
    if shuffle {
        out.push(Command::PlayStreamPlaylist { id: id.clone(), start: None, shuffle: true });
    }
    let followed = v.playlist.is_some();
    let resp = util_row(
        ui,
        Id::new(("st-pl-util", id)),
        &[
            UtilBtn::new(if followed { Icon::Check } else { Icon::LibraryMusic }).active(followed),
            UtilBtn::new(Icon::MoreVert),
        ],
    );
    if resp[0].clicked() {
        match v.playlist {
            Some(p) => inner.nav = Some(Route::Playlist(p)),
            None => out.push(Command::FollowStreamPlaylist(id.clone())),
        }
    }
    if !Menu::attach_idle(&resp[1], ("st-pl-menu", id)) {
        let remotes = || v.tracks.iter().map(|t| t.remote.clone()).collect();
        let m = mobile_in(loc);
        let mn = menus_in(loc);
        let menu = Menu::new(("st-pl-menu", id))
            .align_center(true)
            .item(MenuItem::new(m.tile_play_next).icon(Icon::QueueMusic).enabled(enabled))
            .item(MenuItem::new(m.tile_to_queue).icon(Icon::PlaylistAdd).enabled(enabled))
            .item(MenuItem::new(mn.radio_by_playlist).icon(Icon::Radio).enabled(enabled))
            .item(MenuItem::new(mn.share).icon(Icon::Share));
        match menu.attach(&resp[1]) {
            Some(0) => out.push(Command::PlayStreamNext(remotes())),
            Some(1) => out.push(Command::EnqueueStream(remotes())),
            Some(2) => out.push(Command::StartRadio { seed: RadioSeed::StreamPlaylist(id.clone()) }),
            Some(3) => out.push(Command::Share(nikgob_view::ShareTarget::StreamPlaylist(id.clone()))),
            _ => {}
        }
    }

    stream_track_list(
        ui,
        "phone-st-pl-tracks",
        &v.tracks,
        false,
        None,
        state,
        |i| Command::PlayStreamPlaylist { id: id.clone(), start: Some(v.tracks[i].remote.clone()), shuffle: false },
        out,
        inner,
    );
}

fn stream_artist_body(
    ui: &mut Ui,
    top: f32,
    id: &RemoteId,
    v: &nikgob_view::StreamPageView,
    state: &ViewState,
    out: &mut Vec<Command>,
    inner: &mut PageOut,
) {
    let allow_web_prefetch = state.prefs.allow_bg_enrichment();
    let loc = state.prefs.resolved_locale();
    let mut meta = if v.albums.is_empty() && !v.tracks.is_empty() {
        text::tracks_in(loc, v.tracks.len() as u64)
    } else {
        streams_ui::releases_count_in(loc, v.albums.len() as u64)
    };
    let have: u32 = v.albums.iter().map(|a| a.have.local).sum();
    if have > 0 {
        meta = format!("{meta} • {}", streams_ui::have_tracks_in(loc, u64::from(have)));
    }
    paint_head(
        ui,
        top,
        Id::new(("st-ar-head", id)),
        &HeaderSpec {
            art: HeadArt::Round { uri: v.cover_url.as_deref(), initials: text::initials(&v.title) },
            title: &v.title,
            artist: None,
            artist_clickable: false,
            meta: &meta,
            secondary: Some(id.service.display_name()),
        },
    );

    let newest = v.albums.first();
    let playable = newest.is_some() || !v.tracks.is_empty();
    let (play, shuffle) = play_shuffle_row(ui, Id::new(("st-ar-ps", id)), playable, loc);
    let remotes = || v.tracks.iter().map(|t| t.remote.clone()).collect::<Vec<_>>();
    if play || shuffle {
        if !v.tracks.is_empty() {
            let mut tracks = remotes();
            if shuffle {
                shuffle_with_time(&mut tracks, ui.ctx().input(|i| i.time));
            }
            out.push(Command::PlayStreamTracks {
                tracks,
                start: 0,
                context: QueueOrigin::Artist(v.title.clone()),
            });
        } else if let Some(a) = newest {
            out.push(Command::PlayStreamAlbum { id: a.remote.clone(), start: None, shuffle });
        }
    }

    if let Some(lib_artist) = v.artist {
        let resp = util_row(
            ui,
            Id::new(("st-ar-util", id)),
            &[
                UtilBtn::new(Icon::Favorite).active(v.liked),
                UtilBtn::new(Icon::Radio),
                UtilBtn::new(Icon::LibraryMusic),
            ],
        );
        if resp[0].clicked() {
            out.push(Command::Like(LikeTarget::Artist(lib_artist), !v.liked));
        }
        if resp[1].clicked() {
            out.push(Command::StartRadio { seed: RadioSeed::Artist(lib_artist) });
        }
        if resp[2].clicked() {
            inner.nav = Some(Route::Artist(lib_artist));
        }
    }

    if !v.tracks.is_empty() {
        parts::section_head(ui, i18n::detail_in(loc).popular_tracks);
        stream_track_list(
            ui,
            "phone-st-ar-top",
            &v.tracks,
            false,
            None,
            state,
            |i| Command::PlayStreamTracks {
                tracks: remotes(),
                start: i,
                context: QueueOrigin::Artist(v.title.clone()),
            },
            out,
            inner,
        );
    }

    let (albums, singles): (Vec<&StreamAlbumCard>, Vec<&StreamAlbumCard>) =
        v.albums.iter().partition(|a| matches!(a.release_type, ReleaseType::Album | ReleaseType::Compilation));
    let m = i18n::mobile_in(loc);
    for (label, list, salt) in [(m.chip_albums, albums, "st-ar-alb"), (m.singles_eps, singles, "st-ar-sng")] {
        if list.is_empty() {
            continue;
        }
        parts::section_head(ui, label);
        stream_album_grid(ui, salt, &list, allow_web_prefetch, inner);
    }
}

/// Mix page (`Route::Mix`).
pub fn mix(ui: &mut Ui, frame: PageFrame, key: MixKey, world: Option<&str>, state: &ViewState, out: &mut Vec<Command>) -> PageOut {
    let lanes = match world {
        None => Some(state.home.lanes.as_slice()),
        Some(w) => state.world.as_ref().filter(|v| v.world.key == w).map(|v| v.mixes.as_slice()),
    };
    let lane = lanes.and_then(|ls| ls.iter().find(|l| l.key == key));
    let title = lane.map_or("", |l| l.title.as_str());
    let mut inner = PageOut::default();
    let mut bar = page(ui, frame, ("phone-mix", key, world), title, COVER, |ui| {
        let Some(lanes) = lanes else {
            ui.add_space(frame.top + parts::BAR_H);
            parts::loading(ui);
            return;
        };
        let loc = state.prefs.resolved_locale();
        let Some(l) = lanes.iter().find(|l| l.key == key) else {
            ui.add_space(frame.top + parts::BAR_H + 16.0);
            parts::error(ui, detail_in(loc).gone_title);
            return;
        };
        let local_only = state.prefs.mixes_downloaded_only;
        let with_new = world.is_none() && state.prefs.mixes_with_new && !local_only;
        let mut covers: Vec<String> = l.covers.iter().map(Cover::uri).collect();
        if with_new && let Some(c) = &l.new_cover {
            covers.truncate(3);
            if covers.len() == 3 {
                covers.push(c.uri());
            }
        }
        let new_rows: &[StreamTrackRow] = if with_new { &l.new_tracks } else { &[] };
        let count = (l.tracks.len() + new_rows.len()) as u64;
        let total: Duration = l.tracks.iter().filter_map(|t| t.duration).chain(new_rows.iter().filter_map(|t| t.duration)).sum();
        let meta = if total.is_zero() {
            format!("{} • {}", detail_in(loc).mix_kicker, text::tracks_in(loc, count))
        } else {
            format!("{} • {} • {}", detail_in(loc).mix_kicker, text::tracks_in(loc, count), text::total_in(loc, total))
        };
        let artists_line = if l.artists.is_empty() { None } else { Some(l.artists.iter().take(4).cloned().collect::<Vec<_>>().join(", ")) };
        paint_head(
            ui,
            frame.top,
            Id::new(("mix-head", key)),
            &HeaderSpec {
                art: HeadArt::Mosaic(&covers),
                title: &l.title,
                artist: None,
                artist_clickable: false,
                meta: &meta,
                secondary: artists_line.as_deref(),
            },
        );
        let enabled = !l.tracks.is_empty() || !new_rows.is_empty();
        let (play, shuffle) = play_shuffle_row(ui, Id::new(("mix-ps", key)), enabled, state.prefs.resolved_locale());
        if play {
            out.push(Command::PlayMix { id: l.id() });
        }
        let ids = || l.tracks.iter().map(|t| t.id).collect::<Vec<_>>();
        if shuffle {
            if !l.tracks.is_empty() {
                let mut shuffled = ids();
                shuffle_with_time(&mut shuffled, ui.ctx().input(|i| i.time));
                out.push(Command::PlayTracks { tracks: shuffled, start: 0, context: l.origin() });
            } else if !new_rows.is_empty() {
                let mut tracks: Vec<RemoteId> = new_rows.iter().map(|r| r.remote.clone()).collect();
                shuffle_with_time(&mut tracks, ui.ctx().input(|i| i.time));
                out.push(Command::PlayStreamTracks { tracks, start: 0, context: l.origin() });
            }
        }
        let resp = util_row(ui, Id::new(("mix-util", key)), &[UtilBtn::new(Icon::Refresh), UtilBtn::new(Icon::MoreVert)]);
        if resp[0].clicked() {
            out.push(Command::RefreshMix { id: l.id() });
        }
        if !Menu::attach_idle(&resp[1], ("mix-menu", key)) {
            let m = mobile_in(loc);
            let menu = Menu::new(("mix-menu", key))
                .align_center(true)
                .item(MenuItem::new(m.tile_play_next).icon(Icon::QueueMusic).enabled(!l.tracks.is_empty()))
                .item(MenuItem::new(m.tile_to_queue).icon(Icon::PlaylistAdd).enabled(!l.tracks.is_empty()))
                .item(MenuItem::new(m.save_queue_title).icon(Icon::LibraryMusic).enabled(!l.tracks.is_empty()));
            match menu.attach(&resp[1]) {
                Some(0) => out.push(Command::PlayNext(ids())),
                Some(1) => out.push(Command::Enqueue(ids())),
                Some(2) => out.push(Command::SaveTracksAsPlaylist {
                    name: l.origin().save_name().unwrap_or_else(|| l.title.clone()),
                    tracks: ids(),
                }),
                _ => {}
            }
        }

        let here = Route::Mix { key, world: world.map(str::to_owned) };
        if !l.tracks.is_empty() {
            track_list(
                ui,
                "phone-mix-tracks",
                &l.tracks,
                false,
                &here,
                state,
                |i| Command::PlayTracks { tracks: ids(), start: i, context: l.origin() },
                out,
                &mut inner,
            );
        }
        if !new_rows.is_empty() {
            stream_track_list(
                ui,
                "phone-mix-new",
                new_rows,
                false,
                None,
                state,
                |i| Command::PlayStreamTracks {
                    tracks: new_rows.iter().map(|r| r.remote.clone()).collect(),
                    start: i,
                    context: l.origin(),
                },
                out,
                &mut inner,
            );
        }
    });
    bar.nav = inner.nav;
    bar.menu = inner.menu;
    bar
}

#[cfg(test)]
mod tests {
    use super::*;
    use nikgob_core::model::Uuid;

    #[test]
    fn a_pin_comes_and_goes() {
        let a = PlaylistId(Uuid::from_u128(7));
        let p = MeshPins::default();
        let on = toggle_pin(&p, a);
        assert!(pinned(&on, a));
        assert!(!pinned(&toggle_pin(&on, a), a));
        let liked = toggle_pin(&p, LIKED_PLAYLIST);
        assert!(liked.liked && pinned(&liked, LIKED_PLAYLIST));
    }

    /// An idle frame of a playlist kept whole on the phone: the ⋮ menu
    /// reports no pick and nothing at all is sent — above all no
    /// `DownloadTracks` (a `x if x == idx_dl_missing` arm was true of a
    /// closed menu too, `None == None`, every frame).
    #[test]
    fn a_fully_downloaded_playlist_sends_nothing_while_its_menu_is_closed() {
        let id = PlaylistId(Uuid::from_u128(9));
        let pins = MeshPins::default();
        let sent = playlist_menu_commands(None, false, false, true, id, Vec::new, "node", &pins);
        assert!(sent.is_empty(), "{sent:?}");
        assert!(!sent.iter().any(|c| matches!(c, Command::DownloadTracks(_))));
        // Index 4 is the pin row when nothing is missing: never a download.
        let sent = playlist_menu_commands(Some(4), false, false, true, id, Vec::new, "node", &pins);
        assert!(!sent.iter().any(|c| matches!(c, Command::DownloadTracks(_))), "{sent:?}");
    }

    /// Every row of the playlist's ⋮ menu asks for its own thing, whatever
    /// is missing.
    #[test]
    fn the_playlist_menu_rows_pick_what_they_say() {
        let id = PlaylistId(Uuid::from_u128(9));
        let pins = MeshPins::default();
        let missing = [TrackId(Uuid::from_u128(1)), TrackId(Uuid::from_u128(2))];
        let pick = |i: usize, empty: bool, has_missing: bool, can_pin: bool, miss: &[TrackId]| {
            playlist_menu_commands(Some(i), empty, has_missing, can_pin, id, || miss.to_vec(), "node", &pins)
        };
        assert_eq!(pick(0, false, true, true, &missing), vec![Command::PlayPlaylistNext(id)]);
        assert_eq!(pick(1, false, true, true, &missing), vec![Command::EnqueuePlaylist(id)]);
        assert_eq!(pick(2, false, true, true, &missing), vec![Command::StartRadio { seed: RadioSeed::Playlist(id) }]);
        assert_eq!(pick(3, false, true, true, &missing), vec![Command::Share(nikgob_view::ShareTarget::Playlist(id))]);
        assert_eq!(pick(4, false, true, true, &missing), vec![Command::DownloadTracks(missing.to_vec())]);
        assert!(matches!(pick(5, false, true, true, &missing).as_slice(), [Command::MeshSetPins { .. }]));
        // Nothing missing: the pin row is at 4, and an empty playlist stays
        // empty whatever is asked of it.
        assert!(matches!(pick(4, false, false, true, &[]).as_slice(), [Command::MeshSetPins { .. }]));
        assert!(pick(0, true, true, true, &missing).is_empty());
        // A pin row that cannot be toggled asks for nothing.
        assert!(pick(5, false, true, false, &missing).is_empty());
    }

    #[test]
    fn the_action_layout_centres_on_a_phone() {
        assert_eq!(COVER, 220.0);
        assert_eq!(COVER_R, 20.0);
        assert_eq!(pill_pair_width(360.0), 159.0);
        assert_eq!(pill_pair_width(384.0), 171.0);
        assert_eq!(pill_pair_width(412.0), 185.0);
        // 3 utility circles: 3*44 + 2*12 = 156 -> (384 - 156) / 2 = 114
        assert_eq!(util_origin(384.0, 3), 114.0);
    }

    #[test]
    fn download_chips_centre_and_wrap_only_past_the_phone_margins() {
        let (filter, action) = download_chip_rects(390.0, Some(150.0), 200.0);
        let filter = filter.unwrap();
        assert_eq!((filter.left(), action.right()), (16.0, 374.0));
        assert_eq!(action.left() - filter.right(), 8.0);
        assert_eq!(action.bottom(), 48.0);

        let (filter, action) = download_chip_rects(390.0, Some(150.0), 201.0);
        let filter = filter.unwrap();
        assert_eq!((filter.center().x, action.center().x), (195.0, 195.0));
        assert_eq!(filter.bottom(), action.top());
        assert_eq!(action.bottom(), 96.0);

        let (filter, action) = download_chip_rects(320.0, None, 400.0);
        assert!(filter.is_none());
        assert_eq!((action.left(), action.width(), action.bottom()), (16.0, 288.0, 48.0));
    }

    #[test]
    fn one_missing_track_and_the_filter_share_a_phone_row() {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        nikgob_md3e::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        nikgob_md3e::icons::install(&ctx);
        Theme::default().install(&ctx);
        let mut height = 0.0;
        let mut rendered = ctx.run_ui(Default::default(), |ui| {
            ui.set_width(390.0);
            ui.spacing_mut().item_spacing.y = 0.0;
            let top = ui.next_widget_position().y;
            assert_eq!(download_chips(ui, LIKED_PLAYLIST, true, MissingAction::Download(1), false, Locale::Ru), (false, false));
            height = ui.next_widget_position().y - top;
        });
        rendered.textures_delta.clear();
        assert_eq!(height, 48.0);
    }

    #[test]
    fn playlist_missing_action_reflects_wishlist_status() {
        let mk_track = |n: u128, has_local: bool| nikgob_view::TrackRow {
            id: TrackId(Uuid::from_u128(n)),
            title: format!("Track {n}"),
            artist: "Artist".into(),
            album: None,
            release_id: None,
            artists: Default::default(),
            disc_no: 1,
            track_no: n as u32,
            duration: None,
            quality: None,
            source: None,
            has_local,
            recording_local: false,
            liked: false,
            cover: None,
            clip: false,
            in_library: true,
            temporary: false,
        };
        let mk_wish = |id: TrackId, status: WishlistStatus| nikgob_view::WishlistRow {
            id: nikgob_view::WishlistId(Uuid::from_u128(99)),
            title: String::new(),
            artist: String::new(),
            album: None,
            track: Some(id),
            release: None,
            artist_id: None,
            status,
            scope: nikgob_view::WishlistScope::Track,
            origin: nikgob_view::WishlistOrigin::Manual,
            note: None,
            next_try: None,
            attempts: 0,
            can_save_from_youtube: false,
            cover: None,
            transfer: None,
            confirm_files: false,
            missing: 0,
            has_copy: false,
            source: None,
            upgrade: None,
        };
        let t1 = mk_track(1, true);
        let t2 = mk_track(2, false);
        let t3 = mk_track(3, false);
        assert_eq!(playlist_missing_action(std::slice::from_ref(&t1), &[]), None);
        assert_eq!(playlist_missing_action(&[t1.clone(), t2.clone(), t3.clone()], &[]), Some(MissingAction::Download(2)));
        assert_eq!(
            playlist_missing_action(&[t1.clone(), t2.clone(), t3.clone()], &[mk_wish(t2.id, WishlistStatus::Searching)]),
            Some(MissingAction::Download(1)),
        );
        assert_eq!(
            playlist_missing_action(
                &[t1.clone(), t2.clone(), t3.clone()],
                &[mk_wish(t2.id, WishlistStatus::Confirm), mk_wish(t3.id, WishlistStatus::Waiting)],
            ),
            Some(MissingAction::Confirm(1)),
        );
        assert_eq!(
            playlist_missing_action(
                &[t1, t2.clone(), t3.clone()],
                &[mk_wish(t2.id, WishlistStatus::Downloading), mk_wish(t3.id, WishlistStatus::New)],
            ),
            Some(MissingAction::InWishlist(2)),
        );

        let release = ReleaseId(Uuid::from_u128(4));
        let mut track = t2;
        track.release_id = Some(release);
        let mut album = mk_wish(track.id, WishlistStatus::Waiting);
        album.track = None;
        album.release = Some(release);
        let specific = mk_wish(track.id, WishlistStatus::Confirm);
        let duplicate = mk_wish(track.id, WishlistStatus::New);
        assert_eq!(playlist_missing_action(&[track], &[album, specific, duplicate]), Some(MissingAction::Confirm(1)));
    }

    fn artist_test_ctx() -> egui::Context {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        nikgob_md3e::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        nikgob_md3e::icons::install(&ctx);
        Theme::default().install(&ctx);
        nikgob_md3e::set_phone(&ctx, true);
        ctx
    }

    fn sample_lib_track(n: u128, title: &str, has_local: bool) -> nikgob_view::TrackRow {
        nikgob_view::TrackRow {
            id: TrackId(Uuid::from_u128(n)),
            title: title.into(),
            artist: "Kai Angel".into(),
            album: Some("2017".into()),
            release_id: None,
            artists: Default::default(),
            disc_no: 1,
            track_no: n as u32,
            duration: Some(Duration::from_secs(165)),
            quality: None,
            source: Some(nikgob_view::SourceKind::Youtube),
            has_local,
            recording_local: false,
            liked: false,
            cover: None,
            clip: false,
            in_library: true,
            temporary: false,
        }
    }

    fn sample_stream_track(id: &str, title: &str) -> StreamTrackRow {
        StreamTrackRow {
            remote: RemoteId::new(nikgob_view::Service::Youtube, id),
            title: title.into(),
            artist: "Kai Angel".into(),
            artists: Default::default(),
            album: Some("Heavy Metal 2".into()),
            album_id: None,
            duration: Some(Duration::from_secs(150)),
            disc_no: 1,
            track_no: 1,
            cover_url: None,
            kind: nikgob_view::TrackKind::Song,
            playable: true,
            track: None,
            liked: false,
            in_library: false,
            has_local: false,
            temporary: false,
            elsewhere: None,
            also_on: Vec::new(),
        }
    }

    fn find_text(shapes: &[egui::epaint::ClippedShape], needle: &str) -> Option<Pos2> {
        shapes.iter().rev().find_map(|s| match &s.shape {
            egui::Shape::Text(txt) if txt.galley.text() == needle => {
                Some(txt.galley.rect.translate(txt.pos.to_vec2()).center())
            }
            _ => None,
        })
    }

    fn test_frame() -> PageFrame {
        PageFrame {
            rect: Rect::from_min_size(Pos2::ZERO, vec2(390.0, 1200.0)),
            top: 0.0,
            bottom_pad: 80.0,
            reset: false,
        }
    }

    fn page_step(
        ctx: &egui::Context,
        time: &mut f64,
        events: Vec<egui::Event>,
        mut draw: impl FnMut(&mut Ui, &mut Vec<Command>),
    ) -> (Vec<egui::epaint::ClippedShape>, Vec<Command>) {
        *time += 0.05;
        let mut cmds = Vec::new();
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(test_frame().rect), time: Some(*time), events, ..Default::default() },
            |root| {
                egui::CentralPanel::default().frame(egui::Frame::NONE).show(root, |ui| {
                    draw(ui, &mut cmds);
                });
            },
        );
        out.textures_delta.clear();
        (out.shapes, cmds)
    }

    fn tap_page(
        ctx: &egui::Context,
        time: &mut f64,
        pos: Pos2,
        mut draw: impl FnMut(&mut Ui, &mut Vec<Command>),
    ) -> Vec<Command> {
        let mut cmds = Vec::new();
        for ev in [
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            },
        ] {
            cmds.extend(page_step(ctx, time, vec![ev], &mut draw).1);
        }
        cmds
    }

    fn loading_artist(artist_id: ArtistId, popular_tracks: Vec<SearchTrack>) -> ViewState {
        let mut state = ViewState::default();
        state.prefs.language = nikgob_view::LangPref::En;
        state.artist = Some(nikgob_view::ArtistDetail {
            card: nikgob_view::ArtistCard {
                id: artist_id,
                name: "Kai Angel".into(),
                image: None,
                liked: false,
                track_count: 0,
                latin: None,
                character: false,
            },
            top_tracks: Vec::new(),
            popular_tracks,
            albums: Vec::new(),
            singles_eps: Vec::new(),
            liked: false,
            discography: nikgob_view::DiscographyView { loading: true, error: None, albums: Vec::new() },
        });
        state
    }

    #[test]
    fn artist_page_renders_unified_popular_tracks_and_discography_states() {
        let ctx = artist_test_ctx();
        let frame = test_frame();
        let artist_id = ArtistId(Uuid::from_u128(42));
        let lib_track = sample_lib_track(1, "Local Hit", false);
        let stream_track = sample_stream_track("yt-hit", "Stream Hit");
        let mut state = loading_artist(artist_id, vec![
            SearchTrack::Library(lib_track.clone()),
            SearchTrack::Stream(stream_track.clone()),
        ]);
        let loc = state.prefs.resolved_locale();
        let det = i18n::detail_in(loc);
        let labels = i18n::common_in(loc);
        let mut time = 0.0;
        let render = |state: &ViewState, time: &mut f64| {
            page_step(&ctx, time, Vec::new(), |ui, cmds| {
                artist(ui, frame, artist_id, state, cmds);
            })
        };

        let (shapes, _) = render(&state, &mut time);
        assert!(find_text(&shapes, det.popular_tracks).is_some());
        let below = find_text(&shapes, det.not_in_library).unwrap();
        assert!(find_text(&shapes, det.discography_loading).unwrap().y > below.y);
        assert!(find_text(&shapes, "Kai Angel • In library • 2:45").is_some());
        assert!(find_text(&shapes, "Kai Angel • Stream • 2:30").is_some());
        let stream_pos = find_text(&shapes, "Stream Hit").expect("stream popular row");
        let cmds = tap_page(&ctx, &mut time, stream_pos, |ui, out| {
            artist(ui, frame, artist_id, &state, out);
        });
        assert_eq!(
            cmds,
            vec![Command::PlaySearch {
                tracks: vec![SearchPick::Library(lib_track.id), SearchPick::Stream(stream_track.remote.clone())],
                start: 1,
                context: QueueOrigin::Artist("Kai Angel".into()),
            }]
        );

        for (label, shuffle) in [(labels.play, false), (labels.shuffle, true)] {
            let pos = find_text(&shapes, label).expect("artist action");
            let cmds = tap_page(&ctx, &mut time, pos, |ui, out| {
                artist(ui, frame, artist_id, &state, out);
            });
            assert_eq!(cmds, vec![Command::PlayArtist { id: artist_id, shuffle }]);
        }

        let SearchTrack::Stream(row) = &mut state.artist.as_mut().unwrap().popular_tracks[1] else { unreachable!() };
        row.in_library = true;
        row.has_local = true;
        row.temporary = true;
        let disco = &mut state.artist.as_mut().unwrap().discography;
        disco.loading = false;
        disco.error = Some("  network timeout  ".into());
        let (shapes, _) = render(&state, &mut time);
        assert!(find_text(&shapes, "Kai Angel • In library • 2:30").is_some());
        let header = find_text(&shapes, det.discography_error).expect("localized header");
        let detail = find_text(&shapes, "network timeout").expect("trimmed error");
        let retry_pos = find_text(&shapes, det.discography_retry).expect("retry button");
        assert!(header.y < detail.y && detail.y < retry_pos.y);
        let cmds = tap_page(&ctx, &mut time, retry_pos, |ui, out| {
            artist(ui, frame, artist_id, &state, out);
        });
        assert_eq!(cmds, vec![Command::LoadDiscography(artist_id)]);
    }

    #[test]
    fn empty_artist_loads_popular_tracks_once_before_discography() {
        let ctx = artist_test_ctx();
        let id = ArtistId(Uuid::from_u128(43));
        let mut state = loading_artist(id, Vec::new());
        state.prefs.language = nikgob_view::LangPref::Ru;
        let det = i18n::detail_in(state.prefs.resolved_locale());
        let (shapes, cmds) = page_step(&ctx, &mut 0.0, Vec::new(), |ui, out| {
            artist(ui, test_frame(), id, &state, out);
        });
        assert!(cmds.is_empty());
        let popular = find_text(&shapes, det.popular_tracks).expect("popular tracks header");
        let loading = find_text(&shapes, det.discography_loading).expect("loading indicator");
        assert!(popular.y < loading.y);
        assert!(find_text(&shapes, det.not_in_library).is_none());
        assert_eq!(shapes.iter().filter(|s| {
            matches!(&s.shape, egui::Shape::Text(txt) if txt.galley.text() == det.discography_loading)
        }).count(), 1);
    }

    #[test]
    fn stream_artist_page_renders_popular_tracks_and_plays_without_releases() {
        let ctx = artist_test_ctx();
        let frame = test_frame();
        let artist_remote = RemoteId::new(nikgob_view::Service::Youtube, "UC-kai");
        let target = StreamPage::Artist(artist_remote);
        let t1 = sample_stream_track("yt-1", "Track One");
        let t2 = sample_stream_track("yt-2", "Track Two");
        let mut view = nikgob_view::StreamPageView::loading(target.clone());
        view.loading = false;
        view.title = "Kai Angel".into();
        view.tracks = vec![t1.clone(), t2.clone()];
        let mut state = ViewState::default();
        state.stream_page = Some(view);

        let loc = state.prefs.resolved_locale();
        let mut time = 0.0;
        let (shapes, _) = page_step(&ctx, &mut time, Vec::new(), |ui, cmds| {
            stream(ui, frame, &target, &state, cmds);
        });
        assert!(find_text(&shapes, i18n::detail_in(loc).popular_tracks).is_some());
        let play_pos = find_text(&shapes, i18n::common_in(loc).play).expect("play pill");
        let cmds = tap_page(&ctx, &mut time, play_pos, |ui, cmds| {
            stream(ui, frame, &target, &state, cmds);
        });
        assert_eq!(
            cmds,
            vec![Command::PlayStreamTracks {
                tracks: vec![t1.remote.clone(), t2.remote.clone()],
                start: 0,
                context: QueueOrigin::Artist("Kai Angel".into()),
            }]
        );
    }

    #[test]
    fn stream_artist_prefers_tracks_for_play_and_shuffle_then_falls_back_to_newest_album() {
        let ctx = artist_test_ctx();
        let remote = |id: &str| RemoteId::new(nikgob_view::Service::Youtube, id);
        let target = StreamPage::Artist(remote("artist"));
        let mut view = nikgob_view::StreamPageView::loading(target.clone());
        view.loading = false;
        view.title = "Kai Angel".into();
        view.tracks = (1..=8)
            .map(|n| sample_stream_track(&format!("yt-{n}"), &format!("Song {n}")))
            .collect();
        let original: Vec<_> = view.tracks.iter().map(|t| t.remote.clone()).collect();
        view.albums = ["newest", "older"].map(|id| StreamAlbumCard {
            remote: remote(id),
            title: id.into(),
            artist: view.title.clone(),
            artists: Default::default(),
            year: None,
            release_type: ReleaseType::Album,
            cover_url: None,
            total_tracks: None,
            release: None,
            have: Default::default(),
        }).into();
        let mut state = ViewState::default();
        state.stream_page = Some(view);
        let labels = i18n::common_in(state.prefs.resolved_locale());
        let mut time = 0.0;
        for with_tracks in [true, false] {
            if !with_tracks {
                state.stream_page.as_mut().unwrap().tracks.clear();
            }
            let draw = |ui: &mut Ui, cmds: &mut Vec<Command>| {
                stream(ui, test_frame(), &target, &state, cmds);
            };
            let (shapes, _) = page_step(&ctx, &mut time, Vec::new(), draw);
            for (label, shuffle) in [(labels.play, false), (labels.shuffle, true)] {
                let pos = find_text(&shapes, label).expect("stream artist action");
                let cmds = tap_page(&ctx, &mut time, pos, draw);
                let expected = if with_tracks {
                    let mut tracks = original.clone();
                    if shuffle {
                        nikgob_core::fisher_yates_shuffle(&mut tracks, time.to_bits() ^ 0x9e37_79b9_7f4a_7c15);
                        assert_ne!(tracks, original);
                    }
                    Command::PlayStreamTracks { tracks, start: 0, context: QueueOrigin::Artist("Kai Angel".into()) }
                } else {
                    Command::PlayStreamAlbum { id: remote("newest"), start: None, shuffle }
                };
                assert_eq!(cmds, vec![expected]);
            }
        }
    }

    #[test]
    fn stream_track_menu_dispatches_radio_share_library_and_playlist_actions() {
        let mut state = ViewState::default();
        state.prefs.language = nikgob_view::LangPref::En;
        let list = PlaylistId(Uuid::from_u128(17));
        let card = |id, name: &str, pinned| nikgob_view::PlaylistCard {
            id,
            name: name.into(),
            cover: None,
            covers: Vec::new(),
            track_count: 0,
            pinned,
            cover_mode: Default::default(),
            service: None,
        };
        state.library.playlists = vec![
            card(LIKED_PLAYLIST, "Duplicate", false),
            card(PlaylistId(Uuid::from_u128(18)), "Pinned", true),
            card(list, "Road trip", false),
        ];
        let loc = state.prefs.resolved_locale();
        let m = i18n::menus_in(loc);
        let liked = i18n::pages_in(loc).liked_short;
        let mut song = sample_stream_track("yt-menu", "Menu track");
        let remote = song.remote.clone();
        let pick = |song: &StreamTrackRow, label: &str, playlist: Option<&str>| {
            let ctx = artist_test_ctx();
            let mut time = 0.0;
            let row = Rect::from_min_size(pos2(0.0, 100.0), vec2(test_frame().rect.width(), rows::ROW_H));
            let draw = |ui: &mut Ui, out: &mut Vec<Command>| {
                stream_track_row(
                    ui, row, Id::new("menu-test"), song, false, 0, None, &state,
                    || Command::TogglePlay, out, &mut PageOut::default(),
                );
            };
            let settle = |time: &mut f64| {
                // Advance the sheet spring, then let its hit targets catch up.
                *time += 1.0;
                let _ = page_step(&ctx, time, Vec::new(), draw);
                page_step(&ctx, time, Vec::new(), draw).0
            };
            let _ = page_step(&ctx, &mut time, Vec::new(), draw);
            let more = pos2(row.right() - 28.0, row.center().y);
            assert!(tap_page(&ctx, &mut time, more, draw).is_empty());
            let menu = settle(&mut time);
            let at = find_text(&menu, label).unwrap_or_else(|| panic!("missing action {label}"));
            let cmds = tap_page(&ctx, &mut time, at, draw);
            let Some(name) = playlist else { return cmds };
            assert!(cmds.is_empty());
            // The picker opens on the pass after the first menu closes.
            let _ = page_step(&ctx, &mut time, Vec::new(), draw);
            let picker = settle(&mut time);
            for hidden in ["Pinned", "Duplicate", m.to_playlist] {
                assert!(find_text(&picker, hidden).is_none());
            }
            assert!(find_text(&picker, liked).is_some());
            let at = find_text(&picker, name).expect("playlist choice");
            tap_page(&ctx, &mut time, at, draw)
        };
        assert_eq!(
            pick(&song, m.radio_by_track, None),
            vec![Command::StartRadio { seed: RadioSeed::Stream(remote.clone()) }]
        );
        assert_eq!(
            pick(&song, m.share, None),
            vec![Command::Share(nikgob_view::ShareTarget::StreamTrack(remote.clone()))]
        );
        assert_eq!(
            pick(&song, m.to_library, None),
            vec![Command::StreamInLibrary { track: remote.clone(), on: true }]
        );
        assert_eq!(
            pick(&song, m.to_playlist, Some("Road trip")),
            vec![Command::AddStreamToPlaylist(list, vec![remote.clone()])]
        );
        assert_eq!(
            pick(&song, m.to_playlist, Some(liked)),
            vec![Command::LikeStream { track: remote, on: true }]
        );
        let track = TrackId(Uuid::from_u128(19));
        song.track = Some(track);
        song.in_library = true;
        assert_eq!(
            pick(&song, m.out_of_library, None),
            vec![Command::TrackInLibrary { track, on: false }]
        );
        assert_eq!(
            pick(&song, m.radio_by_track, None),
            vec![Command::StartRadio { seed: RadioSeed::Track(track) }]
        );
    }

    #[test]
    fn scrolled_top_bar_blocks_taps_and_swipes_on_rows_underneath() {
        use std::cell::Cell;

        let ctx = artist_test_ctx();
        let frame = test_frame();
        let mut time = 0.0;
        let tapped = Cell::new(false);
        let swiped = Cell::new(false);
        let back = Cell::new(false);
        let draw = |ui: &mut Ui, _: &mut Vec<Command>| {
            nikgob_md3e::update_drag_axis(ui.ctx(), 6.0);
            nikgob_md3e::clear_occluded_rects(ui.ctx());
            let po = page(ui, frame, "top-bar-block-test", "Scrolled Title", 0.0, |ui| {
                for i in 0..24 {
                    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), rows::ROW_H), Sense::hover());
                    let g = crate::gesture::row(ui, r, Id::new(("top-bar-row", i)), true, false);
                    if g.tap {
                        tapped.set(true);
                    }
                    if g.swiped {
                        swiped.set(true);
                    }
                }
            });
            if po.back {
                back.set(true);
            }
        };

        // Warm up, then scroll down past SOLID_AFTER + 48 so top_bar is solid (k == 1).
        let _ = page_step(&ctx, &mut time, Vec::new(), draw);
        let _ = page_step(&ctx, &mut time, Vec::new(), draw);
        let drag_start = pos2(200.0, 600.0);
        let _ = page_step(
            &ctx,
            &mut time,
            vec![
                egui::Event::PointerMoved(drag_start),
                egui::Event::PointerButton { pos: drag_start, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE },
            ],
            draw,
        );
        let _ = page_step(&ctx, &mut time, vec![egui::Event::PointerMoved(pos2(200.0, 580.0))], draw);
        let _ = page_step(&ctx, &mut time, vec![egui::Event::PointerMoved(pos2(200.0, 300.0))], draw);
        let _ = page_step(
            &ctx,
            &mut time,
            vec![
                egui::Event::PointerButton { pos: pos2(200.0, 300.0), button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE },
                egui::Event::PointerGone,
            ],
            draw,
        );
        for _ in 0..20 {
            let _ = page_step(&ctx, &mut time, Vec::new(), draw);
        }
        tapped.set(false);
        swiped.set(false);
        back.set(false);

        // Tap inside the opaque top bar (away from ←): must NOT tap underlying row.
        let bar_mid = pos2(200.0, frame.top + parts::BAR_H * 0.5);
        let _ = tap_page(&ctx, &mut time, bar_mid, draw);
        assert!(!tapped.get(), "tap on opaque top bar must not click row underneath");

        // Swipe right starting inside the opaque top bar: must NOT swipe underlying row.
        let _ = page_step(
            &ctx,
            &mut time,
            vec![
                egui::Event::PointerMoved(bar_mid),
                egui::Event::PointerButton { pos: bar_mid, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE },
            ],
            draw,
        );
        let bar_right = pos2(bar_mid.x + 90.0, bar_mid.y);
        let _ = page_step(&ctx, &mut time, vec![egui::Event::PointerMoved(bar_right)], draw);
        let _ = page_step(
            &ctx,
            &mut time,
            vec![
                egui::Event::PointerButton { pos: bar_right, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE },
                egui::Event::PointerGone,
            ],
            draw,
        );
        assert!(!swiped.get(), "swipe on opaque top bar must not swipe row underneath");

        // Tapping ← inside the opaque top bar still navigates back.
        let back_pos = pos2(frame.rect.left() + 28.0, frame.top + parts::BAR_H * 0.5);
        let _ = tap_page(&ctx, &mut time, back_pos, draw);
        assert!(back.get(), "back button on opaque top bar must remain clickable");
    }

    #[test]
    fn stream_only_mix_shuffle_plays_shuffled_stream_tracks() {
        let ctx = artist_test_ctx();
        let frame = test_frame();
        let key = MixKey::Daily(0);
        let new_tracks: Vec<StreamTrackRow> = (1..=6)
            .map(|n| sample_stream_track(&format!("mix-{n}"), &format!("Mix Song {n}")))
            .collect();
        let original: Vec<RemoteId> = new_tracks.iter().map(|t| t.remote.clone()).collect();
        let lane = nikgob_view::LaneCard {
            key,
            title: "Stream Mix".into(),
            mix_title: None,
            short_titles: Vec::new(),
            artists: Vec::new(),
            new_artists: Vec::new(),
            covers: Vec::new(),
            new_cover: None,
            tracks: Vec::new(),
            new_tracks,
            blend_base: None,
            queue: None,
            why: None,
        };
        let expected_origin = lane.origin();
        let mut state = ViewState::default();
        state.prefs.mixes_with_new = true;
        state.prefs.mixes_downloaded_only = false;
        state.home.lanes.push(lane);

        let labels = i18n::common_in(state.prefs.resolved_locale());
        let mut time = 0.0;
        let draw = |ui: &mut Ui, cmds: &mut Vec<Command>| {
            mix(ui, frame, key, None, &state, cmds);
        };
        let (shapes, _) = page_step(&ctx, &mut time, Vec::new(), draw);
        let shuffle_pos = find_text(&shapes, labels.shuffle).expect("mix shuffle button");
        let cmds = tap_page(&ctx, &mut time, shuffle_pos, draw);
        let mut expected = original.clone();
        nikgob_core::fisher_yates_shuffle(&mut expected, time.to_bits() ^ 0x9e37_79b9_7f4a_7c15);
        assert_eq!(
            cmds,
            vec![Command::PlayStreamTracks {
                tracks: expected,
                start: 0,
                context: expected_origin,
            }]
        );
    }
}
