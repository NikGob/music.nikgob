//! «Карта сети» (`Route::Devices`): the owner's devices as cards on a quiet
//! mat — no grid, no glow. This computer is the hub: with one other device
//! the two stand left and right, with more it stands in the middle and the
//! devices in reach stand around it (turned half a step when that fits
//! better); when they do not fit, the cards stack in a column. Devices out
//! of reach leave the ring for small chips at the mat's foot. A card: the
//! kind's shape (its fill: online; turning: music plays there), the name,
//! «Гость»; what plays there on a plate of its own (the card grows for
//! it); the storage as a bar and a number. A few devices take the room
//! there is: wider cards, further apart. A small bar (back and the title on
//! one line) leaves the mat the height of the page.
//!
//! A card can be picked up and moved: let go near its place or onto
//! another card it springs back, elsewhere it stays (for the session, until
//! a device comes or goes). Cards stand still; at rest nothing is drawn
//! again.
//!
//! Between the cards nothing lies at rest. A line grows only while
//! something flows, always from the hub: files on their way — a wave to
//! the device (or from the one device this computer copies from), its
//! speed in a capsule on it; this window's music playing on another device
//! — a calm arc to it. Lines and cards come and go on springs.
//!
//! A card opens the device's passport beside the mat (360 dp): its name
//! and kind, what plays there, «Пульт» · «Играть там» · «Вернуть сюда»,
//! what it stores, the bar, version, address, when it was last seen,
//! «Гость», «Забыть». The unpaired players nearby wait at the mat's foot
//! with «Подключить», «Добавить устройство» at its end. A narrow window
//! stacks the cards and the passport rises as a sheet.
//!
//! The floating player stays alive under the page: it is a page of the
//! stack, not a window over it.

use std::collections::HashMap;
use std::f32::consts::TAU;

use egui::{Align, Layout, Pos2, Rect, Sense, Stroke, Ui, UiBuilder, Vec2, pos2, vec2};
use nikgob_view::{Command, MeshKind, MeshNodeView, MeshScope, MeshTransfer, MeshView, RemoteHow, Route, ViewState, kind_label};

use super::PageState;
use super::add_device::{self, AddTab};
use super::mesh_ui::{self, Act, Look, MeshUi};
use crate::screens::output;
use crate::{
    Icon, Theme, TypeRole,
    components::{BottomSheet, Button, IconButton, Menu, MenuItem, Size, SmallAppBar, Style, SupportingPane, anim, paint, paint::Radii},
    tokens::{Elevation, state},
};

/// The page's title (and its button's name in Settings), in the active locale.
pub fn title() -> &'static str {
    nikgob_core::i18n::mesh().map_title
}

/// A card at rest, and grown for what plays there.
pub(crate) const CARD_W: f32 = 240.0;
pub(crate) const CARD_H: f32 = 168.0;
const CARD_SHORT: f32 = 104.0;
const CARD_PAD: f32 = 14.0;
/// The courtyard's least room between two cards.
const COURT: f32 = 48.0;
/// The widest a card grows in a roomy field.
const CARD_W_MAX: f32 = 340.0;
/// A card dropped this near its place goes back to it.
const SNAP_HOME: f32 = 48.0;
const PANE_W: f32 = 360.0;
const GAP: f32 = 24.0;
/// The foot of the mat: the nearby players and «Добавить устройство».
const FOOT_H: f32 = 64.0;
/// Narrower than this the cards stack.
const NARROW: f32 = 640.0;

/// What the map keeps between frames.
#[derive(Default)]
pub(crate) struct MapState {
    /// The device whose passport is open (`""`: this computer).
    selected: Option<String>,
    /// Each transfer's last bytes seen, when, and its smoothed speed (B/s).
    speeds: HashMap<String, (u64, f64, f64)>,
    /// Cards dropped away from their places: where, as fractions of the
    /// field from its centre (a resize keeps them where they were put).
    dropped: HashMap<String, Vec2>,
    /// The card being dragged, and where the pointer holds it (from its
    /// centre).
    drag: Option<(String, Vec2)>,
    /// How many cards the ring held when they were dropped: a device that
    /// comes or goes sends them all home.
    ring_n: usize,
}

impl MapState {
    /// Opens the passport of device `id` (`""`: this computer).
    pub(crate) fn select(&mut self, id: String) {
        self.selected = Some(id);
    }

    /// True while a device passport is open.
    pub(crate) fn is_open(&self) -> bool {
        self.selected.is_some()
    }

    /// Closes the device passport if open. True when one was open.
    pub(crate) fn close(&mut self) -> bool {
        self.selected.take().is_some()
    }
}

/// What plays (or is paused) on a device card.
struct DevPlaying {
    title: String,
    artists: String,
    progress: Option<f32>,
    paused: bool,
}

/// One device as the map draws it.
struct Dev<'a> {
    /// `""` for this computer.
    id: &'a str,
    name: String,
    kind: MeshKind,
    look: Look,
    node: Option<&'a MeshNodeView>,
    playing: Option<DevPlaying>,
    /// The bar's parts and the number under it.
    bar: Option<(f32, f32)>,
    number: Option<(String, bool)>,
}

fn devices<'a>(state: &'a ViewState, wall: i64) -> Vec<Dev<'a>> {
    let m = &state.mesh;
    let p = &state.player;
    // The player mirrors another device's music while this one is its
    // remote: that card shows it, not this one.
    let here = p.current.as_ref().filter(|_| state.target.is_none() && p.status != nikgob_view::Status::Stopped).map(|t| {
        let progress = p.duration.filter(|d| !d.is_zero()).map(|d| (p.position_now().as_secs_f32() / d.as_secs_f32()).clamp(0.0, 1.0));
        DevPlaying {
            title: t.title.clone(),
            artists: t.artist.clone(),
            progress,
            paused: p.status != nikgob_view::Status::Playing,
        }
    });
    let (this_bar, this_number) = if let Some(t) = m.this.transfer {
        let f = if t.total == 0 { 0.0 } else { (t.done as f64 / t.total as f64).clamp(0.0, 1.0) as f32 };
        (Some((f, 0.0)), Some((mesh_ui::transfer_line(&t), false)))
    } else if let Some(c) = m.this.copy
        && c.goal > 0
        && c.done < c.goal
    {
        let f = (c.done as f64 / c.goal as f64).clamp(0.0, 1.0) as f32;
        let t = MeshTransfer { done: c.done, total: c.goal, paused: false, speed: 0 };
        (Some((f, 0.0)), Some((mesh_ui::transfer_line(&t), false)))
    } else {
        (
            mesh_ui::this_bar_parts(&state.downloads.storage),
            mesh_ui::this_storage_line(&state.downloads.storage).map(|t| (t, false)),
        )
    };
    let mut out = vec![Dev {
        id: "",
        name: mesh_ui::this_name(m).to_owned(),
        kind: m.this.kind,
        look: mesh_ui::this_look(state),
        node: None,
        playing: here,
        bar: this_bar,
        number: this_number,
    }];
    for n in &m.nodes {
        let playing = n.playing.as_ref().filter(|_| n.online).map(|pl| {
            let progress = pl.duration_ms.filter(|d| *d > 0).map(|d| (pl.position_at(wall) as f32 / d as f32).clamp(0.0, 1.0));
            DevPlaying {
                title: pl.title.clone(),
                artists: pl.artists.join(", "),
                progress,
                paused: pl.paused,
            }
        });
        let (bar, number) = mesh_ui::node_bar_and_line(n, &state.downloads.storage);
        out.push(Dev {
            id: &n.id,
            name: n.name.clone(),
            kind: n.kind,
            look: mesh_ui::node_look(n),
            node: Some(n),
            playing,
            bar,
            number,
        });
    }
    out
}

fn wall_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(0))
}

/// How wide the cards are in a field of `size` holding `n`: wider while a
/// few have room (the field is not left empty around small cards), never
/// narrower than [`CARD_W`].
pub(crate) fn card_width(n: usize, size: Vec2) -> f32 {
    let share = match n {
        0..=2 => 0.3,
        3 | 4 => 0.26,
        _ => 0.0,
    };
    (size.x * share).clamp(CARD_W, CARD_W_MAX)
}

/// Where `n` cards `w` wide stand, as offsets of their centres from the
/// courtyard's centre, in a field of `size`: the first is this computer.
/// Two side by side (this computer left); more with this computer in the
/// middle and the others around it, from the top (an even count from
/// half a step past it, so the ring stays level). A few spread over the
/// field as it grows, the courtyard between them.
pub(crate) fn slots(n: usize, size: Vec2, w: f32) -> Vec<Vec2> {
    ring(n, size, w, false)
}

/// [`slots`], the ring around the hub turned half a step when `turned`
/// (three side by side become three on top of one another).
fn ring(n: usize, size: Vec2, w: f32, turned: bool) -> Vec<Vec2> {
    let sx = (size.x * 0.5 - w * 0.5 - 8.0).max(0.0);
    let sy = (size.y * 0.5 - CARD_H * 0.5 - 8.0).max(0.0);
    // At least far enough apart for the courtyard, else a share of the
    // room there is.
    let spread = |room: f32, share: f32, least: f32| room.min((room * share).max(least));
    match n {
        0 => Vec::new(),
        1 => vec![Vec2::ZERO],
        2 => {
            let a = spread(sx, 0.7, w * 0.5 + COURT);
            vec![vec2(-a, 0.0), vec2(a, 0.0)]
        }
        _ => {
            // The hub in the middle, the others on a rounded square around
            // it (a circle would bring the corners in onto the hub).
            let m = (n - 1) as f32;
            let step = TAU / m;
            let level = if (n - 1) % 2 == 0 { step * 0.5 } else { 0.0 };
            let turn = if turned { step * 0.5 } else { 0.0 };
            let start = -TAU / 4.0 + level + turn;
            std::iter::once(Vec2::ZERO)
                .chain((0..n - 1).map(|i| {
                    let t = start + step * i as f32;
                    vec2(sx * rounded(t.cos()), sy * rounded(t.sin()))
                }))
                .collect()
        }
    }
}

/// A point of a circle pushed out toward the square around it.
fn rounded(v: f32) -> f32 {
    v.signum() * v.abs().sqrt()
}

/// How wide the cards are and where they stand for `n` cards in a field of
/// `size`: [`slots`], or its ring turned half a step when only that fits.
/// `None`: they do not fit at all (the page stacks them).
pub(crate) fn layout(n: usize, size: Vec2) -> Option<(f32, Vec<Vec2>)> {
    let w = card_width(n, size);
    [false, true].into_iter().map(|turned| ring(n, size, w, turned)).find(|p| fits(p, size, w)).map(|p| (w, p))
}

/// The field the cards stand in, inside a mat of `mat`.
fn field_of(mat: Rect) -> Rect {
    Rect::from_min_max(mat.min + vec2(16.0, 16.0), pos2(mat.right() - 16.0, mat.bottom() - FOOT_H - 8.0))
}

/// The ring's devices: this computer, the devices in reach, and the one the
/// window drives (out of reach too); the others wait at the foot.
fn on_ring(d: &Dev<'_>, state: &ViewState) -> bool {
    match d.node {
        None => true,
        Some(n) => n.online || state.target.as_ref().is_some_and(|t| t.node_id == n.id),
    }
}

/// The one device this computer copies from while files come here (the
/// ring's holder first, else the first owner's device in reach that sends
/// nothing itself): its line alone carries the wave, so a copy is not drawn
/// from every device at once. `None` while nothing comes.
fn incoming_from(m: &MeshView) -> Option<&str> {
    m.this.transfer?;
    let from = |n: &&MeshNodeView| n.online && n.scope == MeshScope::Owner && n.transfer.is_none();
    m.nodes.iter().filter(from).find(|n| n.holder).or_else(|| m.nodes.iter().find(from)).map(|n| n.id.as_str())
}

/// The cards `w` wide at `slots` keep the courtyard between them and stay
/// in the field.
pub(crate) fn fits(slots: &[Vec2], size: Vec2, w: f32) -> bool {
    let rects: Vec<Rect> = slots.iter().map(|c| Rect::from_center_size(Pos2::ZERO + *c, vec2(w, CARD_H))).collect();
    let field = Rect::from_center_size(Pos2::ZERO, size);
    rects.iter().all(|r| field.contains_rect(*r))
        && rects.iter().enumerate().all(|(i, a)| rects[i + 1..].iter().all(|b| !a.expand(COURT * 0.5).intersects(*b)))
        && w > 0.0
}

/// Keeps an offset `off` of a card `w` wide inside a field of `size`.
fn inside(off: Vec2, size: Vec2, w: f32) -> Vec2 {
    let hx = (size.x * 0.5 - w * 0.5).max(0.0);
    let hy = (size.y * 0.5 - CARD_H * 0.5).max(0.0);
    vec2(off.x.clamp(-hx, hx), off.y.clamp(-hy, hy))
}

/// Where a card dropped at `off` stays: back at `home` when dropped near it
/// or onto another card (`others`, their centres; the courtyard kept),
/// else where it was put, in the field. `None`: home.
pub(crate) fn drop_at(off: Vec2, home: Vec2, others: &[Vec2], size: Vec2, w: f32) -> Option<Vec2> {
    let off = inside(off, size, w);
    let r = Rect::from_center_size(Pos2::ZERO + off, vec2(w, CARD_H));
    let crowded = others.iter().any(|o| r.expand(COURT * 0.5).intersects(Rect::from_center_size(Pos2::ZERO + *o, vec2(w, CARD_H))));
    ((off - home).length() > SNAP_HOME && !crowded).then_some(off)
}

/// Where the segment from `inside` toward `toward` leaves `rect` (the
/// point on its edge), `gap` further out.
pub(crate) fn edge_point(rect: Rect, toward: Pos2, gap: f32) -> Pos2 {
    let c = rect.center();
    let d = toward - c;
    if d.length() < 1e-3 {
        return c;
    }
    let tx = if d.x.abs() > 1e-6 { (rect.width() * 0.5) / d.x.abs() } else { f32::INFINITY };
    let ty = if d.y.abs() > 1e-6 { (rect.height() * 0.5) / d.y.abs() } else { f32::INFINITY };
    let t = tx.min(ty);
    c + d * t + d.normalized() * gap
}

/// The page: under its bar, the mat with the cards (and the passport beside
/// it), or a column of cards on a narrow window.
pub fn show(ui: &mut Ui, state: &ViewState, bottom_inset: f32, pages: &mut PageState, out: &mut Vec<Command>) -> Option<Route> {
    // A small bar (the back arrow and the title on one line): the mat
    // takes the rest of the height.
    let bar = SmallAppBar::new(title()).leading(Icon::ArrowBack, nikgob_core::i18n::common().back_esc).id_salt("mesh-map-bar").show(ui, |_| {});
    if bar.leading_clicked {
        pages.go_back = true;
    }
    let full = ui.max_rect();
    let top = ui.cursor().top();
    let area = Rect::from_min_max(pos2(full.left(), top), pos2(full.right(), (full.bottom() - bottom_inset).max(top + 200.0)));
    ui.allocate_rect(area, Sense::hover());
    let mem = &mut pages.mesh;
    // A device that went away takes its passport with it.
    if let Some(sel) = mem.map.selected.clone()
        && !sel.is_empty()
        && state.mesh.node(&sel).is_none()
    {
        mem.map.selected = None;
    }
    track_speeds(&mut mem.map, &state.mesh, anim::now(ui.ctx()));
    let wall = wall_ms();
    let devs = devices(state, wall);
    // The mat while its cards fit in it beside the passport, else the
    // column.
    let passport = mem.map.selected.is_some();
    let ring_n = devs.iter().filter(|d| on_ring(d, state)).count();
    let wide = map_fits(area.width(), passport) && layout(ring_n, field_of(mat_of(area, if passport { 1.0 } else { 0.0 })).size()).is_some();
    if wide {
        map(ui, area, state, &devs, mem, out);
    } else {
        column(ui, area, state, &devs, mem, out);
    }
    mesh_ui::overlays(ui, state, mem, out);
    None
}

/// The mat of cards has room in `width` beside the passport when one is
/// open (else the column, the passport in a bottom sheet).
fn map_fits(width: f32, passport: bool) -> bool {
    let pane = if passport { PANE_W + GAP } else { 0.0 };
    width - pane >= NARROW
}

/// The mat in `area`, the passport `pane` of the way in beside it.
fn mat_of(area: Rect, pane: f32) -> Rect {
    let w = area.width() - (PANE_W + GAP) * pane;
    Rect::from_min_size(area.min, vec2(w.max(NARROW * 0.5), area.height()))
}

/// Each transfer's speed, smoothed, from how its bytes moved.
fn track_speeds(map: &mut MapState, m: &MeshView, now: f64) {
    map.speeds.retain(|id, _| {
        if id.is_empty() {
            m.this.transfer.is_some()
        } else {
            m.node(id).is_some_and(|n| n.transfer.is_some())
        }
    });
    if let Some(t) = m.this.transfer {
        let e = map.speeds.entry(String::new()).or_insert((t.done, now, t.speed as f64));
        if t.speed > 0 {
            e.2 = t.speed as f64;
            e.0 = t.done;
            e.1 = now;
        } else if t.done != e.0 {
            let dt = (now - e.1).max(0.05);
            let inst = t.done.saturating_sub(e.0) as f64 / dt;
            e.2 = if e.2 == 0.0 { inst } else { e.2 * 0.7 + inst * 0.3 };
            e.0 = t.done;
            e.1 = now;
        } else if now - e.1 > 3.0 {
            e.2 *= 0.5;
            e.1 = now;
        }
    }
    for n in &m.nodes {
        let Some(t) = n.transfer else { continue };
        let e = map.speeds.entry(n.id.clone()).or_insert((t.done, now, 0.0));
        if t.done != e.0 {
            let dt = (now - e.1).max(0.05);
            let inst = t.done.saturating_sub(e.0) as f64 / dt;
            e.2 = if e.2 == 0.0 { inst } else { e.2 * 0.7 + inst * 0.3 };
            e.0 = t.done;
            e.1 = now;
        } else if now - e.1 > 3.0 {
            // Nothing came for a while: the speed falls.
            e.2 *= 0.5;
            e.1 = now;
        }
    }
}

/// «48,2 МиБ/с».
fn speed_text(bytes_per_s: f64) -> String {
    let kbps = (bytes_per_s / 1024.0).round().clamp(1.0, f64::from(u32::MAX)) as u32;
    super::settings::fmt_speed(kbps)
}

/// The wide page: the mat, the passport beside it.
fn map(ui: &mut Ui, area: Rect, state: &ViewState, devs: &[Dev<'_>], mem: &mut MeshUi, out: &mut Vec<Command>) {
    let ctx = ui.ctx().clone();
    let theme = Theme::get(&ctx);
    let (s, motion) = (theme.scheme, theme.motion);
    let open = mem.map.selected.is_some();
    let pane_k = anim::fraction(&ctx, egui::Id::new("mesh-map-pane"), if open { 1.0 } else { 0.0 }, motion.default_spatial).clamp(0.0, 1.05);
    let mat = mat_of(area, pane_k.min(1.0));
    paint::container(ui.painter(), mat, Radii::all(28.0), s.surface_container_lowest, Stroke::NONE);
    let field = field_of(mat);
    let size = field.size();
    // The hub and the devices in reach on the mat; those out of reach wait
    // at its foot.
    let ring: Vec<&Dev<'_>> = devs.iter().filter(|d| on_ring(d, state)).collect();
    let waiting: Vec<&Dev<'_>> = devs.iter().filter(|d| !on_ring(d, state)).collect();
    // While the passport slides in the field may be a little short of the
    // room the page chose the mat for: the plain ring then.
    let (w, home) = layout(ring.len(), size).unwrap_or_else(|| {
        let w = card_width(ring.len(), size);
        (w, slots(ring.len(), size, w))
    });
    // A card dropped elsewhere stays there (as a share of the field) until
    // a device comes or goes.
    if mem.map.ring_n != ring.len() {
        mem.map.dropped.clear();
        mem.map.ring_n = ring.len();
    }
    let place: Vec<Vec2> = ring
        .iter()
        .zip(&home)
        .map(|(d, h)| mem.map.dropped.get(d.id).map_or(*h, |f| inside(vec2(f.x * size.x, f.y * size.y), size, w)))
        .collect();
    let (pointer, down) = ctx.input(|i| (i.pointer.interact_pos(), i.pointer.primary_down()));
    // Let go (wherever the release went): the card is no longer held.
    if !down {
        mem.map.drag = None;
    }
    // Every card moves to its place on a spring (a device that comes or
    // goes, a window that resizes, a card let go); the one held follows the
    // pointer.
    let centres: Vec<Pos2> = ring
        .iter()
        .zip(&place)
        .map(|(d, off)| {
            let id = egui::Id::new(("mesh-map-card-pos", d.id));
            let held = mem.map.drag.as_ref().filter(|(h, _)| h == d.id).map(|(_, grab)| *grab);
            if let (Some(grab), Some(p)) = (held, pointer) {
                let at = p + grab;
                let at = field.center() + inside(at - field.center(), size, w);
                anim::snap_f32(&ctx, id.with("x"), at.x);
                anim::snap_f32(&ctx, id.with("y"), at.y);
                return at;
            }
            let target = field.center() + *off;
            pos2(anim::f32(&ctx, id.with("x"), target.x, motion.default_spatial), anim::f32(&ctx, id.with("y"), target.y, motion.default_spatial))
        })
        .collect();
    let heights: Vec<f32> = ring
        .iter()
        .map(|d| anim::f32(&ctx, egui::Id::new(("mesh-map-card-h", d.id)), if d.playing.is_some() { CARD_H } else { CARD_SHORT }, motion.default_spatial))
        .collect();
    let rects: Vec<Rect> = centres.iter().zip(&heights).map(|(c, h)| Rect::from_center_size(*c, vec2(w, *h))).collect();
    // What flows, under the cards, always from the hub.
    let incoming = incoming_from(&state.mesh);
    if let Some(this) = rects.first().copied() {
        for (i, d) in ring.iter().enumerate().skip(1) {
            let ours = state.target.as_ref().is_some_and(|t| t.node_id == d.id);
            let copy = state.mesh.this.transfer.filter(|_| incoming == Some(d.id));
            links(ui, this, rects[i], d, mem, ours, copy);
        }
    }
    let mut clicked = None;
    for (i, d) in ring.iter().enumerate() {
        let selected = mem.map.selected.as_deref() == Some(d.id);
        let r = card(ui, rects[i], d, selected, i == 0, true);
        if r.clicked() {
            clicked = Some(d.id.to_owned());
        }
        if r.drag_started()
            && let Some(p) = r.interact_pointer_pos()
        {
            mem.map.drag = Some((d.id.to_owned(), rects[i].center() - p));
        }
        if r.dragged() {
            ctx.request_repaint();
        }
        if r.drag_stopped() {
            mem.map.drag = None;
            let off = centres[i] - field.center();
            let others: Vec<Vec2> = place.iter().enumerate().filter(|(j, _)| *j != i).map(|(_, o)| *o).collect();
            match drop_at(off, home[i], &others, size, w) {
                Some(o) => {
                    mem.map.dropped.insert(d.id.to_owned(), vec2(o.x / size.x.max(1.0), o.y / size.y.max(1.0)));
                }
                None => {
                    mem.map.dropped.remove(d.id);
                }
            }
        }
    }
    let foot_rect = Rect::from_min_max(pos2(mat.left() + 16.0, mat.bottom() - FOOT_H), pos2(mat.right() - 16.0, mat.bottom() - 8.0));
    if let Some(id) = foot(ui, foot_rect, state, &waiting, mem, out) {
        clicked = Some(id);
    }
    if let Some(id) = clicked {
        mem.map.selected = if mem.map.selected.as_deref() == Some(id.as_str()) { None } else { Some(id) };
    }
    if pane_k > 0.01 {
        let pane = Rect::from_min_size(pos2(mat.right() + GAP, area.top()), vec2(PANE_W, area.height()));
        let mut pui = ui.new_child(UiBuilder::new().max_rect(pane).id_salt("mesh-map-pane-ui"));
        pui.set_clip_rect(pane.intersect(ui.clip_rect()));
        pui.multiply_opacity(pane_k.min(1.0));
        let sel = mem.map.selected.clone();
        SupportingPane::new().padding(20.0).show(&mut pui, |ui| {
            if let Some(d) = sel.as_deref().and_then(|id| devs.iter().find(|d| d.id == id)) {
                passport(ui, state, d, mem, out);
            }
        });
    }
}

/// A narrow window: the cards one under another, then the nearby players;
/// the passport rises as a sheet.
fn column(ui: &mut Ui, area: Rect, state: &ViewState, devs: &[Dev<'_>], mem: &mut MeshUi, out: &mut Vec<Command>) {
    let ctx = ui.ctx().clone();
    let mut cui = ui.new_child(UiBuilder::new().max_rect(area).layout(Layout::top_down(Align::Center)).id_salt("mesh-map-column"));
    egui::ScrollArea::vertical().id_salt("mesh-map-column-scroll").auto_shrink([false, false]).show(&mut cui, |ui| {
        let w = ui.available_width().min(480.0);
        let mut clicked = None;
        for (i, d) in devs.iter().enumerate() {
            let h = anim::f32(&ctx, egui::Id::new(("mesh-map-card-h", d.id)), if d.playing.is_some() { CARD_H } else { CARD_SHORT }, Theme::get(&ctx).motion.default_spatial);
            let (slot, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
            let selected = mem.map.selected.as_deref() == Some(d.id);
            if card(ui, slot, d, selected, i == 0, false).clicked() {
                clicked = Some(d.id.to_owned());
            }
            ui.add_space(12.0);
        }
        // Every device stands in the column, out of reach too: the foot
        // holds only the players nearby.
        let (foot_rect, _) = ui.allocate_exact_size(vec2(w, FOOT_H), Sense::hover());
        if let Some(id) = foot(ui, foot_rect, state, &[], mem, out) {
            clicked = Some(id);
        }
        if let Some(id) = clicked {
            mem.map.selected = Some(id);
        }
        ui.add_space(16.0);
    });
    let mut open = mem.map.selected.is_some();
    let sel = mem.map.selected.clone();
    let _ = BottomSheet::new("mesh-map-passport-sheet").show(&ctx, &mut open, |ui| {
        if let Some(d) = sel.as_deref().and_then(|id| devs.iter().find(|d| d.id == id)) {
            passport(ui, state, d, mem, out);
        }
    });
    if !open {
        mem.map.selected = None;
    }
}

/// One card at `rect` (`hub`: this computer, the mat's anchor, a step
/// above the others). Its response: a click opens the passport. Its
/// actions live in the passport, so the card holds no buttons.
fn card(ui: &mut Ui, rect: Rect, d: &Dev<'_>, selected: bool, hub: bool, movable: bool) -> egui::Response {
    let ctx = ui.ctx().clone();
    let theme = Theme::get(&ctx);
    let (s, motion) = (theme.scheme, theme.motion);
    let id = egui::Id::new(("mesh-map-card", d.id));
    // The card where the music plays is the tonal one, a little larger
    // and rounder; the hub stands a tone above the others; out of reach a
    // card sinks into the mat.
    let (fill, radius, scale, lift) = if d.look.playing {
        (s.secondary_container, 28.0, 1.02, true)
    } else if hub {
        (s.surface_container_high, 28.0, 1.0, true)
    } else if d.look.online {
        (s.surface_container_low, 24.0, 1.0, true)
    } else {
        (s.surface_container, 24.0, 1.0, false)
    };
    let fill = anim::color(&ctx, id.with("fill"), fill, motion.default_effects);
    let radius = anim::f32(&ctx, id.with("r"), radius, motion.fast_spatial);
    // Held: lifted a little off the mat.
    let scale = if movable && ctx.dragged_id() == Some(id) { scale + 0.03 } else { scale };
    let scale = anim::f32(&ctx, id.with("scale"), scale, motion.fast_spatial);
    let rect = Rect::from_center_size(rect.center(), rect.size() * scale);
    let response = ui.interact(rect, id, if movable { Sense::click_and_drag() } else { Sense::click() });
    let radii = Radii::all(radius).clamped(rect);
    if lift {
        paint::shadow(ui.painter(), rect, radii, Elevation::Level1);
    }
    paint::container(ui.painter(), rect, radii, fill, Stroke::NONE);
    let layer = anim::fraction(
        &ctx,
        id.with("layer"),
        if response.is_pointer_button_down_on() { state::PRESSED } else if !crate::suppress_hover(&ctx) && response.hovered() { state::HOVER } else { 0.0 },
        motion.fast_effects,
    );
    paint::state_layer(ui.painter(), rect, radii, s.on_surface, layer);
    let sel = anim::fraction(&ctx, id.with("sel"), if selected { 1.0 } else { 0.0 }, motion.fast_effects);
    if sel > 0.01 {
        ui.painter().rect_stroke(rect, radius, Stroke::new(2.0, s.primary.gamma_multiply(sel)), egui::StrokeKind::Inside);
    }
    let inner = rect.shrink(CARD_PAD);
    let mut clip_ui = ui.new_child(UiBuilder::new().max_rect(rect).id_salt(("mesh-map-card-ui", d.id)));
    clip_ui.set_clip_rect(rect.intersect(ui.clip_rect()));
    // Top: the shape, the name, «Гость».
    let top = Rect::from_min_size(inner.min, vec2(inner.width(), 36.0));
    let avatar = if hub { 40.0 } else { 36.0 };
    mesh_ui::paint_avatar(&clip_ui, pos2(top.left() + avatar * 0.5, top.center().y), avatar, &format!("map-{}", d.id), d.kind, d.look);
    let mut right = clip_ui.new_child(UiBuilder::new().max_rect(top).layout(Layout::right_to_left(Align::Center)).id_salt(("mesh-map-card-top", d.id)));
    right.spacing_mut().item_spacing.x = 4.0;
    let guest = d.node.is_some_and(|n| n.scope == MeshScope::Guest);
    if guest {
        guest_mark(&mut right);
    }
    let name_x = top.left() + 48.0;
    let name_right = if guest { right.min_rect().left() - 8.0 } else { top.right() };
    let name_w = (name_right - name_x).max(8.0);
    let name_color = if d.look.online { s.on_surface } else { s.on_surface_variant };
    let g = mesh_ui::text_line(clip_ui.painter(), &d.name, TypeRole::TitleMedium, name_color, name_w);
    clip_ui.painter().galley(pos2(name_x, top.center().y - g.size().y * 0.5), g, name_color);
    // Middle: what plays (or sits paused), while something does (the card grew for it).
    let grown = ((rect.height() / scale - CARD_SHORT) / (CARD_H - CARD_SHORT)).clamp(0.0, 1.0);
    if let Some(pl) = &d.playing
        && grown > 0.05
    {
        let plate = Rect::from_min_size(pos2(inner.left(), top.bottom() + 10.0), vec2(inner.width(), 56.0));
        let mut p = clip_ui.painter().clone();
        p.set_opacity(grown);
        let plate_fill = if d.look.playing { s.surface_container_high } else { s.surface_container_highest };
        paint::container(&p, plate, Radii::all(14.0), plate_fill, Stroke::NONE);
        let bars = Rect::from_center_size(pos2(plate.left() + 24.0, plate.center().y - 2.0), vec2(24.0, 24.0));
        let mut eq_ui = clip_ui.new_child(UiBuilder::new().max_rect(plate));
        eq_ui.multiply_opacity(grown);
        if pl.paused {
            Icon::Pause.widget(true, s.on_surface_variant, 20.0).paint_at(&eq_ui, Rect::from_center_size(bars.center(), vec2(20.0, 20.0)));
        } else {
            crate::components::Equalizer::new(("mesh-map-eq", d.id), s.primary).size(22.0).playing(d.look.playing).paint_at(&eq_ui, bars);
        }
        let tx = plate.left() + 48.0;
        let tw = plate.right() - 12.0 - tx;
        let t = mesh_ui::text_line(&p, &pl.title, TypeRole::TitleSmall, s.on_surface, tw);
        p.galley(pos2(tx, plate.top() + 8.0), t, s.on_surface);
        let a = mesh_ui::text_line(&p, &pl.artists, TypeRole::BodySmall, s.on_surface_variant, tw);
        p.galley(pos2(tx, plate.top() + 28.0), a, s.on_surface_variant);
        if let Some(f) = pl.progress {
            let (x0, x1, y) = (plate.left() + 12.0, plate.right() - 12.0, plate.bottom() - 4.0);
            let xf = x0 + (x1 - x0) * f;
            let bar_fg = if pl.paused { s.on_surface_variant } else { s.primary };
            p.line_segment([pos2(x0, y), pos2(x1, y)], Stroke::new(2.0, s.secondary_container));
            p.line_segment([pos2(x0, y), pos2(xf.max(x0), y)], Stroke::new(2.0, bar_fg));
        }
        if !pl.paused && d.look.playing {
            ctx.request_repaint_after(std::time::Duration::from_millis(500));
        }
    }
    // Bottom: the storage bar and its number, the whole width (the profile
    // is the passport's).
    let bottom = Rect::from_min_max(pos2(inner.left(), inner.bottom() - 28.0), inner.max);
    if let Some((music, masters)) = d.bar {
        mesh_ui::paint_bar(&clip_ui, Rect::from_min_size(bottom.min, vec2(bottom.width(), 6.0)), music, masters);
    }
    if let Some((text, error)) = &d.number {
        let color = if *error { s.error } else { s.on_surface_variant };
        let g = mesh_ui::text_line(clip_ui.painter(), text, TypeRole::LabelSmall, color, bottom.width());
        clip_ui.painter().galley(pos2(bottom.left(), bottom.bottom() - g.size().y), g, color);
    }
    response
}

/// «Гость» on a guest's card: a small tonal mark.
fn guest_mark(ui: &mut Ui) {
    let s = Theme::get(ui.ctx()).scheme;
    let g = ui.painter().layout_no_wrap(nikgob_core::i18n::mesh().guest.to_owned(), TypeRole::LabelSmall.font_id(), s.on_tertiary_container);
    let (rect, _) = ui.allocate_exact_size(vec2(g.size().x + 12.0, 20.0), Sense::hover());
    ui.painter().rect_filled(rect, 10.0, s.tertiary_container);
    ui.painter().galley(rect.center() - g.size() * 0.5, g, s.on_tertiary_container);
}

/// What flows between this computer (`from`) and device `d` (`to`): the
/// wave of files with their speed (`copy`: this computer's own copy, when
/// it comes from this device — [`incoming_from`]), the arc of this
/// computer's music playing there (`ours`: its remote; music the device
/// plays on its own is only on its card). Each grows from this computer
/// and fades away when it ends.
fn links(ui: &mut Ui, from: Rect, to: Rect, d: &Dev<'_>, mem: &MeshUi, ours: bool, copy: Option<MeshTransfer>) {
    let ctx = ui.ctx().clone();
    let theme = Theme::get(&ctx);
    let (s, motion) = (theme.scheme, theme.motion);
    let Some(n) = d.node else { return };
    let id = egui::Id::new(("mesh-map-link", d.id));
    let a = edge_point(from, to.center(), 8.0);
    let b = edge_point(to, from.center(), 8.0);
    // Files: the device takes them from us (a -> b), or this computer
    // copies from it (b -> a).
    let incoming = n.transfer.is_none() && copy.is_some();
    let active_transfer = n.transfer.or(copy);
    let (src_pt, dst_pt) = if incoming { (b, a) } else { (a, b) };
    let files = anim::fraction(&ctx, id.with("files"), if active_transfer.is_some() { 1.0 } else { 0.0 }, motion.default_spatial).clamp(0.0, 1.0);
    if files > 0.002 {
        let paused = active_transfer.is_some_and(|t| t.paused);
        let running = !paused && active_transfer.is_some() && !theme.reduced_motion;
        let calm = anim::fraction(&ctx, id.with("calm"), if running { 1.0 } else { 0.0 }, motion.default_effects);
        let phase = mesh_ui::spin(&ctx, id.with("phase"), running, 1.0 / 0.8);
        let end = src_pt + (dst_pt - src_pt) * files;
        mesh_ui::wave_between(ui, src_pt, end, 3.0 * calm, 36.0, phase, Stroke::new(4.0, s.primary.gamma_multiply(files)));
        // The capsule on the line: the speed, while bytes come.
        let speed = if incoming {
            active_transfer
                .map(|t| t.speed as f64)
                .filter(|v| *v > 0.0)
                .or_else(|| mem.map.speeds.get("").map(|e| e.2))
                .unwrap_or(0.0)
        } else {
            mem.map.speeds.get(&n.id).map_or(0.0, |e| e.2)
        };
        if files > 0.6 && !paused && speed > 0.0 {
            let alpha = ((files - 0.6) / 0.4).clamp(0.0, 1.0);
            let g = ui.painter().layout_no_wrap(speed_text(speed), TypeRole::LabelSmall.font_id(), s.on_surface);
            let mid = src_pt + (dst_pt - src_pt) * 0.5;
            let cap = Rect::from_center_size(mid, vec2(g.size().x + 24.0, 28.0));
            let mut p = ui.painter().clone();
            p.set_opacity(alpha);
            paint::shadow(&p, cap, Radii::all(14.0), Elevation::Level2);
            paint::container(&p, cap, Radii::all(14.0), s.surface_container_high, Stroke::NONE);
            p.galley(cap.center() - g.size() * 0.5, g, s.on_surface);
        }
    }
    // Music there: a calm arc bowed away from the hub, a dot running along
    // it (about 30 frames a second is smooth for a dot this slow).
    let sound = anim::fraction(&ctx, id.with("sound"), if ours && d.look.playing { 1.0 } else { 0.0 }, motion.slow_effects).clamp(0.0, 1.0);
    if sound > 0.002 {
        let mid = a + (b - a) * 0.5;
        let dir = b - a;
        let normal = vec2(-dir.y, dir.x).normalized();
        let bow = (dir.length() * 0.18).min(64.0);
        let ctrl = mid + normal * bow;
        let pts: Vec<Pos2> = (0..=32).map(|i| bezier(a, ctrl, b, i as f32 / 32.0)).collect();
        ui.painter().add(egui::Shape::line(pts, Stroke::new(2.0, s.tertiary.gamma_multiply(0.7 * sound))));
        if !theme.reduced_motion {
            let t = (anim::now(&ctx) / 2.4).fract() as f32;
            ui.painter().circle_filled(bezier(a, ctrl, b, t), 3.0, s.tertiary.gamma_multiply(sound));
            ctx.request_repaint_after(std::time::Duration::from_millis(33));
        }
    }
}

fn bezier(a: Pos2, c: Pos2, b: Pos2, t: f32) -> Pos2 {
    let u = 1.0 - t;
    pos2(u * u * a.x + 2.0 * u * t * c.x + t * t * b.x, u * u * a.y + 2.0 * u * t * c.y + t * t * b.y)
}

/// How many leading chips of `widths` fit in `available` width (with `gap`
/// between items). When not all fit, reserves room for a trailing `+N` overflow
/// chip of width `more_w` so chips never slide under the right-pinned action.
fn fit_chip_count(widths: &[f32], available: f32, gap: f32, more_w: f32) -> usize {
    if widths.is_empty() {
        return 0;
    }
    let all: f32 = widths.iter().sum::<f32>() + gap * widths.len().saturating_sub(1) as f32;
    if all <= available {
        return widths.len();
    }
    let mut used = 0.0_f32;
    let mut shown = 0usize;
    for &w in widths {
        let next_used = if shown == 0 { w } else { used + gap + w };
        if next_used + gap + more_w <= available {
            used = next_used;
            shown += 1;
        } else {
            break;
        }
    }
    shown
}

/// The mat's foot, on one line: the paired devices out of reach
/// (`waiting`, small chips a click opens the passport of, overflowing into
/// a `+N` menu when tight), the unpaired players nearby, each with
/// «Подключить», and «Добавить устройство» at the end. Returns the device
/// whose chip was clicked.
fn foot(ui: &mut Ui, rect: Rect, state: &ViewState, waiting: &[&Dev<'_>], mem: &mut MeshUi, out: &mut Vec<Command>) -> Option<String> {
    let m = &state.mesh;
    let ctx = ui.ctx().clone();
    let theme = Theme::get(&ctx);
    let (s, motion) = (theme.scheme, theme.motion);
    let can = m.can_pair();
    let gap = 8.0_f32;

    // Draw the right-pinned «Добавить устройство» button first so its exact
    // left edge bounds the chips and nearby pills.
    let mut end = ui.new_child(UiBuilder::new().max_rect(rect).layout(Layout::right_to_left(Align::Center)).id_salt("mesh-map-foot-end"));
    end.spacing_mut().item_spacing.x = gap;
    let add_r = end.add(Button::new(nikgob_core::i18n::mesh().add_device).icon(Icon::Add).style(Style::Tonal).size(Size::S).id_salt("mesh-map-add"));
    if add_r.clicked() {
        if crate::is_phone(ui.ctx()) {
            crate::screens::tv_pair_dialog::request_open_add_device(ui.ctx());
        } else {
            add_device::open(ui.ctx(), m, mem, Some(add_r.rect), AddTab::Connect, out);
        }
    }

    let left_right = (add_r.rect.left() - gap).max(rect.left());
    let left_rect = Rect::from_min_max(rect.min, pos2(left_right, rect.bottom()));
    let mut fui = ui.new_child(UiBuilder::new().max_rect(left_rect).layout(Layout::left_to_right(Align::Center)).id_salt("mesh-map-foot"));
    fui.set_clip_rect(left_rect.intersect(ui.clip_rect()));
    fui.spacing_mut().item_spacing.x = gap;

    let connect_w = 112.0_f32;
    let nearby_items: Vec<_> = m
        .nearby
        .iter()
        .map(|n| {
            let name_g = mesh_ui::text_line(fui.painter(), &n.name, TypeRole::LabelLarge, s.on_surface, 160.0);
            let w = 8.0 + 28.0 + 8.0 + name_g.size().x + 8.0 + connect_w;
            (n, name_g, w)
        })
        .collect();
    let nearby_total: f32 = nearby_items.iter().map(|(_, _, w)| *w).sum::<f32>()
        + gap * nearby_items.len().saturating_sub(1) as f32;

    let waiting_items: Vec<_> = waiting
        .iter()
        .map(|d| {
            let name_g = mesh_ui::text_line(fui.painter(), &d.name, TypeRole::LabelLarge, s.on_surface_variant, 120.0);
            let w = 6.0 + 24.0 + 8.0 + name_g.size().x + 12.0;
            (*d, name_g, w)
        })
        .collect();
    let waiting_widths: Vec<f32> = waiting_items.iter().map(|(_, _, w)| *w).collect();

    // Estimate the `+N` overflow chip width using the worst-case count.
    let more_probe = format!("+{}", waiting.len());
    let more_probe_g = fui.painter().layout_no_wrap(more_probe, TypeRole::LabelLarge.font_id(), s.on_surface_variant);
    let more_w = (more_probe_g.size().x + 24.0).max(44.0);

    let avail = left_rect.width().max(0.0);
    let waiting_budget = if nearby_items.is_empty() {
        avail
    } else {
        (avail - nearby_total - gap).max(more_w.min(avail))
    };
    let shown = fit_chip_count(&waiting_widths, waiting_budget, gap, more_w);

    let mut clicked = None;
    for (d, name_g, w) in waiting_items.into_iter().take(shown) {
        let (chip, r) = fui.allocate_exact_size(vec2(w, 36.0), Sense::click());
        let selected = mem.map.selected.as_deref() == Some(d.id);
        let hover = if !crate::suppress_hover(&ctx) && r.hovered() { crate::tokens::state::HOVER } else { 0.0 };
        let layer = anim::fraction(&ctx, egui::Id::new(("mesh-map-away", d.id)), hover, motion.fast_effects);
        let radii = Radii::all(18.0);
        paint::container(fui.painter(), chip, radii, if selected { s.secondary_container } else { s.surface_container }, Stroke::NONE);
        paint::state_layer(fui.painter(), chip, radii, s.on_surface, layer);
        mesh_ui::paint_avatar(&fui, pos2(chip.left() + 6.0 + 12.0, chip.center().y), 24.0, &format!("map-away-{}", d.id), d.kind, d.look);
        fui.painter().galley(pos2(chip.left() + 38.0, chip.center().y - name_g.size().y * 0.5), name_g, s.on_surface_variant);
        if r.clicked() {
            clicked = Some(d.id.to_owned());
        }
    }

    if shown < waiting.len() && left_rect.right() - fui.cursor().left() >= more_w - 0.5 {
        let hidden = &waiting[shown..];
        let label = format!("+{}", hidden.len());
        let label_g = fui.painter().layout_no_wrap(label, TypeRole::LabelLarge.font_id(), s.on_surface_variant);
        let w = (label_g.size().x + 24.0).max(44.0);
        let (chip, r) = fui.allocate_exact_size(vec2(w, 36.0), Sense::click());
        let selected = hidden.iter().any(|d| mem.map.selected.as_deref() == Some(d.id));
        let hover = if !crate::suppress_hover(&ctx) && r.hovered() { crate::tokens::state::HOVER } else { 0.0 };
        let layer = anim::fraction(&ctx, egui::Id::new("mesh-map-away-more-chip"), hover, motion.fast_effects);
        let radii = Radii::all(18.0);
        paint::container(fui.painter(), chip, radii, if selected { s.secondary_container } else { s.surface_container }, Stroke::NONE);
        paint::state_layer(fui.painter(), chip, radii, s.on_surface, layer);
        fui.painter().galley(chip.center() - label_g.size() * 0.5, label_g, s.on_surface_variant);
        if !Menu::attach_idle(&r, "mesh-map-away-more") {
            let mut menu = Menu::new("mesh-map-away-more");
            for d in hidden {
                menu = menu.item(MenuItem::new(&d.name).selected(mem.map.selected.as_deref() == Some(d.id)));
            }
            if let Some(idx) = menu.attach(&r)
                && let Some(d) = hidden.get(idx)
            {
                clicked = Some(d.id.to_owned());
            }
        }
    }

    for (n, name_g, w) in nearby_items {
        if left_rect.right() - fui.cursor().left() < w - 0.5 {
            break;
        }
        let (pill, _) = fui.allocate_exact_size(vec2(w, 44.0), Sense::hover());
        paint::container(fui.painter(), pill, Radii::all(22.0), s.surface, Stroke::new(1.0, s.outline_variant));
        mesh_ui::paint_avatar(&fui, pos2(pill.left() + 8.0 + 14.0, pill.center().y), 28.0, &format!("map-nearby-{}", n.id), n.kind, Look::default());
        fui.painter().galley(pos2(pill.left() + 44.0, pill.center().y - name_g.size().y * 0.5), name_g, s.on_surface);
        let br = Rect::from_min_max(pos2(pill.right() - connect_w, pill.top()), pill.max);
        let mut b = fui.new_child(UiBuilder::new().max_rect(br).layout(Layout::right_to_left(Align::Center)).id_salt(("mesh-map-connect", &n.id)));
        let r = b.add(Button::new(nikgob_core::i18n::mesh().connect).style(Style::Text).size(Size::S).enabled(can).id_salt(("mesh-map-connect-btn", &n.id)));
        if r.clicked() {
            add_device::open_pair(ui.ctx(), m, mem, Some(r.rect), &n.id, out);
        }
    }
    clicked
}

/// The passport of a device: its name (with «Переименовать»), kind; what
/// plays there and what this window can do with it; what it stores and
/// how full it is; the facts, «Гость» and «Забыть».
fn passport(ui: &mut Ui, state: &ViewState, d: &Dev<'_>, mem: &mut MeshUi, out: &mut Vec<Command>) {
    let m = &state.mesh;
    let s = Theme::get(ui.ctx()).scheme;
    let salt = format!("passport-{}", d.id);
    // Head: the shape, the name, rename, close.
    let (head, _) = ui.allocate_exact_size(vec2(ui.available_width(), 56.0), Sense::hover());
    mesh_ui::paint_avatar(ui, pos2(head.left() + 24.0, head.center().y), 48.0, &salt, d.kind, d.look);
    let mut right = ui.new_child(UiBuilder::new().max_rect(head).layout(Layout::right_to_left(Align::Center)).id_salt(("mesh-passport-head", d.id)));
    right.spacing_mut().item_spacing.x = 4.0;
    if right.add(IconButton::new(Icon::Close).size(Size::S).tooltip(nikgob_core::i18n::common().close).id_salt(("mesh-passport-close", d.id))).clicked() {
        mem.map.selected = None;
    }
    let mut act = None;
    if right.add(IconButton::new(Icon::Edit).size(Size::S).tooltip(nikgob_core::i18n::common().rename).id_salt(("mesh-passport-rename", d.id))).clicked() {
        act = Some(Act::Rename);
    }
    let x = head.left() + 64.0;
    let w = (right.min_rect().left() - 8.0 - x).max(8.0);
    let name = mesh_ui::text_line(ui.painter(), &d.name, TypeRole::TitleLarge, s.on_surface, w);
    let kind = mesh_ui::text_line(ui.painter(), kind_label(d.kind), TypeRole::BodyMedium, s.on_surface_variant, w);
    ui.painter().galley(pos2(x, head.center().y - 24.0), name, s.on_surface);
    ui.painter().galley(pos2(x, head.center().y + 4.0), kind, s.on_surface_variant);
    ui.add_space(16.0);
    // What plays (or is paused) there, and what this window can do with it.
    if let Some(pl) = &d.playing {
        let label = if pl.paused { nikgob_core::i18n::mesh().paused } else { nikgob_core::i18n::mesh().playing };
        fact(ui, label, |ui| {
            ui.vertical(|ui| {
                ui.add(egui::Label::new(TypeRole::BodyLarge.style().rich(&pl.title, s.on_surface)).truncate());
                if !pl.artists.is_empty() {
                    ui.add(egui::Label::new(TypeRole::BodyMedium.style().rich(&pl.artists, s.on_surface_variant)).truncate());
                }
                if let Some(f) = pl.progress {
                    ui.add_space(6.0);
                    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 4.0), Sense::hover());
                    let bar_fg = if pl.paused { s.on_surface_variant } else { s.primary };
                    ui.painter().rect_filled(r, 2.0, s.secondary_container);
                    ui.painter().rect_filled(Rect::from_min_size(r.min, vec2(r.width() * f, r.height())), 2.0, bar_fg);
                }
            });
        });
    }
    listen(ui, state, d, out);
    ui.add_space(16.0);
    // What it stores, and how full it is.
    let stores_node = d.node.or_else(|| (m.paired && !m.this.id.is_empty()).then_some(&m.this));
    if let Some(n) = stores_node {
        fact(ui, nikgob_core::i18n::mesh().stores, |ui| {
            if let Some(a) = mesh_ui::profile_chip(ui, &salt, n, true) {
                act = Some(a);
            }
        });
    }
    if let Some((music, masters)) = d.bar {
        ui.add_space(8.0);
        let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 8.0), Sense::hover());
        mesh_ui::paint_bar(ui, bar, music, masters);
    }
    if let Some((text, error)) = &d.number {
        ui.add_space(6.0);
        ui.label(TypeRole::LabelLarge.style().rich(text, if *error { s.error } else { s.on_surface_variant }));
    }
    if let Some(n) = d.node
        && let Some(st) = n.storage
        && n.profile.stores()
        && st.free >= mesh_ui::LOW_FREE
    {
        ui.label(TypeRole::BodyMedium.style().rich(nikgob_core::i18n::mesh::fmt_free_in(nikgob_core::i18n::locale(), &nikgob_view::free_in(nikgob_core::i18n::locale(), st.free)), s.on_surface_variant));
    }
    ui.add_space(16.0);
    let version = match d.node {
        Some(n) => n.version.clone(),
        None => m.this.version.clone().or_else(|| Some(env!("CARGO_PKG_VERSION").to_owned())),
    };
    if let Some(v) = version {
        fact_text(ui, nikgob_core::i18n::mesh().version, &v);
    }
    let addr = d.node.map_or_else(|| m.this.addr.clone(), |n| n.addr.clone());
    if let Some(a) = addr {
        fact_text(ui, nikgob_core::i18n::mesh().address, &a);
    }
    if let Some(n) = d.node
        && !n.online
        && let Some(at) = n.last_seen_ms
    {
        fact_text(ui, nikgob_core::i18n::mesh().last_seen, &super::settings::ago(wall_ms(), at));
    }
    if let Some(n) = d.node {
        ui.add_space(16.0);
        if let Some(a) = mesh_ui::guest_chip(ui, &salt, n, m.ring_holder, mem) {
            act = Some(a);
        }
        ui.add_space(24.0);
        let forget = Button::new(nikgob_core::i18n::mesh().forget_device).icon(Icon::Delete).style(Style::Outlined).size(Size::S).enabled(m.ring_holder).id_salt(("mesh-passport-forget", d.id));
        if ui.add(forget).clicked() {
            act = Some(Act::Forget);
        }
    }
    if let Some(a) = act {
        mesh_ui::act(ui, m, d.node, a, mem, state, out);
    }
}

/// What a passport offers for the music, first the main one.
#[derive(Clone, Debug, PartialEq)]
enum Listen {
    /// «Пульт»: this window drives that device's music as it is (its
    /// queue kept).
    Remote(Command),
    /// «Играть там»: this window's music moves to that device.
    There(Command),
    /// «Вернуть сюда»: the music, or the remote, back on this device.
    Back(Command),
}

/// «Вернуть сюда» in the Network Map passport: when the driven device is online
/// and has music (either moved there by transfer or playing/paused on its own),
/// bring playback to this device; otherwise detach the remote back here.
fn passport_back(state: &ViewState) -> Option<Command> {
    let t = state.target.as_ref()?;
    let node = state.mesh.node(&t.node_id);
    let can_transfer = node.is_some_and(|n| {
        n.online && (t.how == RemoteHow::Transferred || output::peer_session(n) || state.player.current.is_some())
    });
    Some(if can_transfer {
        Command::OutputTransfer { node_id: None }
    } else {
        Command::OutputDetach
    })
}

/// The passport's buttons for the music, by the popover's rule
/// ([`output::peer_session`]): a device with music of its own, playing or
/// paused, is driven first and written over only on purpose; a free one
/// takes this window's music; the one the window drives brings playback (or,
/// when idle/offline, the remote) back here, and after an attach can take this
/// device's parked queue too. This computer's passport brings it back while
/// another device plays. Nothing for a device out of reach.
fn listen_acts(state: &ViewState, node: Option<&MeshNodeView>) -> Vec<Listen> {
    let back = || passport_back(state).map(Listen::Back);
    let Some(n) = node else { return back().into_iter().collect() };
    let there = || Listen::There(Command::OutputTransfer { node_id: Some(n.id.clone()) });
    let has_parked = state.parked.as_ref().is_some_and(|p| p.current.is_some());
    match state.target.as_ref().filter(|t| t.node_id == n.id) {
        Some(t) => back().into_iter().chain((t.how == RemoteHow::Attached && n.online && has_parked).then(there)).collect(),
        None if !n.online => Vec::new(),
        None if output::peer_session(n) => vec![Listen::Remote(Command::OutputAttach { node_id: n.id.clone() }), there()],
        None => vec![there()],
    }
}

/// The passport's buttons for the music ([`listen_acts`]): the first one
/// filled, the others tonal.
fn listen(ui: &mut Ui, state: &ViewState, d: &Dev<'_>, out: &mut Vec<Command>) {
    let acts = listen_acts(state, d.node);
    if acts.is_empty() {
        return;
    }
    let t = nikgob_core::i18n::mesh();
    ui.add_space(8.0);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
        for (i, a) in acts.into_iter().enumerate() {
            let (kind, label, icon, c) = match a {
                Listen::Remote(c) => ("remote", t.remote, Icon::Tune, c),
                Listen::There(c) => ("there", t.play_there, Icon::SpeakerGroup, c),
                Listen::Back(c) => ("back", t.back_here, Icon::Login, c),
            };
            let style = if i == 0 { Style::Filled } else { Style::Tonal };
            if ui.add(Button::new(label).icon(icon).style(style).size(Size::S).id_salt(("mesh-passport-listen", d.id, kind))).clicked() {
                out.push(c);
            }
        }
    });
}

/// A fact of the passport: its name above, what it is under it.
fn fact(ui: &mut Ui, label: &str, value: impl FnOnce(&mut Ui)) {
    let s = Theme::get(ui.ctx()).scheme;
    ui.label(TypeRole::LabelLarge.style().rich(label, s.on_surface_variant));
    ui.add_space(4.0);
    value(ui);
    ui.add_space(8.0);
}

fn fact_text(ui: &mut Ui, label: &str, value: &str) {
    let s = Theme::get(ui.ctx()).scheme;
    fact(ui, label, |ui| {
        ui.add(egui::Label::new(TypeRole::BodyLarge.style().rich(value, s.on_surface)).truncate());
    });
}

/// The word of a device's profile chip (tests).
#[cfg(test)]
fn profile_word(p: nikgob_view::MeshProfile) -> &'static str {
    p.label()
}

#[cfg(test)]
mod tests {
    use nikgob_view::MeshStorage;

    use super::*;

    /// Two to five cards keep the courtyard between them and stay on the
    /// mat at a usual window size; the first (this computer) stands left
    /// or on top.
    #[test]
    fn the_cards_stand_apart_around_the_courtyard() {
        let field = vec2(1000.0, 620.0);
        for n in 1..=5 {
            let w = card_width(n, field);
            let p = slots(n, field, w);
            assert_eq!(p.len(), n);
            assert!(fits(&p, field, w), "{n} cards: {p:?}");
        }
        assert!(slots(2, field, CARD_W)[0].x < 0.0, "this computer on the left");
        for n in 3..=5 {
            assert_eq!(slots(n, field, CARD_W)[0], Vec2::ZERO, "{n} cards: this computer in the middle");
        }
        let three = slots(3, field, CARD_W);
        assert!(three[1].y.abs() < 1.0 && three[2].y.abs() < 1.0 && three[1].x > 0.0 && three[2].x < 0.0, "two others level with it: {three:?}");
        let four = slots(4, field, CARD_W);
        assert!(four[1].x.abs() < 1.0 && four[1].y < 0.0, "an odd ring starts on top: {four:?}");
        // A field too small for two side by side does not fit them.
        assert!(!fits(&slots(2, vec2(420.0, 300.0), CARD_W), vec2(420.0, 300.0), CARD_W));
    }

    /// Two devices in a roomy field: wider cards, set well apart (the field
    /// is not left empty around two small cards); many keep the card's own
    /// width.
    #[test]
    fn a_few_cards_take_the_room_there_is() {
        let roomy = vec2(1300.0, 700.0);
        assert!(card_width(2, roomy) > CARD_W);
        assert!(card_width(2, roomy) <= CARD_W_MAX);
        assert_eq!(card_width(6, roomy), CARD_W);
        assert_eq!(card_width(2, vec2(600.0, 400.0)), CARD_W, "never narrower");
        let w = card_width(2, roomy);
        let p = slots(2, roomy, w);
        let room = roomy.x * 0.5 - w * 0.5 - 8.0;
        assert!(p[1].x >= room * 0.69, "spread over the field: {p:?}");
        let small = slots(2, vec2(900.0, 500.0), CARD_W);
        assert!(p[1].x > small[1].x, "a larger field, further apart");
    }

    /// A field too narrow for three in a row stacks them over the hub; one
    /// too small either way gives no mat at all (the column).
    #[test]
    fn the_ring_turns_or_gives_way_to_the_column() {
        let tall = vec2(684.0, 700.0);
        assert!(!fits(&slots(3, tall, card_width(3, tall)), tall, card_width(3, tall)));
        let (w, p) = layout(3, tall).expect("turned half a step it fits");
        assert!(fits(&p, tall, w));
        assert!(p[1].x.abs() < 1.0 && p[2].x.abs() < 1.0, "over and under the hub: {p:?}");
        assert!(layout(3, vec2(684.0, 560.0)).is_none());
        assert!(layout(2, vec2(1000.0, 620.0)).is_some());
        assert!(layout(8, vec2(1000.0, 620.0)).is_none(), "too many for the mat: the column");
    }

    /// This computer's own copy is drawn from one device: the ring's holder
    /// first, else the first owner's device in reach that sends nothing.
    #[test]
    fn a_copy_here_comes_from_one_device() {
        let mut m = MeshView::default();
        let owner = |id: &str| MeshNodeView { id: id.into(), online: true, scope: MeshScope::Owner, ..MeshNodeView::default() };
        m.nodes = vec![owner("phone"), owner("pi"), MeshNodeView { online: false, ..owner("off") }];
        assert_eq!(incoming_from(&m), None, "nothing comes");
        m.this.transfer = Some(MeshTransfer { done: 1, total: 2, paused: false, speed: 0 });
        assert_eq!(incoming_from(&m), Some("phone"));
        m.nodes[1].holder = true;
        assert_eq!(incoming_from(&m), Some("pi"), "the holder first");
        m.nodes[1].transfer = Some(MeshTransfer::default());
        assert_eq!(incoming_from(&m), Some("phone"), "a device that takes files itself sends none");
        m.nodes[0].scope = MeshScope::Guest;
        assert_eq!(incoming_from(&m), None, "a guest sends nothing, one out of reach neither");
    }

    /// A card let go near its place, or onto another card, goes back; let
    /// go elsewhere it stays there, inside the field.
    #[test]
    fn a_dropped_card_stays_or_goes_home() {
        let size = vec2(1000.0, 600.0);
        let home = vec2(-240.0, 0.0);
        let others = [vec2(240.0, 0.0)];
        assert_eq!(drop_at(home + vec2(20.0, 10.0), home, &others, size, CARD_W), None, "near its place");
        assert_eq!(drop_at(vec2(200.0, 30.0), home, &others, size, CARD_W), None, "onto the other card");
        assert_eq!(drop_at(vec2(-100.0, -180.0), home, &others, size, CARD_W), Some(vec2(-100.0, -180.0)));
        let far = drop_at(vec2(-900.0, 900.0), home, &others, size, CARD_W).expect("kept");
        assert_eq!(far, vec2(-(500.0 - CARD_W * 0.5), 300.0 - CARD_H * 0.5), "kept inside the field");
    }


    #[test]
    fn a_line_leaves_a_card_at_its_edge() {
        let r = Rect::from_center_size(pos2(0.0, 0.0), vec2(240.0, 168.0));
        let p = edge_point(r, pos2(1000.0, 0.0), 8.0);
        assert!((p.x - 128.0).abs() < 0.01 && p.y.abs() < 0.01, "{p:?}");
        let q = edge_point(r, pos2(0.0, -1000.0), 0.0);
        assert!((q.y + 84.0).abs() < 0.01, "{q:?}");
        assert_eq!(edge_point(r, pos2(0.0, 0.0), 8.0), pos2(0.0, 0.0));
    }

    #[test]
    fn a_transfer_has_a_speed_and_it_falls_when_nothing_comes() {
        let mut map = MapState::default();
        let mut m = MeshView::default();
        m.nodes.push(MeshNodeView { id: "pi".into(), transfer: Some(MeshTransfer { done: 0, total: 100 << 20, paused: false, speed: 0 }), ..MeshNodeView::default() });
        track_speeds(&mut map, &m, 0.0);
        m.nodes[0].transfer = Some(MeshTransfer { done: 10 << 20, total: 100 << 20, paused: false, speed: 0 });
        track_speeds(&mut map, &m, 1.0);
        let v = map.speeds["pi"].2;
        assert!((v - f64::from(10u32 << 20)).abs() < 1.0, "{v}");
        assert_eq!(speed_text(v), "10,0 МиБ/с");
        track_speeds(&mut map, &m, 5.0);
        assert!(map.speeds["pi"].2 < v);
        m.nodes[0].transfer = None;
        track_speeds(&mut map, &m, 6.0);
        assert!(map.speeds.is_empty(), "no transfer, no speed");
    }

    /// The passport by the popover's rule: a device with music of its own,
    /// playing or paused, is driven first («Пульт») and written over only
    /// by «Играть там»; a free one takes the music; the one driven brings
    /// it back (and after an attach takes this queue too); nothing for a
    /// device out of reach.
    #[test]
    fn the_passport_drives_first_and_moves_on_purpose() {
        use nikgob_view::{MeshPlaying, ParkedView, RemoteHow as How, RemoteLink, RemoteTarget, TrackId, ZoneTrack};
        let mut state = ViewState::default();
        let pi = MeshNodeView { id: "pi".into(), online: true, playing: Some(MeshPlaying::default()), ..MeshNodeView::default() };
        let paused = MeshNodeView { id: "tv".into(), online: true, playing: Some(MeshPlaying { paused: true, ..MeshPlaying::default() }), ..MeshNodeView::default() };
        let free = MeshNodeView { id: "box".into(), online: true, ..MeshNodeView::default() };
        let off = MeshNodeView { id: "off".into(), online: false, playing: Some(MeshPlaying::default()), ..MeshNodeView::default() };
        state.mesh.nodes = vec![pi.clone(), paused.clone(), free.clone(), off.clone()];
        let attach = |id: &str| Listen::Remote(Command::OutputAttach { node_id: id.into() });
        let there = |id: &str| Listen::There(Command::OutputTransfer { node_id: Some(id.into()) });
        assert!(listen_acts(&state, None).is_empty(), "this computer plays here already");
        assert_eq!(listen_acts(&state, Some(&pi)), vec![attach("pi"), there("pi")]);
        assert_eq!(listen_acts(&state, Some(&paused)), vec![attach("tv"), there("tv")], "a paused queue is driven, not written over");
        assert_eq!(listen_acts(&state, Some(&free)), vec![there("box")]);
        assert!(listen_acts(&state, Some(&off)).is_empty(), "out of reach");
        state.target = Some(RemoteTarget { node_id: "pi".into(), name: "Pi".into(), kind: MeshKind::Pi, link: RemoteLink::Live, volume: 0.5, muted: false, how: How::Transferred });
        let back = Listen::Back(Command::OutputTransfer { node_id: None });
        assert_eq!(listen_acts(&state, Some(&pi)), vec![back.clone()], "the queue went there already");
        assert_eq!(listen_acts(&state, None), vec![back.clone()]);
        // Driven by an attach to a playing device: «Вернуть сюда» pulls playback
        // back to this device; if this computer has a parked queue, «Играть там»
        // can still move it over.
        state.target.as_mut().unwrap().how = How::Attached;
        assert_eq!(listen_acts(&state, Some(&pi)), vec![back.clone()]);
        assert_eq!(listen_acts(&state, None), vec![back.clone()]);
        state.parked = Some(ParkedView {
            current: Some(ZoneTrack { id: TrackId::new(), title: "Local".into(), artist: "Band".into(), album: None, duration_ms: None, liked: false }.row()),
            position: std::time::Duration::ZERO,
        });
        assert_eq!(listen_acts(&state, Some(&pi)), vec![back.clone(), there("pi")]);
        assert_eq!(listen_acts(&state, None), vec![back]);
        // Attached to an idle or offline device: «Вернуть сюда» detaches back here.
        state.target = Some(RemoteTarget { node_id: "box".into(), name: "Box".into(), kind: MeshKind::Pi, link: RemoteLink::Live, volume: 0.5, muted: false, how: How::Attached });
        assert_eq!(listen_acts(&state, Some(&free)), vec![Listen::Back(Command::OutputDetach), there("box")]);
        state.target = Some(RemoteTarget { node_id: "off".into(), name: "Off".into(), kind: MeshKind::Pi, link: RemoteLink::Lost, volume: 0.5, muted: false, how: How::Attached });
        assert_eq!(listen_acts(&state, Some(&off)), vec![Listen::Back(Command::OutputDetach)]);
        assert_eq!(listen_acts(&state, None), vec![Listen::Back(Command::OutputDetach)]);
    }

    #[test]
    fn the_map_lists_this_computer_first() {
        let mut state = ViewState::default();
        state.mesh.nodes.push(MeshNodeView {
            id: "pi".into(),
            name: "Pi".into(),
            kind: MeshKind::Pi,
            online: true,
            storage: Some(MeshStorage { used: 10 << 30, free: 90 << 30 }),
            playing: Some(nikgob_view::MeshPlaying { title: "Song".into(), artists: vec!["A".into(), "B".into()], ..Default::default() }),
            ..MeshNodeView::default()
        });
        let devs = devices(&state, 0);
        assert_eq!(devs.len(), 2);
        assert_eq!(devs[0].id, "");
        assert_eq!(devs[1].playing.as_ref().map(|p| (p.artists.as_str(), p.paused)), Some(("A, B", false)));
        assert!(devs[1].look.playing);
        assert_eq!(devs[1].bar.map(|b| (b.0 * 10.0).round()), Some(1.0));
        assert_eq!(profile_word(nikgob_view::MeshProfile::Full), "Полная копия");
    }

    #[test]
    fn paused_devices_carry_paused_flag_for_local_and_remote() {
        let mut state = ViewState::default();
        state.player.status = nikgob_view::Status::Paused;
        state.player.current = Some(nikgob_view::ZoneTrack {
            id: nikgob_view::TrackId::new(),
            title: "Local".into(),
            artist: "Band".into(),
            album: None,
            duration_ms: Some(120_000),
            liked: false,
        }.row());
        state.mesh.nodes.push(MeshNodeView {
            id: "pi".into(),
            name: "Pi".into(),
            kind: MeshKind::Pi,
            online: true,
            playing: Some(nikgob_view::MeshPlaying {
                title: "Remote".into(),
                artists: vec!["Singer".into()],
                paused: true,
                ..Default::default()
            }),
            ..MeshNodeView::default()
        });
        let devs = devices(&state, 0);
        let local = devs[0].playing.as_ref().expect("local track shown while paused");
        assert!(local.paused);
        assert!(!devs[0].look.playing);
        let remote = devs[1].playing.as_ref().expect("remote track shown while paused");
        assert!(remote.paused);
        assert!(!devs[1].look.playing);
    }

    /// The cards keep the room left beside an open passport: a window of
    /// 700 dp shows the column then, 1100 dp keeps the mat.
    #[test]
    fn the_passport_takes_its_room_from_the_mat() {
        assert!(map_fits(700.0, false));
        assert!(!map_fits(700.0, true), "320 dp left: two cards would overlap");
        assert!(map_fits(1100.0, true));
        assert!(!map_fits(600.0, false));
    }

    #[test]
    fn foot_chip_fitting_reserves_overflow_chip_and_never_exceeds_budget() {
        let chips = [178.0_f32; 4];
        // All 4 fit when wide enough (4 * 178 + 3 * 8 = 736).
        assert_eq!(fit_chip_count(&chips, 740.0, 8.0, 48.0), 4);
        // With the passport open (~550 px left of the Add button), only 2 chips + `+2` fit.
        let shown = fit_chip_count(&chips, 550.0, 8.0, 48.0);
        assert_eq!(shown, 2);
        let used = 2.0 * 178.0 + 8.0 + 8.0 + 48.0;
        assert!(used <= 550.0);
        // Very tight budget leaves room only for `+N`.
        assert_eq!(fit_chip_count(&chips, 120.0, 8.0, 48.0), 0);
        assert_eq!(fit_chip_count(&[], 500.0, 8.0, 48.0), 0);
    }

    /// The page draws on a wide and on a narrow window and sends nothing by
    /// drawing.
    #[test]
    fn the_page_draws_wide_and_narrow() {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        crate::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        crate::icons::install(&ctx);
        Theme::default().install(&ctx);
        let mut state = ViewState::default();
        state.mesh.running = true;
        state.mesh.ring_holder = true;
        state.mesh.paired = true;
        state.mesh.nodes.push(MeshNodeView {
            id: "pi".into(),
            name: "Pi".into(),
            kind: MeshKind::Pi,
            online: true,
            transfer: Some(MeshTransfer { done: 1, total: 2, paused: false, speed: 0 }),
            ..MeshNodeView::default()
        });
        // Out of reach: a chip at the mat's foot, a card in the column.
        state.mesh.nodes.push(MeshNodeView { id: "old".into(), name: "Old".into(), kind: MeshKind::Tv, online: false, ..MeshNodeView::default() });
        let mut pages = PageState::default();
        pages.mesh.map.select("pi".into());
        let mut out = Vec::new();
        for (i, w) in [1400.0_f32, 1400.0, 500.0, 500.0].into_iter().enumerate() {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(w, 900.0))),
                time: Some(i as f64 * 0.1),
                ..Default::default()
            };
            let mut done = ctx.run_ui(input, |ui| {
                let _ = show(ui, &state, 80.0, &mut pages, &mut out);
            });
            done.textures_delta.clear();
        }
        assert!(out.is_empty(), "{out:?}");
    }

    #[test]
    fn network_map_has_no_standalone_tv_button_and_add_device_opens_unified_modal() {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        crate::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        crate::icons::install(&ctx);
        Theme::default().install(&ctx);

        let mut state = ViewState::default();
        state.mesh.enabled = true;
        state.mesh.running = true;
        state.mesh.ring_holder = true;
        state.mesh.paired = true;
        state.mesh.nodes.push(MeshNodeView {
            id: "pi".into(),
            name: "Pi".into(),
            kind: MeshKind::Pi,
            online: true,
            ..MeshNodeView::default()
        });
        let mut pages = PageState::default();
        let mut out = Vec::new();
        let mut t = 0.0;
        let mut run = |events: Vec<egui::Event>, pages: &mut PageState, out: &mut Vec<Command>| {
            t += 0.25;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1400.0, 900.0))),
                time: Some(t),
                events,
                ..Default::default()
            };
            let mut done = ctx.run_ui(input, |ui| {
                let _ = show(ui, &state, 80.0, pages, out);
            });
            done.textures_delta.clear();
            done.shapes
        };

        let shapes = run(vec![], &mut pages, &mut out);
        let mut add_pos = None;
        for s in &shapes {
            if let egui::Shape::Text(txt) = &s.shape {
                assert_ne!(
                    txt.galley.text(),
                    nikgob_core::i18n::mesh().connect_tv,
                    "Network Map must not render a standalone Connect TV button"
                );
                if txt.galley.text() == nikgob_core::i18n::mesh().add_device {
                    add_pos = Some(txt.galley.rect.translate(txt.pos.to_vec2()).center());
                }
            }
        }
        let pos = add_pos.expect("Add device button in Network Map footer");
        let click = |p: Pos2, pressed: bool| egui::Event::PointerButton {
            pos: p,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        run(vec![egui::Event::PointerMoved(pos)], &mut pages, &mut out);
        run(vec![click(pos, true)], &mut pages, &mut out);
        run(vec![click(pos, false)], &mut pages, &mut out);
        assert!(add_device::is_open(&pages.mesh.add));

        // Let modal settle and verify TV tab is available inside it.
        let mut has_tv_tab = false;
        for _ in 0..8 {
            let shapes = run(vec![], &mut pages, &mut out);
            if shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(txt) if txt.galley.text() == nikgob_core::i18n::mesh().kind_tv)) {
                has_tv_tab = true;
            }
        }
        assert!(has_tv_tab, "unified Add device modal from Network Map must expose the TV tab");
    }
}
