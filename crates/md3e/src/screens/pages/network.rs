//! Mesh (`Route::Devices`): the owner's devices as cards on a quiet
//! mat — no grid, no glow. This computer is the hub: with one other device
//! the two stand left and right, with more it stands in the middle and the
//! devices in reach stand around it (turned half a step when that fits
//! better); when they do not fit, the cards stack in a column. Devices out
//! of reach leave the ring for small chips at the mat's foot. A card: the
//! kind's shape (its fill: online; turning: music plays there), the name,
//! «Гость»; what plays there on a plate of its own (the card grows for
//! it); the storage as a bar and a number. A few devices take the room
//! there is: wider cards, further apart. The unpaired computer shows its
//! code beside it. Mesh settings open from the gear above the mat.
//!
//! A card snaps home when released nearby. Elsewhere it settles in the
//! closest free space. A device joining or leaving resets the layout.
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
//! «Гость», «Забыть». Guest TVs and the unpaired players nearby wait at
//! the mat's foot with «Добавить устройство» at its end. A narrow window
//! stacks the cards and the passport rises as a sheet.
//!
//! The floating player stays alive under the page: it is a page of the
//! stack, not a window over it.

use std::collections::HashMap;
use std::f32::consts::TAU;

use egui::{Align, Layout, Pos2, Rect, Sense, Stroke, Ui, UiBuilder, Vec2, pos2, vec2};
use nikgob_core::i18n;
use nikgob_core::i18n::mesh::{fmt_peer_version, fmt_version_tag};
use nikgob_view::{
    ApiActor, ApiTokenView, Command, MeshKind, MeshNearbyView, MeshNodeView, MeshPeerUpdateStatus, MeshScope,
    MeshTransfer, MeshView, RemoteHow, Route, ViewState,
};

use super::PageState;
use super::add_device::{self, AddTab};
use super::mesh_ui::{self, Act, Look, MeshUi};
use crate::screens::output;
use crate::{
    Icon, Theme, TypeRole,
    components::{
        BottomSheet, Button, IconButton, Size, Style, SupportingPane, anim, paint, paint::Radii,
    },
    tokens::{Elevation, state},
};

/// The page's title (and its button's name in Settings), in the active locale.
pub fn title() -> &'static str {
    nikgob_core::i18n::nav().mesh
}

/// A card at rest, and grown for what plays there.
pub(crate) const CARD_W: f32 = 240.0;
pub(crate) const CARD_H: f32 = 168.0;
const CARD_SHORT: f32 = 104.0;
const CARD_PAD: f32 = 14.0;
const CARD_GAP: f32 = 16.0;
/// The widest a card grows in a roomy field.
const CARD_W_MAX: f32 = 340.0;
/// A card dropped this near its place goes back to it.
const SNAP_HOME: f32 = 48.0;
const PANE_W: f32 = 360.0;
const PASSPORT_HEAD: f32 = 48.0;
const GAP: f32 = 24.0;
/// The foot of the mat holds the chips and the pinned Add device action.
const FOOT_H: f32 = 64.0;
const CHIP_GAP: f32 = 8.0;
const CHIP_ROW_H: f32 = 48.0;
/// Narrower than this the cards stack.
const NARROW: f32 = 640.0;

/// What the map keeps between frames.
#[derive(Default)]
pub(crate) struct MapState {
    /// The device whose passport is open (`""`: this computer).
    selected: Option<String>,
    /// Keep the last passport visible while its pane slides out.
    closing_selected: Option<String>,
    /// Rendered centres before a change of slots or orientation.
    prev_screen: HashMap<String, Pos2>,
    prev_area: Option<Rect>,
    prev_place: HashMap<String, Vec2>,
    prev_pane_k: Option<f32>,
    turn_jump: HashMap<String, Vec2>,
    prev_turned: Option<bool>,
    prev_target_heights: Vec<f32>,
    /// Each transfer's last bytes seen, when, and its smoothed speed (B/s).
    speeds: HashMap<String, (u64, f64, f64)>,
    /// Cards dropped away from their places: where, as fractions of the
    /// field from its centre (a resize keeps them where they were put).
    dropped: HashMap<String, Vec2>,
    /// Offset from the original press to the center of the held card.
    grab: Vec2,
    /// Devices in the ring when cards were dropped: a device that comes,
    /// goes, or reorders sends them all home.
    ring_ids: Vec<String>,
}

impl MapState {
    /// Opens the passport of device `id` (`""`: this computer).
    pub(crate) fn select(&mut self, id: String) {
        self.closing_selected = None;
        self.selected = Some(id);
    }

    /// True while a device passport is open.
    pub(crate) fn is_open(&self) -> bool {
        self.selected.is_some()
    }

    /// Closes the device passport if open. True when one was open.
    pub(crate) fn close(&mut self) -> bool {
        let Some(id) = self.selected.take() else { return false };
        self.closing_selected = Some(id);
        true
    }
}

/// What plays (or is paused) on a device card.
struct DevPlaying {
    title: String,
    artists: String,
    progress: Option<f32>,
    paused: bool,
}

fn paused_icon() -> Icon {
    Icon::MusicNote
}

fn playing_subtitle(loc: i18n::Locale, artists: &str, paused: bool) -> String {
    if paused {
        let label = i18n::mesh_in(loc).paused;
        if artists.is_empty() {
            label.to_owned()
        } else {
            format!("{label} · {artists}")
        }
    } else {
        artists.to_owned()
    }
}

/// One device as the map draws it.
struct Dev<'a> {
    /// `""` for this computer.
    id: &'a str,
    name: String,
    kind: MeshKind,
    look: Look,
    node: Option<&'a MeshNodeView>,
    can_manage_updates: bool,
    playing: Option<DevPlaying>,
    /// The bar's parts and the number under it.
    bar: Option<(f32, f32)>,
    number: Option<(String, bool)>,
}

fn devices<'a>(state: &'a ViewState, wall: i64) -> Vec<Dev<'a>> {
    let loc = state.prefs.resolved_locale();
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
        (Some((f, 0.0)), Some((mesh_ui::transfer_line_in(loc, &t), false)))
    } else if let Some(c) = m.this.copy
        && c.goal > 0
        && c.done < c.goal
    {
        let f = (c.done as f64 / c.goal as f64).clamp(0.0, 1.0) as f32;
        let t = MeshTransfer { done: c.done, total: c.goal, paused: false, speed: 0 };
        (Some((f, 0.0)), Some((mesh_ui::transfer_line_in(loc, &t), false)))
    } else {
        (
            mesh_ui::this_bar_parts(&state.downloads.storage),
            mesh_ui::this_storage_line_in(loc, &state.downloads.storage).map(|t| (t, false)),
        )
    };
    let mut out = vec![Dev {
        id: "",
        name: mesh_ui::this_name_in(loc, m).to_owned(),
        kind: m.this.kind,
        look: mesh_ui::this_look(state),
        node: None,
        can_manage_updates: false,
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
        let (bar, number) = mesh_ui::node_bar_and_line_in(loc, n, &state.downloads.storage);
        out.push(Dev {
            id: &n.id,
            name: n.name.clone(),
            kind: n.kind,
            look: mesh_ui::node_look(n),
            node: Some(n),
            can_manage_updates: !m.is_guest(),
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
            let a = spread(sx, 0.7, (w + CARD_GAP) * 0.5);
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
    let home = slots(n, size, w);
    if fits(&home, size, w) {
        return Some((w, home));
    }
    let turned = ring(n, size, w, true);
    fits(&turned, size, w).then_some((w, turned))
}

/// Prefer the final orientation as soon as it fits the moving field.
fn layout_with_turn(n: usize, size: Vec2, target_size: Vec2) -> Option<(f32, Vec<Vec2>, bool)> {
    let target_w = card_width(n, target_size);
    let target_needs_turn = !fits(&slots(n, target_size, target_w), target_size, target_w)
        && fits(&ring(n, target_size, target_w, true), target_size, target_w);
    let w = card_width(n, size);
    let turns = if target_needs_turn { [true, false] } else { [false, true] };
    for turned in turns {
        let pts = ring(n, size, w, turned);
        if fits(&pts, size, w) {
            return Some((w, pts, turned));
        }
    }
    None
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

/// Reserve room at home for every card to expand when playback starts.
pub(crate) fn fits(slots: &[Vec2], size: Vec2, w: f32) -> bool {
    w > 0.0 && size.x >= w && size.y >= CARD_H && slots.iter().enumerate().all(|(i, &p)| {
        inside_with_h(p, size, w, CARD_H) == p
            && slots[..i].iter().all(|&q| !crowded(p, CARD_H, q, CARD_H, w))
    })
}

fn inside_with_h(off: Vec2, size: Vec2, w: f32, h: f32) -> Vec2 {
    let hx = (size.x * 0.5 - w * 0.5).max(0.0);
    let hy = (size.y * 0.5 - h * 0.5).max(0.0);
    vec2(off.x.clamp(-hx, hx), off.y.clamp(-hy, hy))
}

fn crowded(p: Vec2, h: f32, q: Vec2, other_h: f32, w: f32) -> bool {
    let dx = w + CARD_GAP;
    let dy = (h + other_h) * 0.5 + CARD_GAP;
    p.x > q.x - dx && p.x < q.x + dx && p.y > q.y - dy && p.y < q.y + dy
}

/// Project the release onto free space. Each coordinate of the closest point
/// is either unchanged or on an obstacle boundary, including corners formed
/// by two different neighbors. The ring order breaks equal-distance ties.
fn resolve_drop_pos(off: Vec2, others: &[(Vec2, f32)], size: Vec2, w: f32, h: f32) -> Option<Vec2> {
    let off = inside_with_h(off, size, w, h);
    let clear = |p| others.iter().all(|&(q, other_h)| !crowded(p, h, q, other_h, w));
    if clear(off) {
        return Some(off);
    }
    let dx = w + CARD_GAP;
    let xs = std::iter::once(off.x).chain(others.iter().flat_map(|(q, _)| [q.x - dx, q.x + dx]));
    let ys = std::iter::once(off.y).chain(others.iter().flat_map(|&(q, other_h)| {
        let dy = (h + other_h) * 0.5 + CARD_GAP;
        [q.y - dy, q.y + dy]
    }));
    let mut best = None;
    let mut distance = f32::INFINITY;
    for x in xs {
        for y in ys.clone() {
            let p = vec2(x, y);
            let d = (p - off).length_sq();
            if d < distance && inside_with_h(p, size, w, h) == p && clear(p) {
                best = Some(p);
                distance = d;
            }
        }
    }
    best
}

/// A clear home is magnetic only within the snap radius.
fn drop_at(off: Vec2, home: Vec2, others: &[(Vec2, f32)], size: Vec2, w: f32, h: f32) -> Option<Vec2> {
    let off = inside_with_h(off, size, w, h);
    if (off - home).length() <= SNAP_HOME && others.iter().all(|&(q, oh)| !crowded(home, h, q, oh, w)) {
        return None;
    }
    resolve_drop_pos(off, others, size, w, h)
}

/// Keep devices at home and the pairing helper fixed, then settle the moved
/// cards in ring order. A tight field can leave no space after an early move.
/// In that case the already validated layout still fits every card.
fn separate_cards(place: &mut [Vec2], heights: &[f32], home: &[Vec2], size: Vec2, w: f32) -> bool {
    let mut occupied = Vec::with_capacity(place.len());
    for moved in [false, true] {
        for i in 0..place.len() {
            if (place[i] != home[i]) != moved {
                continue;
            }
            let h = heights[i];
            let Some(p) = resolve_drop_pos(place[i], &occupied, size, w, h) else {
                place.copy_from_slice(home);
                return true;
            };
            place[i] = p;
            occupied.push((p, h));
        }
    }
    false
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
    let loc = state.prefs.resolved_locale();
    let mem = &mut pages.mesh;
    let s = Theme::get(ui.ctx()).scheme;
    let row = vec2(ui.available_width(), 48.0);
    ui.allocate_ui_with_layout(row, Layout::left_to_right(Align::Center), |ui| {
        ui.label(TypeRole::HeadlineMedium.style().rich(title(), s.on_surface));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let settings = IconButton::new(Icon::Settings)
                .size(Size::S)
                .style(Style::Standard)
                .radii(Radii::all(20.0), Radii::all(20.0))
                .tooltip(i18n::mesh_in(loc).mesh_settings_title)
                .id_salt("mesh-settings");
            if ui.add(settings).clicked() {
                mem.open_settings(&state.mesh);
            }
        });
    });
    ui.add_space(8.0);
    if state.mesh.paired && state.mesh.awaiting_ring_key {
        awaiting_ring_key_banner(ui, state, out);
        ui.add_space(8.0);
    }
    let full = ui.max_rect();
    let top = ui.cursor().top();
    let area = Rect::from_min_max(pos2(full.left(), top), pos2(full.right(), (full.bottom() - bottom_inset).max(top + 200.0)));
    ui.allocate_rect(area, Sense::hover());
    // A device that went away takes its passport with it.
    for selection in [&mut mem.map.selected, &mut mem.map.closing_selected] {
        if selection.as_deref().is_some_and(|id| !id.is_empty() && state.mesh.node(id).is_none()) {
            *selection = None;
        }
    }
    track_speeds(&mut mem.map, &state.mesh, anim::now(ui.ctx()));
    let wall = wall_ms();
    let devs = devices(state, wall);
    // The mat while its cards fit in it beside the passport, else the
    // column.
    let passport = mem.map.selected.is_some();
    let ring_n = devs.iter().filter(|d| on_ring(d, state)).count() + usize::from(!state.mesh.paired);
    let wide = map_fits(area.width(), passport) && layout(ring_n, field_of(mat_of(area, if passport { 1.0 } else { 0.0 })).size()).is_some();
    if wide {
        map(ui, area, state, &devs, mem, out);
    } else {
        anim::snap_f32(ui.ctx(), egui::Id::new("mesh-map-pane"), 0.0);
        mem.map.closing_selected = None;
        column(ui, area, state, &devs, mem, out);
    }
    mesh_ui::overlays(ui, state, mem, out);
    if mem.take_open_cloud_backup() {
        pages.open_setting(super::SettingId::CloudBackupEnabled);
    }
    None
}

fn awaiting_ring_key_banner(ui: &mut Ui, state: &ViewState, out: &mut Vec<Command>) {
    let s = Theme::get(ui.ctx()).scheme;
    let loc = state.prefs.resolved_locale();
    let t = i18n::mesh_in(loc);
    let m = &state.mesh;
    let detail = mesh_ui::awaiting_ring_key_detail(m, loc);
    egui::Frame::NONE
        .fill(s.secondary_container)
        .corner_radius(egui::CornerRadius::same(16))
        .inner_margin(egui::Margin::symmetric(16, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let btn_w = mesh_ui::sync_ring_key_width(ui, m, loc, Style::Filled);
            let mut sync = |ui: &mut Ui| {
                if mesh_ui::sync_ring_key_button(ui, m, loc, Style::Filled, "mesh-map-sync-ring-key") {
                    out.push(Command::MeshSyncRingKey);
                }
            };
            if ui.available_width() >= btn_w + 220.0 {
                let text_w = (ui.available_width() - btn_w - 16.0).max(80.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 16.0;
                    ui.allocate_ui_with_layout(vec2(text_w, 0.0), Layout::top_down(Align::Min), |ui| {
                        ui.label(TypeRole::TitleSmall.emphasized().rich(t.awaiting_ring_key_title, s.on_secondary_container));
                        ui.add(egui::Label::new(TypeRole::BodySmall.style().rich(detail.as_str(), s.on_secondary_container)).wrap());
                    });
                    sync(ui);
                });
            } else {
                ui.label(TypeRole::TitleSmall.emphasized().rich(t.awaiting_ring_key_title, s.on_secondary_container));
                ui.add(egui::Label::new(TypeRole::BodySmall.style().rich(detail.as_str(), s.on_secondary_container)).wrap());
                ui.add_space(8.0);
                sync(ui);
            }
        });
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
fn speed_text(loc: i18n::Locale, bytes_per_s: f64) -> String {
    let kbps = (bytes_per_s / 1024.0).round().clamp(1.0, f64::from(u32::MAX)) as u32;
    i18n::settings_tabs::fmt_speed_in(loc, kbps)
}

/// The previous centre already includes any unfinished displacement.
/// Start each axis at the exact difference from its new destination.
fn seed_displacement(ctx: &egui::Context, id: egui::Id, jump: Vec2, spring: nikgob_motion::Spring) {
    for (axis, value) in [(id.with("x"), jump.x), (id.with("y"), jump.y)] {
        if anim::peek_f32(ctx, axis).is_some() {
            anim::snap_f32(ctx, axis, value);
        } else if value != 0.0 {
            let _ = anim::f32(ctx, axis, value, spring);
        }
    }
}

/// Bend a satellite's turn toward the outside corner, with no offset at
/// either endpoint. Both axes ride the same displacement spring.
fn turn_arc(end: Vec2, jump: Vec2, displacement: Vec2) -> Vec2 {
    let progress = 1.0 - (displacement.length() / jump.length()).clamp(0.0, 1.0);
    let arc = 4.0 * progress * (1.0 - progress);
    let start = end + jump;
    let corner = vec2(
        if start.x.abs() > end.x.abs() { start.x } else { end.x },
        if start.y.abs() > end.y.abs() { start.y } else { end.y },
    );
    (corner - (start + end) * 0.5) * (arc * 0.65)
}

/// The wide page: the mat, the passport beside it.
fn map(ui: &mut Ui, area: Rect, state: &ViewState, devs: &[Dev<'_>], mem: &mut MeshUi, out: &mut Vec<Command>) {
    let ctx = ui.ctx().clone();
    let theme = Theme::get(&ctx);
    let (s, motion) = (theme.scheme, theme.motion);
    let loc = state.prefs.resolved_locale();
    let open = mem.map.selected.is_some();
    let layout_spring = motion.default_spatial.without_bounce();
    let target_pane = if open { 1.0 } else { 0.0 };
    let pane_k = anim::fraction(&ctx, egui::Id::new("mesh-map-pane"), target_pane, layout_spring).clamp(0.0, 1.0);
    if pane_k <= 0.01 {
        mem.map.closing_selected = None;
    }
    let mat = mat_of(area, pane_k);
    let field = field_of(mat);
    let size = field.size();
    let target_size = field_of(mat_of(area, target_pane)).size();
    // The hub and the devices in reach on the mat; those out of reach wait
    // at its foot.
    let ring: Vec<&Dev<'_>> = devs.iter().filter(|d| on_ring(d, state)).collect();
    let waiting: Vec<&Dev<'_>> = devs.iter().filter(|d| !on_ring(d, state)).collect();
    // During a pane transition the current field can be narrower than its target.
    let count = ring.len() + usize::from(!state.mesh.paired);
    let Some((w, home, turned)) = layout_with_turn(count, size, target_size) else {
        return column(ui, area, state, devs, mem, out);
    };
    paint::container(ui.painter(), mat, Radii::all(28.0), s.surface_container_lowest, Stroke::NONE);
    // A card dropped elsewhere stays there (as a share of the field) until
    // a device comes, goes, or reorders. A pairing helper is not a device.
    let ring_changed = mem.map.ring_ids.len() != ring.len()
        || mem.map.ring_ids.iter().zip(&ring).any(|(id, d)| id != d.id);
    let turned_changed = mem.map.prev_turned.is_some_and(|t| t != turned);
    if ring_changed {
        mem.map.dropped.clear();
        mem.map.turn_jump.clear();
        mem.map.prev_place.clear();
        mem.map.ring_ids = ring.iter().map(|d| d.id.to_owned()).collect();
    }
    let mut place = home.clone();
    let mut heights = Vec::with_capacity(count);
    let mut target_heights = Vec::with_capacity(count);
    for (i, d) in ring.iter().enumerate() {
        let target = if d.playing.is_some() { CARD_H } else { CARD_SHORT };
        let h = anim::f32(&ctx, egui::Id::new(("mesh-map-card-h", d.id)), target, layout_spring).clamp(CARD_SHORT, CARD_H);
        target_heights.push(target);
        heights.push(h);
        if let Some(f) = mem.map.dropped.get(d.id) {
            place[i] = vec2(f.x * size.x, f.y * size.y);
        }
    }
    if !state.mesh.paired {
        let h = pairing_help_height(&state.mesh);
        target_heights.push(h);
        heights.push(h);
    }
    let heights_changed = !mem.map.dropped.is_empty() && mem.map.prev_target_heights != target_heights;
    let fell_back = separate_cards(&mut place, &target_heights, &home, size, w);
    if fell_back {
        mem.map.dropped.clear();
    }
    let area_jumped = mem.map.prev_area.is_some_and(|prev| {
        (prev.center() - area.center()).length() > 8.0
            || (prev.width() - area.width()).abs() > 8.0
            || (prev.height() - area.height()).abs() > 8.0
    });
    let pane_moving = mem.map.prev_pane_k.is_some_and(|prev| (prev - pane_k).abs() > 0.0005);

    // Use the original press, including the distance traveled before egui
    // recognized the drag. The last pointer event may be a release.
    let index = |id| ring.iter().position(|d| egui::Id::new(("mesh-map-card", d.id)) == id);
    let held = ctx.dragged_id().and_then(index);
    if let Some(id) = ctx.drag_started_id()
        && held.is_some()
        && let Some(r) = ctx.read_response(id)
        && let Some(press) = ctx.input(|input| input.pointer.press_origin())
    {
        mem.map.grab = r.rect.center() - press;
    }
    let pointer = ctx.input(|input| input.pointer.interact_pos()).map(|p| p + mem.map.grab - field.center());
    let stopped_idx = ctx.drag_stopped_id().and_then(index);
    if let Some(i) = stopped_idx
        && let Some(off) = pointer
    {
        let others: Vec<_> = (0..count).filter(|&j| j != i).map(|j| (place[j], target_heights[j])).collect();
        if let Some(p) = drop_at(off, home[i], &others, size, w, target_heights[i]) {
            place[i] = p;
            mem.map.dropped.insert(ring[i].id.to_owned(), vec2(p.x / size.x, p.y / size.y));
        } else {
            place[i] = home[i];
            mem.map.dropped.remove(ring[i].id);
        }
    }

    // Home already follows the pane spring. Animate only discontinuities
    // and drag releases relative to that moving destination.
    let mut visible = place.clone();
    for (i, d) in ring.iter().enumerate() {
        let off_id = egui::Id::new(("mesh-map-card-off", d.id));
        if held == Some(i) || stopped_idx == Some(i) {
            mem.map.turn_jump.remove(d.id);
        }
        if held == Some(i) && let Some(off) = pointer {
            anim::snap_f32(&ctx, off_id.with("x"), 0.0);
            anim::snap_f32(&ctx, off_id.with("y"), 0.0);
            visible[i] = inside_with_h(off, size, w, heights[i]);
        } else {
            if stopped_idx == Some(i) && let Some(off) = pointer {
                let held_pos = inside_with_h(off, size, w, heights[i]);
                seed_displacement(&ctx, off_id, held_pos - place[i], layout_spring);
            } else if let Some(&prev_pos) = mem.map.prev_screen.get(d.id) {
                let target_screen = field.center() + place[i];
                let jump = prev_pos - target_screen;
                let place_jumped = (mem.map.dropped.contains_key(d.id) || place[i] != home[i])
                    && mem.map.prev_place.get(d.id).is_some_and(|&prev| (place[i] - prev).length() > 8.0);
                // Re-seeding a still-settling card against an unchanged target
                // would restart the spring every frame.
                let screen_jumped_at_rest = !pane_moving && jump.length() > 8.0
                    && (mem.map.prev_area != Some(area) || mem.map.prev_place.get(d.id) != Some(&place[i]));
                if turned_changed || ring_changed || heights_changed || fell_back || area_jumped || place_jumped || screen_jumped_at_rest {
                    seed_displacement(&ctx, off_id, jump, layout_spring);
                    if turned_changed && !ring_changed && ring.len() == 3 && i > 0 && stopped_idx != Some(i) {
                        mem.map.turn_jump.insert(d.id.to_owned(), jump);
                    } else {
                        mem.map.turn_jump.remove(d.id);
                    }
                }
            } else {
                anim::snap_f32(&ctx, off_id.with("x"), 0.0);
                anim::snap_f32(&ctx, off_id.with("y"), 0.0);
            }
            let dx = anim::f32(&ctx, off_id.with("x"), 0.0, layout_spring);
            let dy = anim::f32(&ctx, off_id.with("y"), 0.0, layout_spring);
            let displacement = vec2(dx, dy);
            let mut pos = place[i] + displacement;
            if let Some(&jump) = mem.map.turn_jump.get(d.id) {
                if displacement.length() < 0.5 || jump.length() < 1.0 {
                    mem.map.turn_jump.remove(d.id);
                } else {
                    pos += turn_arc(place[i], jump, displacement);
                }
            }
            visible[i] = inside_with_h(pos, size, w, heights[i]);
        }
        if let Some(prev) = mem.map.prev_place.get_mut(d.id) {
            *prev = place[i];
        } else {
            mem.map.prev_place.insert(d.id.to_owned(), place[i]);
        }
        let centre = field.center() + visible[i];
        if let Some(prev) = mem.map.prev_screen.get_mut(d.id) {
            *prev = centre;
        } else {
            mem.map.prev_screen.insert(d.id.to_owned(), centre);
        }
    }
    if mem.map.prev_screen.len() > ring.len() {
        mem.map.prev_screen.retain(|id, _| ring.iter().any(|d| d.id == id.as_str()));
    }
    mem.map.prev_area = Some(area);
    mem.map.prev_pane_k = Some(pane_k);
    mem.map.prev_turned = Some(turned);
    mem.map.prev_target_heights = target_heights;
    let rects: Vec<_> = visible.iter().zip(&heights)
        .map(|(&p, &h)| Rect::from_center_size(field.center() + p, vec2(w, h)))
        .collect();
    if let Some(&slot) = rects.get(ring.len()) {
        pairing_help(ui, slot, &state.mesh, loc, mem, out);
    }
    // What flows, under the cards, always from the hub.
    let incoming = incoming_from(&state.mesh);
    if let Some(this) = rects.first().copied() {
        for (i, d) in ring.iter().enumerate().skip(1) {
            let ours = state.target.as_ref().is_some_and(|t| t.node_id == d.id);
            let copy = state.mesh.this.transfer.filter(|_| incoming == Some(d.id));
            links(ui, this, rects[i], d, mem, ours, copy, loc);
        }
    }
    let mut clicked = None;
    for i in (0..ring.len()).filter(|&i| Some(i) != held).chain(held) {
        let d = ring[i];
        let selected = mem.map.selected.as_deref() == Some(d.id);
        let r = card(ui, rects[i], d, loc, selected, i == 0, true);
        if r.clicked() {
            clicked = Some(d.id.to_owned());
        }
    }
    let foot_rect = Rect::from_min_max(pos2(mat.left() + 16.0, mat.bottom() - FOOT_H), pos2(mat.right() - 16.0, mat.bottom() - 8.0));
    if let Some(id) = foot(ui, foot_rect, state, &waiting, mem, out) {
        clicked = Some(id);
    }
    if let Some(id) = clicked {
        if mem.map.selected.as_ref() == Some(&id) {
            mem.map.close();
        } else {
            mem.map.select(id);
        }
    }
    let sel_dev = mem
        .map
        .selected
        .as_deref()
        .or(mem.map.closing_selected.as_deref())
        .and_then(|id| devs.iter().find(|d| d.id == id));
    if pane_k > 0.01 && let Some(d) = sel_dev {
        let pane = Rect::from_min_size(pos2(mat.right() + GAP, area.top()), vec2(PANE_W, area.height()));
        let mut pui = ui.new_child(UiBuilder::new().max_rect(pane).id_salt("mesh-map-pane-ui"));
        pui.set_clip_rect(pane.intersect(ui.clip_rect()));
        pui.multiply_opacity(pane_k);
        if !mem.map.is_open() {
            pui.disable();
        }
        SupportingPane::new().padding(20.0).show(&mut pui, |ui| {
            passport(ui, state, d, mem, out);
        });
    }
}

/// A narrow window scrolls the cards above the foot. The passport rises as a sheet.
fn column(ui: &mut Ui, area: Rect, state: &ViewState, devs: &[Dev<'_>], mem: &mut MeshUi, out: &mut Vec<Command>) {
    let ctx = ui.ctx().clone();
    let layout_spring = Theme::get(&ctx).motion.default_spatial.without_bounce();
    mem.map.prev_screen.clear();
    mem.map.prev_area = None;
    mem.map.prev_place.clear();
    mem.map.prev_pane_k = None;
    mem.map.turn_jump.clear();
    mem.map.prev_turned = None;
    mem.map.prev_target_heights.clear();
    let loc = state.prefs.resolved_locale();
    let width = area.width().min(480.0);
    let chips = guest_tvs(state).count() + state.mesh.nearby.len();
    let height = if chips > 0 && width < add_button_in(loc).natural_width(ui) + CHIP_GAP + more_button(chips).natural_width(ui) {
        FOOT_H + CHIP_ROW_H
    } else {
        FOOT_H
    };
    let foot_rect = Rect::from_center_size(pos2(area.center().x, area.bottom() - height * 0.5), vec2(width, height));
    let cards = Rect::from_min_max(area.min, pos2(area.right(), foot_rect.top()));
    let mut cui = ui.new_child(UiBuilder::new().max_rect(cards).layout(Layout::top_down(Align::Center)).id_salt("mesh-map-column"));
    cui.set_clip_rect(cards.intersect(ui.clip_rect()));
    egui::ScrollArea::vertical().id_salt("mesh-map-column-scroll").auto_shrink([false, false]).show(&mut cui, |ui| {
        let w = ui.available_width().min(480.0);
        for (i, d) in devs.iter().enumerate() {
            let target = if d.playing.is_some() { CARD_H } else { CARD_SHORT };
            let h = anim::f32(&ctx, egui::Id::new(("mesh-map-card-h", d.id)), target, layout_spring).clamp(CARD_SHORT, CARD_H);
            let (slot, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
            let selected = mem.map.selected.as_deref() == Some(d.id);
            if card(ui, slot, d, loc, selected, i == 0, false).clicked() {
                mem.map.select(d.id.to_owned());
            }
            ui.add_space(12.0);
            if i == 0 && !state.mesh.paired {
                let (slot, _) = ui.allocate_exact_size(vec2(w, pairing_help_height(&state.mesh)), Sense::hover());
                pairing_help(ui, slot, &state.mesh, loc, mem, out);
                ui.add_space(12.0);
            }
        }
        ui.add_space(16.0);
    });
    // Offline devices already have full cards in the column.
    let _ = foot(ui, foot_rect, state, &[], mem, out);
    let mut open = mem.map.selected.is_some();
    let sel = mem.map.selected.clone();
    let id = egui::Id::new("mesh-map-passport-sheet");
    let mut sheet = BottomSheet::with_id(id).scrollable(false).header_height(PASSPORT_HEAD);
    let scroll_key = id.with(("passport-scroll-id", sel.as_deref()));
    if let Some(scroll_id) = ctx.data(|data| data.get_temp::<egui::Id>(scroll_key)) {
        sheet = sheet.external_scroll(scroll_id);
    }
    let _ = sheet.show(&ctx, &mut open, |ui| {
        if let Some(d) = sel.as_deref().and_then(|id| devs.iter().find(|d| d.id == id)) {
            let scroll_id = passport(ui, state, d, mem, out);
            ctx.data_mut(|data| data.insert_temp(scroll_key, scroll_id));
        }
    });
    if !open {
        mem.map.selected = None;
    }
}

fn add_button_in(loc: i18n::Locale) -> Button {
    Button::new(i18n::mesh_in(loc).add_device)
        .icon(Icon::Add)
        .style(Style::Tonal)
        .size(Size::S)
}

fn show_add_button(ui: &mut Ui, m: &MeshView, loc: i18n::Locale, mem: &mut MeshUi, out: &mut Vec<Command>) -> Rect {
    let r = ui.add(add_button_in(loc).id_salt("mesh-map-add"));
    if r.clicked() {
        if crate::is_phone(ui.ctx()) {
            crate::screens::tv_pair_dialog::request_open_add_device(ui.ctx());
        } else {
            add_device::open(ui.ctx(), m, mem, Some(r.rect), AddTab::Connect, out);
        }
    }
    r.rect
}

fn pairing_help_height(m: &MeshView) -> f32 {
    if m.code.as_ref().is_some_and(|code| !code.is_empty()) { CARD_H } else { 140.0 }
}

/// The code belongs to this computer. Only the button opens the pairing flow.
fn pairing_help(ui: &mut Ui, rect: Rect, m: &MeshView, loc: i18n::Locale, mem: &mut MeshUi, out: &mut Vec<Command>) {
    let s = Theme::get(ui.ctx()).scheme;
    let t = i18n::mesh_in(loc);
    let code = m.code.as_deref().filter(|c| !c.is_empty());
    paint::container(ui.painter(), rect, Radii::all(28.0), s.surface_container, Stroke::NONE);
    let mut body = ui.new_child(
        UiBuilder::new()
            .id_salt("mesh-pairing-help")
            .max_rect(rect.shrink2(vec2(12.0, 12.0)))
            .layout(Layout::top_down(Align::Center)),
    );
    body.set_clip_rect(rect.intersect(ui.clip_rect()));
    body.spacing_mut().item_spacing.y = 0.0;
    let hint = if let Some(code) = code {
        body.label(egui::RichText::new(MeshUi::spaced_code(code)).monospace().size(32.0).color(s.on_surface));
        body.add_space(4.0);
        t.this_device_code_hint
    } else if !m.enabled {
        t.mesh_off
    } else if !m.running {
        t.mesh_not_running
    } else {
        t.qr_join_have_invite
    };
    body.add(egui::Label::new(TypeRole::BodyMedium.style().rich_para(hint, s.on_surface_variant)).wrap());
    body.add_space(10.0);
    show_add_button(&mut body, m, loc, mem, out);
}

/// One card at `rect` (`hub`: this computer, the mat's anchor, a step
/// above the others). Its response: a click opens the passport. Its
/// actions live in the passport, so the card holds no buttons.
fn card(ui: &mut Ui, rect: Rect, d: &Dev<'_>, loc: i18n::Locale, selected: bool, hub: bool, movable: bool) -> egui::Response {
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
    let fill = if selected && !d.look.playing { s.surface_container_highest } else { fill };
    let fill = anim::color(&ctx, id.with("fill"), fill, motion.default_effects);
    let radius = anim::f32(&ctx, id.with("r"), radius, motion.fast_spatial);
    // Held: lifted a little off the mat.
    let scale = if movable && ctx.dragged_id() == Some(id) { scale + 0.03 } else { scale };
    let scale = anim::f32(&ctx, id.with("scale"), scale, motion.fast_spatial.without_bounce());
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
        ui.painter().rect_stroke(rect, radius, Stroke::new(1.0, s.outline_variant.gamma_multiply(sel)), egui::StrokeKind::Inside);
    }
    let inner = rect.shrink(CARD_PAD);
    let mut clip_ui = ui.new_child(UiBuilder::new().max_rect(rect).id_salt(("mesh-map-card-ui", d.id)));
    clip_ui.set_clip_rect(rect.intersect(ui.clip_rect()));
    // Measure both marks before giving the device name the remaining space.
    let top = Rect::from_min_size(inner.min, vec2(inner.width(), 36.0));
    let avatar = if hub { 40.0 } else { 36.0 };
    mesh_ui::paint_avatar(&clip_ui, pos2(top.left() + avatar * 0.5, top.center().y), avatar, &format!("map-{}", d.id), d.kind, d.look);
    let mut right = clip_ui.new_child(UiBuilder::new().max_rect(top).layout(Layout::right_to_left(Align::Center)).id_salt(("mesh-map-card-top", d.id)));
    right.spacing_mut().item_spacing.x = 4.0;
    let guest = d.node.is_some_and(|n| n.scope == MeshScope::Guest);
    if guest {
        guest_mark(&mut right, loc);
    }
    let badge = update_badge(d);
    if let Some((icon, text)) = &badge {
        update_mark(&mut right, *icon, text);
    }
    let name_x = top.left() + 48.0;
    let name_right = if guest || badge.is_some() { right.min_rect().left() - 8.0 } else { top.right() };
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
            paused_icon()
                .widget(false, s.on_surface_variant.gamma_multiply(0.72), 20.0)
                .paint_at(&eq_ui, Rect::from_center_size(bars.center(), vec2(20.0, 20.0)));
        } else {
            crate::components::Equalizer::new(("mesh-map-eq", d.id), s.primary).size(22.0).playing(d.look.playing).paint_at(&eq_ui, bars);
        }
        let tx = plate.left() + 48.0;
        let tw = plate.right() - 12.0 - tx;
        let title_color = if pl.paused { s.on_surface_variant } else { s.on_surface };
        let t = mesh_ui::text_line(&p, &pl.title, TypeRole::TitleSmall, title_color, tw);
        p.galley(pos2(tx, plate.top() + 8.0), t, title_color);
        let subtitle = playing_subtitle(loc, &pl.artists, pl.paused);
        let a = mesh_ui::text_line(&p, &subtitle, TypeRole::BodySmall, s.on_surface_variant, tw);
        p.galley(pos2(tx, plate.top() + 28.0), a, s.on_surface_variant);
        if let Some(f) = pl.progress {
            let (x0, x1, y) = (plate.left() + 12.0, plate.right() - 12.0, plate.bottom() - 4.0);
            let xf = x0 + (x1 - x0) * f;
            let bar_fg = if pl.paused { s.on_surface_variant.gamma_multiply(0.55) } else { s.primary };
            p.line_segment([pos2(x0, y), pos2(x1, y)], Stroke::new(2.0, s.secondary_container));
            p.line_segment([pos2(x0, y), pos2(xf.max(x0), y)], Stroke::new(2.0, bar_fg));
        }
        if !pl.paused && d.look.playing {
            ctx.request_repaint_after(std::time::Duration::from_millis(500));
        }
    }
    // The installed version shares a baseline with storage. Warnings get the whole line.
    let bottom = Rect::from_min_max(pos2(inner.left(), inner.bottom() - 28.0), inner.max);
    if let Some((music, masters)) = d.bar {
        mesh_ui::paint_bar(&clip_ui, Rect::from_min_size(bottom.min, vec2(bottom.width(), 6.0)), music, masters);
    }
    let mut number_width = bottom.width();
    if let Some(raw) = d.node.and_then(|n| n.version.as_deref()) {
        let version = fmt_version_tag(raw);
        let ver_g = mesh_ui::text_line(clip_ui.painter(), &version, TypeRole::LabelSmall, s.on_surface_variant, bottom.width());
        let remaining = bottom.width() - ver_g.size().x - 8.0;
        if !version.is_empty() && !ver_g.elided && d.number.as_ref().is_none_or(|(_, error)| !error && remaining >= 64.0) {
            number_width = remaining;
            clip_ui.painter().galley(bottom.max - ver_g.size(), ver_g, s.on_surface_variant);
        }
    }
    if let Some((text, error)) = &d.number {
        let color = if *error { s.error } else { s.on_surface_variant };
        let g = mesh_ui::text_line(clip_ui.painter(), text, TypeRole::LabelSmall, color, number_width);
        clip_ui.painter().galley(pos2(bottom.left(), bottom.bottom() - g.size().y), g, color);
    }
    response
}

fn update_badge(d: &Dev<'_>) -> Option<(Icon, String)> {
    use MeshPeerUpdateStatus::*;
    let n = d.node.filter(|n| d.can_manage_updates && n.online)?;
    let update = mesh_ui::peer_updater(n)?;
    match &update.status {
        Available { version } => Some((Icon::Download, fmt_version_tag(version))),
        Downloading { percent, .. } => Some((Icon::Download, percent.map_or_else(|| "…".into(), |p| format!("{}%", p.min(100))))),
        Deferred { version } => Some((Icon::HourglassEmpty, fmt_version_tag(version))),
        Installing { .. } => Some((Icon::Sync, "…".into())),
        Error { .. } => Some((Icon::Error, String::new())),
        Idle | UpToDate | Checking | Unknown => None,
    }
}

fn update_mark(ui: &mut Ui, icon: Icon, text: &str) {
    let s = Theme::get(ui.ctx()).scheme;
    let (fill, ink) = match icon {
        Icon::HourglassEmpty => (s.secondary_container, s.on_secondary_container),
        Icon::Error => (s.error_container, s.on_error_container),
        _ => (s.primary_container, s.on_primary_container),
    };
    // Leave room for the avatar and name even with a long prerelease tag.
    let room = ui.available_width() - 48.0 - 8.0 - 32.0 - 28.0;
    let label = (!text.is_empty() && room >= 12.0).then(|| mesh_ui::text_line(ui.painter(), text, TypeRole::LabelSmall, ink, room));
    let width = 24.0 + label.as_ref().map_or(0.0, |g| g.size().x + 4.0);
    let (rect, _) = ui.allocate_exact_size(vec2(width, 20.0), Sense::hover());
    ui.painter().rect_filled(rect, 10.0, fill);
    let center = rect.left_center() + vec2(12.0, 0.0);
    icon.widget(false, ink, 12.0).paint_at(ui, Rect::from_center_size(center, Vec2::splat(12.0)));
    if let Some(g) = label {
        ui.painter().galley(center + vec2(10.0, -g.size().y * 0.5), g, ink);
    }
}

/// «Гость» on a guest's card: a small tonal mark.
fn guest_mark(ui: &mut Ui, loc: i18n::Locale) {
    let s = Theme::get(ui.ctx()).scheme;
    let g = ui.painter().layout_no_wrap(i18n::mesh_in(loc).guest.to_owned(), TypeRole::LabelSmall.font_id(), s.on_tertiary_container);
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
fn links(ui: &mut Ui, from: Rect, to: Rect, d: &Dev<'_>, mem: &MeshUi, ours: bool, copy: Option<MeshTransfer>, loc: i18n::Locale) {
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
            let g = ui.painter().layout_no_wrap(speed_text(loc, speed), TypeRole::LabelSmall.font_id(), s.on_surface);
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

fn guest_tvs(state: &ViewState) -> impl Iterator<Item = &ApiTokenView> {
    state
        .api
        .live_tokens()
        .filter(|tv| tv.actor == ApiActor::Guest && !nikgob_view::is_mcp_token(&tv.name))
}

fn more_button(n: usize) -> Button {
    Button::new(format!("+{n}"))
        .min_width(48.0)
        .size(Size::Xs)
        .style(Style::Tonal)
        .id_salt("mesh-map-more")
}

#[derive(Clone, Copy)]
enum FootItem<'a> {
    Offline(&'a Dev<'a>),
    Tv(&'a ApiTokenView),
    Nearby(&'a MeshNearbyView),
}

struct FootChip<'a> {
    item: FootItem<'a>,
    name: std::sync::Arc<egui::Galley>,
    width: f32,
}

impl<'a> FootChip<'a> {
    fn new(ui: &Ui, item: FootItem<'a>, connect_w: f32) -> Self {
        let s = Theme::get(ui.ctx()).scheme;
        // Fixed space covers the leading glyph, insets and any trailing action.
        let (text, fixed, limit, color) = match item {
            FootItem::Offline(d) => (d.name.as_str(), 38.0 + 12.0, 120.0, s.on_surface_variant),
            FootItem::Tv(tv) => (tv.name.as_str(), 36.0 + 8.0 + Size::Xs.height() + 2.0, 148.0, s.on_surface),
            FootItem::Nearby(n) => (n.name.as_str(), 44.0 + 8.0 + connect_w, 160.0, s.on_surface),
        };
        let room = (ui.ctx().content_rect().width() - 48.0 - fixed).max(1.0);
        let name = mesh_ui::text_line(ui.painter(), text, TypeRole::LabelLarge, color, room.min(limit));
        let width = fixed + name.size().x;
        Self { item, name, width }
    }

    /// The same chip and action in the foot and in its scrollable menu.
    fn show(&self, ui: &mut Ui, selected: Option<&str>, can_pair: bool, loc: i18n::Locale) -> Option<Rect> {
        let theme = Theme::get(ui.ctx());
        let s = theme.scheme;
        let (height, sense) = match self.item {
            FootItem::Offline(_) => (36.0, Sense::click()),
            FootItem::Tv(_) => (36.0, Sense::hover()),
            FootItem::Nearby(_) => (44.0, Sense::hover()),
        };
        let (chip, r) = ui.allocate_exact_size(vec2(self.width, height), sense);
        let radii = Radii::all(height * 0.5);
        let y = chip.center().y;
        let label = |ui: &Ui, x: f32, color| {
            let at = pos2(chip.left() + x, y - self.name.size().y * 0.5);
            ui.painter().galley(at, self.name.clone(), color);
        };
        match self.item {
            FootItem::Offline(d) => {
                let fill = if selected == Some(d.id) { s.secondary_container } else { s.surface_container };
                let hover = if !crate::suppress_hover(ui.ctx()) && r.hovered() { state::HOVER } else { 0.0 };
                let layer = anim::fraction(ui.ctx(), egui::Id::new(("mesh-map-away", d.id)), hover, theme.motion.fast_effects);
                paint::container(ui.painter(), chip, radii, fill, Stroke::NONE);
                paint::state_layer(ui.painter(), chip, radii, s.on_surface, layer);
                mesh_ui::paint_avatar(ui, pos2(chip.left() + 18.0, y), 24.0, &format!("map-away-{}", d.id), d.kind, d.look);
                label(ui, 38.0, s.on_surface_variant);
                r.clicked().then_some(chip)
            }
            FootItem::Tv(tv) => {
                paint::container(ui.painter(), chip, radii, s.surface_container_high, Stroke::NONE);
                let icon = Rect::from_center_size(pos2(chip.left() + 18.0, y), Vec2::splat(18.0));
                Icon::Tv.widget(false, s.on_surface_variant, 18.0).paint_at(ui, icon);
                label(ui, 36.0, s.on_surface);
                let side = Size::Xs.height();
                let close = Rect::from_center_size(pos2(chip.right() - 2.0 - side * 0.5, y), Vec2::splat(side));
                let mut action = ui.new_child(UiBuilder::new().max_rect(close).id_salt(("mesh-tv", &tv.id)));
                action.set_clip_rect(close.intersect(ui.clip_rect()));
                let circle = Radii::all(side * 0.5);
                let button = IconButton::new(Icon::Close)
                    .size(Size::Xs)
                    .style(Style::Standard)
                    .radii(circle, circle)
                    .tooltip(format!("{} · {}", i18n::settings_tabs_in(loc).cloud_disconnect, tv.name))
                    .id_salt("disconnect");
                action.add(button).clicked().then_some(close)
            }
            FootItem::Nearby(n) => {
                paint::container(ui.painter(), chip, radii, s.surface, Stroke::new(1.0, s.outline_variant));
                mesh_ui::paint_avatar(ui, pos2(chip.left() + 22.0, y), 28.0, &format!("map-nearby-{}", n.id), n.kind, Look::default());
                label(ui, 44.0, s.on_surface);
                let mut action = ui.new_child(
                    UiBuilder::new()
                        .max_rect(chip)
                        .layout(Layout::right_to_left(Align::Center))
                        .id_salt(("mesh-map-connect", &n.id)),
                );
                let connect = Button::new(i18n::mesh_in(loc).connect).style(Style::Text).size(Size::S).enabled(can_pair);
                let r = action.add(connect);
                (can_pair && r.clicked()).then_some(r.rect)
            }
        }
    }
}

/// Keep Add device pinned at the right. Every item that does not fit remains
/// available under +N, including each guest TV's separate disconnect button.
fn foot(ui: &mut Ui, rect: Rect, state: &ViewState, waiting: &[&Dev<'_>], mem: &mut MeshUi, out: &mut Vec<Command>) -> Option<String> {
    let m = &state.mesh;
    let loc = state.prefs.resolved_locale();
    let stacked = rect.height() > FOOT_H;
    let mut end_rect = rect;
    if stacked {
        end_rect.min.y += CHIP_ROW_H;
    }
    let mut end = ui.new_child(UiBuilder::new().max_rect(end_rect).layout(Layout::right_to_left(Align::Center)).id_salt("mesh-map-foot-end"));
    let add = show_add_button(&mut end, m, loc, mem, out);
    let left = if stacked {
        Rect::from_min_max(rect.min, pos2(rect.right(), end_rect.top()))
    } else {
        Rect::from_min_max(rect.min, pos2((add.left() - CHIP_GAP).max(rect.left()), rect.bottom()))
    };

    let items = waiting.iter().copied().map(FootItem::Offline)
        .chain(guest_tvs(state).map(FootItem::Tv))
        .chain(m.nearby.iter().map(FootItem::Nearby));
    let connect_w = Button::new(i18n::mesh_in(loc).connect).size(Size::S).natural_width(ui);
    let chips: Vec<_> = items.map(|item| FootChip::new(ui, item, connect_w)).collect();
    if chips.is_empty() {
        return None;
    }

    let mut row = ui.new_child(UiBuilder::new().max_rect(left).layout(Layout::left_to_right(Align::Center)).id_salt("mesh-map-foot"));
    row.set_clip_rect(left.intersect(ui.clip_rect()));
    row.spacing_mut().item_spacing.x = CHIP_GAP;
    let widths: Vec<_> = chips.iter().map(|chip| chip.width).collect();
    let shown = fit_chip_count(&widths, left.width(), CHIP_GAP, more_button(chips.len()).natural_width(ui));
    let mut picked = None;
    let mut draw = |ui: &mut Ui, range: std::ops::Range<usize>| {
        for chip in &chips[range] {
            if let Some(from) = chip.show(ui, mem.map.selected.as_deref(), m.can_pair(), loc) {
                picked = Some((chip.item, from));
            }
        }
    };
    draw(&mut row, 0..shown);
    let hidden = &chips[shown..];
    if !hidden.is_empty() {
        let r = row.add(more_button(hidden.len()));
        let theme = Theme::get(ui.ctx());
        let frame = egui::Frame::new()
            .fill(theme.scheme.surface_container_low)
            .corner_radius(16)
            .inner_margin(8)
            .shadow(Elevation::Level2.shadow_for(theme.dark));
        let screen = ui.ctx().content_rect();
        let width = hidden.iter().map(|c| c.width).fold(112.0_f32, f32::max);
        egui::Popup::from_toggle_button_response(&r)
            .align(egui::RectAlign::TOP_START)
            .gap(4.0)
            .frame(frame)
            .show(|ui| {
                ui.set_width(width + 12.0);
                ui.spacing_mut().item_spacing.y = 12.0;
                egui::ScrollArea::vertical()
                    .max_height((screen.height() * 0.6).min(420.0))
                    .show(ui, |ui| draw(ui, shown..chips.len()));
            });
    }
    match picked? {
        (FootItem::Offline(d), _) => return Some(d.id.to_owned()),
        (FootItem::Tv(tv), _) => out.push(Command::ApiRevokeToken(tv.id.clone())),
        (FootItem::Nearby(n), from) => add_device::open_pair(ui.ctx(), m, mem, Some(from), &n.id, out),
    }
    None
}

/// The passport of a device: its name (with «Переименовать»), kind; what
/// plays there and what this window can do with it; what it stores and
/// how full it is; the facts, «Гость» and «Забыть».
fn passport(ui: &mut Ui, state: &ViewState, d: &Dev<'_>, mem: &mut MeshUi, out: &mut Vec<Command>) -> egui::Id {
    let s = Theme::get(ui.ctx()).scheme;
    let loc = state.prefs.resolved_locale();
    let salt = format!("passport-{}", d.id);
    ui.spacing_mut().item_spacing.y = 0.0;
    // Head: the shape, the name, rename, close.
    let (head, _) = ui.allocate_exact_size(vec2(ui.available_width(), PASSPORT_HEAD), Sense::hover());
    mesh_ui::paint_avatar(ui, pos2(head.left() + 24.0, head.center().y), 48.0, &salt, d.kind, d.look);
    let mut right = ui.new_child(UiBuilder::new().max_rect(head).layout(Layout::right_to_left(Align::Center)).id_salt(("mesh-passport-head", d.id)));
    right.spacing_mut().item_spacing.x = 4.0;
    if right.add(IconButton::new(Icon::Close).size(Size::S).tooltip(i18n::common_in(loc).close).id_salt(("mesh-passport-close", d.id))).clicked() {
        mem.map.close();
    }
    if right.add(IconButton::new(Icon::Edit).size(Size::S).tooltip(i18n::common_in(loc).rename).id_salt(("mesh-passport-rename", d.id))).clicked() {
        mesh_ui::act(ui, &state.mesh, d.node, Act::Rename, mem, state, out);
    }
    let x = head.left() + 64.0;
    let w = (right.min_rect().left() - 8.0 - x).max(8.0);
    let name = mesh_ui::text_line(ui.painter(), &d.name, TypeRole::TitleLarge, s.on_surface, w);
    let t = i18n::mesh_in(loc);
    let kind = match d.kind {
        MeshKind::Pc => t.kind_pc,
        MeshKind::Pi => t.kind_pi,
        MeshKind::Phone => t.kind_phone,
        MeshKind::Tv => t.kind_tv,
        MeshKind::Server => t.kind_server,
    };
    let kind = mesh_ui::text_line(ui.painter(), kind, TypeRole::BodyMedium, s.on_surface_variant, w);
    ui.painter().galley(pos2(x, head.center().y - 24.0), name, s.on_surface);
    ui.painter().galley(pos2(x, head.center().y + 4.0), kind, s.on_surface_variant);
    ui.add_space(12.0);
    egui::ScrollArea::vertical()
        .id_salt(("mesh-passport-scroll", d.id))
        .auto_shrink([false, false])
        .min_scrolled_height(0.0)
        .show(ui, |ui| passport_body(ui, state, d, &salt, mem, out))
        .id
}

fn passport_body(ui: &mut Ui, state: &ViewState, d: &Dev<'_>, salt: &str, mem: &mut MeshUi, out: &mut Vec<Command>) {
    let m = &state.mesh;
    let loc = state.prefs.resolved_locale();
    let t = i18n::mesh_in(loc);
    let s = Theme::get(ui.ctx()).scheme;
    let mut act = None;
    // What plays (or is paused) there, and what this window can do with it.
    if let Some(pl) = &d.playing {
        let label = if pl.paused { t.paused } else { t.playing };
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
        ui.add_space(12.0);
    }
    listen(ui, state, d, out);
    // What it stores, and how full it is.
    let stores_node = d.node.or_else(|| (m.paired && !m.this.id.is_empty()).then_some(&m.this));
    if let Some(n) = stores_node {
        fact(ui, t.stores, |ui| {
            if let Some(a) = mesh_ui::profile_chip(ui, salt, n, loc, true) {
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
        ui.label(TypeRole::BodyMedium.style().rich(i18n::mesh::fmt_free_in(loc, &nikgob_view::free_in(loc, st.free)), s.on_surface_variant));
    }
    ui.add_space(12.0);
    let node = d.node.unwrap_or(&m.this);
    let raw_version = node.version.as_deref().or_else(|| d.node.is_none().then_some(env!("CARGO_PKG_VERSION")));
    let target = d.node.and_then(|n| mesh_ui::peer_update_target(n, d.can_manage_updates));
    let version = fmt_peer_version(raw_version, target);
    let addr = node.addr.as_deref().filter(|a| !a.is_empty());
    let version_fact = |ui: &mut Ui| {
        fact(ui, t.version, |ui| {
            ui.add(egui::Label::new(TypeRole::BodyLarge.style().rich(&version, s.on_surface)).wrap());
        });
    };
    if !version.is_empty() {
        let ver_w = crate::typography::layout(ui.painter(), TypeRole::BodyLarge.style().job(&version, s.on_surface)).size().x.ceil();
        let col_w = ver_w.clamp(88.0, 152.0);
        if let Some(a) = addr && ui.available_width() >= col_w + 132.0 {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                ui.vertical(|ui| {
                    ui.set_width(col_w);
                    version_fact(ui);
                });
                ui.vertical(|ui| fact_text(ui, t.address, a));
            });
        } else {
            version_fact(ui);
            if let Some(a) = addr {
                ui.add_space(12.0);
                fact_text(ui, t.address, a);
            }
        }
    } else if let Some(a) = addr {
        fact_text(ui, t.address, a);
    }
    if let Some(n) = d.node
        && !n.online
        && let Some(at) = n.last_seen_ms
    {
        if !version.is_empty() || addr.is_some() {
            ui.add_space(12.0);
        }
        fact_text(ui, t.last_seen, &i18n::settings_tabs::ago_in(loc, wall_ms(), at));
    }
    if let Some(n) = d.node {
        if d.can_manage_updates {
            mesh_ui::peer_update(ui, n, loc, mem, out);
        }
        ui.add_space(14.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(12.0, 8.0);
            if let Some(a) = mesh_ui::guest_chip(ui, salt, n, loc, m.ring_holder, mem) {
                act = Some(a);
            }
            let forget = Button::new(t.forget_device).icon(Icon::Delete).style(Style::Outlined)
                .size(Size::S).enabled(m.ring_holder).id_salt(("mesh-passport-forget", d.id));
            if ui.add(forget).clicked() {
                act = Some(Act::Forget);
            }
        });
        ui.add_space(4.0);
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
    let t = i18n::mesh_in(state.prefs.resolved_locale());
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
    ui.add_space(12.0);
}

/// A fact of the passport: its name above, what it is under it.
fn fact(ui: &mut Ui, label: &str, value: impl FnOnce(&mut Ui)) {
    let s = Theme::get(ui.ctx()).scheme;
    ui.label(TypeRole::LabelLarge.style().rich(label, s.on_surface_variant));
    ui.add_space(4.0);
    value(ui);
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
    mesh_ui::profile_label(p, i18n::Locale::Ru)
}

#[cfg(test)]
mod tests {
    use nikgob_view::{MeshPeerUpdate, MeshStorage};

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
        assert!(layout(3, vec2(684.0, 560.0)).is_some());
        assert!(layout(3, vec2(684.0, 540.0)).is_none());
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

    #[test]
    fn a_drop_snaps_only_to_a_free_home_and_otherwise_stays_in_bounds() {
        let size = vec2(1000.0, 600.0);
        let home = vec2(-240.0, 0.0);
        let others = [(vec2(240.0, 0.0), CARD_H)];
        let drop = |p| drop_at(p, home, &others, size, CARD_W, CARD_SHORT);
        assert_eq!(drop(home + vec2(20.0, 10.0)), None);
        assert_eq!(drop(vec2(-100.0, -180.0)), Some(vec2(-100.0, -180.0)));
        assert_eq!(drop(vec2(-900.0, 900.0)), Some(vec2(-380.0, 248.0)));
        let blocked = [(vec2(0.0, 0.0), CARD_H)];
        assert_eq!(drop_at(home, home, &blocked, size, CARD_W, CARD_SHORT), Some(vec2(-256.0, 0.0)));
    }

    #[test]
    fn dropping_near_a_neighbor_uses_the_nearest_free_edge_or_corner() {
        let size = vec2(1000.0, 600.0);
        let home = vec2(-320.0, 0.0);
        let neighbor = vec2(180.0, 0.0);
        let others = [(neighbor, CARD_H)];
        let drop = |p| drop_at(p, home, &others, size, CARD_W, CARD_SHORT).unwrap();
        let beside = drop(vec2(-60.0, 0.0));
        assert_eq!(beside, vec2(-76.0, 0.0));
        assert_eq!(neighbor.x - beside.x, CARD_W + CARD_GAP);
        assert_eq!(drop(vec2(180.0, 30.0)), vec2(180.0, 152.0));
        assert_eq!(drop(vec2(180.0, 160.0)), vec2(180.0, 160.0));
        let corner = [(neighbor, CARD_H), (vec2(-140.0, -140.0), CARD_SHORT)];
        let p = resolve_drop_pos(vec2(-70.0, -40.0), &corner, size, CARD_W, CARD_SHORT);
        assert_eq!(p, Some(vec2(-76.0, -20.0)));
    }

    #[test]
    fn opening_the_passport_separates_drops_and_keeps_the_pairing_slot_clear() {
        let heights = [CARD_SHORT, CARD_H, CARD_H];
        let mut previous = None;
        for width in [1100.0, 960.0, 840.0, 716.0, 716.0] {
            let size = vec2(width, 640.0);
            let (w, home) = layout(3, size).unwrap();
            let mut place = [vec2(-0.15 * width, 0.0), vec2(0.15 * width, 0.0), home[2]];
            separate_cards(&mut place, &heights, &home, size, w);
            assert_eq!(place[2], home[2], "the helper stays put");
            let field = Rect::from_center_size(Pos2::ZERO, size);
            let rects: Vec<_> = place.iter().zip(heights)
                .map(|(&p, h)| Rect::from_center_size(Pos2::ZERO + p, vec2(w, h)))
                .collect();
            for (i, &r) in rects.iter().enumerate() {
                assert!(field.contains_rect(r), "{width}: {r:?}");
                assert!(rects[..i].iter().all(|q| !q.intersects(r.expand(CARD_GAP - 0.01))), "{width}: {rects:?}");
            }
            if width == 716.0 {
                assert_eq!(*previous.get_or_insert(place), place);
            }
        }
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
        assert_eq!(speed_text(i18n::Locale::Ru, v), "10,0 МиБ/с");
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

    #[test]
    fn paused_card_uses_a_calm_icon_and_localized_status_line() {
        assert_eq!(paused_icon(), Icon::MusicNote);
        assert_ne!(paused_icon(), Icon::Pause);
        assert_eq!(playing_subtitle(i18n::Locale::Ru, "СЕРЕГА ПИРАТ", true), "На паузе · СЕРЕГА ПИРАТ");
        assert_eq!(playing_subtitle(i18n::Locale::Ru, "", true), "На паузе");
        assert_eq!(playing_subtitle(i18n::Locale::En, "Artist", true), "Paused · Artist");
        assert_eq!(playing_subtitle(i18n::Locale::En, "Artist", false), "Artist");

        for (language, status) in [
            (i18n::LangPref::Ru, "На паузе · A"),
            (i18n::LangPref::En, "Paused · A"),
        ] {
            let mut state = card_state();
            state.prefs.language = language;
            state.mesh.nodes[0].playing = Some(nikgob_view::MeshPlaying {
                title: "Песня на паузе".into(),
                artists: vec!["A".into()],
                paused: true,
                duration_ms: Some(120_000),
                ..Default::default()
            });
            let mut hub = Hub::new(NARROW);
            let shapes = hub.settled(&state);
            assert!(text_rect(&shapes, status).is_some());
            assert!(text_rect(&shapes, "Песня на паузе").is_some());
        }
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

    type Shapes = Vec<egui::epaint::ClippedShape>;

    fn text_rect(shapes: &[egui::epaint::ClippedShape], label: &str) -> Option<Rect> {
        shapes.iter().find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.text() == label => Some(t.galley.rect.translate(t.pos.to_vec2())),
            _ => None,
        })
    }

    struct Hub {
        ctx: egui::Context,
        pages: PageState,
        out: Vec<Command>,
        width: f32,
        time: f64,
        card_rects: HashMap<String, Rect>,
    }

    impl Hub {
        fn new(width: f32) -> Self {
            let ctx = egui::Context::default();
            let mut fonts = egui::FontDefinitions::default();
            crate::typography::install_fonts(&mut fonts);
            ctx.set_fonts(fonts);
            crate::icons::install(&ctx);
            Theme::default().install(&ctx);
            Self { ctx, pages: PageState::default(), out: Vec::new(), width, time: 0.0, card_rects: HashMap::new() }
        }

        fn frame(&mut self, state: &ViewState, events: Vec<egui::Event>) -> Shapes {
            self.time += 0.2;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(self.width, 900.0))),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            let done = self.ctx.run_ui(input, |ui| {
                let _ = show(ui, state, 80.0, &mut self.pages, &mut self.out);
            });
            done.shapes
        }

        fn click(&mut self, state: &ViewState, pos: Pos2) {
            self.frame(state, vec![egui::Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                let event = egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                };
                self.frame(state, vec![event]);
            }
        }

        fn settled(&mut self, state: &ViewState) -> Shapes {
            for _ in 0..7 {
                self.frame(state, vec![]);
            }
            self.frame(state, vec![])
        }

        // Use a known card area and sample motion between the usual 200 ms frames.
        // Capture card rects inside the pass before `end_pass` swaps `this_pass`
        // and `prev_pass` (calling `ctx.read_response` after `run_ui` reads the
        // previous frame's `this_pass`).
        fn step_cards(&mut self, state: &ViewState) -> Rect {
            self.step_cards_at_height(state, 760.0)
        }

        fn step_cards_at_height(&mut self, state: &ViewState, height: f32) -> Rect {
            self.time += 0.02;
            let area = Rect::from_min_size(Pos2::ZERO, vec2(self.width, height));
            let input = egui::RawInput { screen_rect: Some(area), time: Some(self.time), ..Default::default() };
            let devs = devices(state, 0);
            let mut card_rects = HashMap::new();
            let _ = self.ctx.run_ui(input, |ui| {
                if self.width < NARROW {
                    column(ui, area, state, &devs, &mut self.pages.mesh, &mut self.out);
                } else {
                    map(ui, area, state, &devs, &mut self.pages.mesh, &mut self.out);
                }
                for d in &devs {
                    if let Some(r) = ui.ctx().read_response(egui::Id::new(("mesh-map-card", d.id))) {
                        card_rects.insert(d.id.to_owned(), r.rect);
                    }
                }
            });
            self.card_rects = card_rects;
            area
        }

        fn card_rect(&self, id: &str) -> Rect {
            *self.card_rects.get(id).expect("device card")
        }
    }

    fn card_state() -> ViewState {
        let mut state = ViewState::default();
        state.mesh.paired = true;
        state.mesh.this.name = "This PC".into();
        state.mesh.nodes = vec![
            MeshNodeView { id: "pi".into(), name: "Raspberry Pi".into(), kind: MeshKind::Pi, online: true, ..Default::default() },
            MeshNodeView { id: "tv".into(), name: "LG webOS".into(), kind: MeshKind::Tv, online: true, ..Default::default() },
        ];
        state
    }

    fn update_state(status: MeshPeerUpdateStatus) -> ViewState {
        let mut state = card_state();
        state.prefs.language = i18n::LangPref::Ru;
        state.mesh.nodes.truncate(1);
        let pi = &mut state.mesh.nodes[0];
        pi.version = Some("0.2.4".into());
        pi.addr = Some("192.168.1.2".into());
        pi.update = Some(MeshPeerUpdate { can_update: true, auto_update: false, status });
        state
    }

    fn update_hub() -> Hub {
        let mut hub = Hub::new(1400.0);
        hub.pages.mesh.map.select("pi".into());
        hub
    }

    #[test]
    fn version_fact_fits_beside_the_address_or_stacks_above_it() {
        let ctx = Hub::new(320.0).ctx;
        for (status, version) in [
            (MeshPeerUpdateStatus::Idle, "v0.2.4"),
            (MeshPeerUpdateStatus::Available { version: "v0.2.9".into() }, "v0.2.4 → v0.2.9"),
        ] {
            let state = update_state(status);
            let devs = devices(&state, 0);
            for width in [320.0, 216.0] {
                let input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 800.0))),
                    ..Default::default()
                };
                let shapes = ctx.run_ui(input, |ui| {
                    passport(ui, &state, &devs[1], &mut MeshUi::default(), &mut vec![]);
                }).shapes;
                let value = shapes.iter().find_map(|s| match &s.shape {
                    egui::Shape::Text(txt) if txt.galley.text() == version => {
                        assert!(!txt.galley.elided);
                        assert_eq!(txt.galley.rows.len(), 1);
                        Some(txt.galley.rect.translate(txt.pos.to_vec2()))
                    }
                    _ => None,
                }).unwrap();
                let address = text_rect(&shapes, "192.168.1.2").unwrap();
                if width == 320.0 {
                    assert!(value.right() + 11.5 <= address.left());
                    assert!((value.top() - address.top()).abs() < 1.0);
                } else {
                    assert!(value.bottom() < address.top());
                }
            }
        }
    }

    #[test]
    fn card_reserves_room_for_both_marks_and_prioritizes_storage_warnings() {
        let mut state = update_state(MeshPeerUpdateStatus::Downloading { version: "0.2.9".into(), percent: Some(200) });
        state.mesh.nodes[0].scope = MeshScope::Guest;
        state.mesh.nodes[0].storage = Some(MeshStorage { used: 10 << 30, free: 90 << 30 });
        let loc = state.prefs.resolved_locale();
        let ctx = Hub::new(CARD_W).ctx;
        let draw = |state: &ViewState, width| {
            let devs = devices(state, 0);
            let rect = Rect::from_min_size(Pos2::ZERO, vec2(width, CARD_SHORT));
            let input = egui::RawInput { screen_rect: Some(rect), ..Default::default() };
            ctx.run_ui(input, |ui| {
                card(ui, rect, &devs[1], loc, false, false, false);
            }).shapes
        };
        let shapes = draw(&state, CARD_W);
        let title = text_rect(&shapes, &state.mesh.nodes[0].name).unwrap();
        let progress = text_rect(&shapes, "100%").unwrap();
        let guest = text_rect(&shapes, i18n::mesh_in(loc).guest).unwrap();
        assert!(title.right() < progress.left() - 20.0 && progress.right() < guest.left());
        let installed = text_rect(&shapes, "v0.2.4").unwrap();
        let storage = text_rect(&shapes, &nikgob_view::size_in(loc, 10 << 30)).unwrap();
        assert!(storage.right() + 7.5 <= installed.left());
        assert_eq!(storage.bottom(), installed.bottom());
        state.mesh.nodes[0].scope = MeshScope::Owner;
        state.mesh.nodes[0].update = None;
        assert!(text_rect(&draw(&state, 124.0), "v0.2.4").is_none());
        state.mesh.nodes[0].storage.as_mut().unwrap().free = 1 << 30;
        let warning = mesh_ui::storage_line_in(loc, &state.mesh.nodes[0]).unwrap().0;
        let shapes = draw(&state, CARD_W);
        assert!(text_rect(&shapes, "v0.2.4").is_none());
        assert!(text_rect(&shapes, &warning).is_some());
    }

    #[test]
    fn peer_update_badges_and_passport_actions_follow_the_live_status() {
        use MeshPeerUpdateStatus::*;
        let mut hub = update_hub();
        for language in [i18n::LangPref::Ru, i18n::LangPref::En] {
            let mut state = update_state(Idle);
            state.prefs.language = language;
            let loc = state.prefs.resolved_locale();
            let t = i18n::mesh_in(loc);
            let u = i18n::update_in(loc);
            let check = || (u.check_now_btn, Command::MeshCheckPeerUpdate("pi".into()));
            let install = |label| (label, Command::MeshInstallPeerUpdate("pi".into()));
            let version = || "0.2.9".to_owned();
            for (status, badge, summary, action) in [
                (Idle, None, None, Some(check())),
                (Unknown, None, None, Some(check())),
                (UpToDate, None, Some(u.up_to_date.to_owned()), Some(check())),
                (Checking, None, Some(u.checking.to_owned()), None),
                (
                    Available { version: version() },
                    Some((Icon::Download, "v0.2.9")),
                    Some(format!("{} · v0.2.9", t.peer_update_available)),
                    Some(install(u.download_btn)),
                ),
                (
                    Downloading { version: version(), percent: Some(42) },
                    Some((Icon::Download, "42%")),
                    Some(i18n::mesh::fmt_peer_downloading_in(loc, Some(42))),
                    None,
                ),
                (
                    Downloading { version: version(), percent: None },
                    Some((Icon::Download, "…")),
                    Some(i18n::mesh::fmt_peer_downloading_in(loc, None)),
                    None,
                ),
                (
                    Deferred { version: version() },
                    Some((Icon::HourglassEmpty, "v0.2.9")),
                    Some(format!("{} · v0.2.9", t.peer_update_deferred)),
                    Some(install(t.peer_update_install_now)),
                ),
                (
                    Installing { version: version() },
                    Some((Icon::Sync, "…")),
                    Some(format!("{} · v0.2.9", t.peer_update_restarting)),
                    None,
                ),
                (
                    Error { message: "  E1  ".into() },
                    Some((Icon::Error, "")),
                    Some("E1".into()),
                    Some((u.retry_btn, Command::MeshCheckPeerUpdate("pi".into()))),
                ),
            ] {
                state.mesh.nodes[0].update.as_mut().unwrap().status = status;
                let shapes = hub.settled(&state);
                let devs = devices(&state, 0);
                assert_eq!(update_badge(&devs[1]), badge.map(|(icon, text)| (icon, text.to_owned())));
                if let Some((_, text)) = badge && !text.is_empty() {
                    let pill = text_rect(&shapes, text).expect("card badge");
                    assert!(pill.right() < hub.width - PANE_W);
                    assert!(pill.bottom() < text_rect(&shapes, "v0.2.4").unwrap().top());
                }
                let target = badge.is_some_and(|(icon, _)| icon != Icon::Error);
                assert_eq!(text_rect(&shapes, "v0.2.4 → v0.2.9").is_some(), target);
                for label in [t.peer_update_section, t.peer_auto_update, t.peer_auto_update_note] {
                    assert!(text_rect(&shapes, label).is_some(), "{label}");
                }
                if let Some(summary) = summary {
                    assert!(text_rect(&shapes, &summary).is_some(), "{summary}");
                }
                // In English the heading and the install button both read “Update”.
                let heading = text_rect(&shapes, t.peer_update_section).unwrap();
                let mut actions = shapes.iter().filter_map(|s| match &s.shape {
                    egui::Shape::Text(txt) if txt.pos.y >= heading.bottom()
                        && [u.check_now_btn, u.download_btn, t.peer_update_install_now, u.retry_btn].contains(&txt.galley.text()) =>
                    {
                        assert!(!txt.galley.elided);
                        Some((txt.galley.text(), txt.galley.rect.translate(txt.pos.to_vec2()).center()))
                    }
                    _ => None,
                });
                if let Some((label, cmd)) = action {
                    let (actual, pos) = actions.next().expect("passport update button");
                    assert_eq!(actual, label);
                    hub.out.clear();
                    hub.click(&state, pos);
                    assert_eq!(hub.out, [cmd]);
                }
                assert!(actions.next().is_none(), "unexpected update action");
            }
        }
    }

    #[test]
    fn dismissing_an_error_restores_check_and_a_new_error_is_visible() {
        use MeshPeerUpdateStatus::*;
        let mut hub = update_hub();
        let mut state = update_state(Error { message: "  ".into() });
        let u = i18n::update_in(state.prefs.resolved_locale());
        let shapes = hub.settled(&state);
        let error = text_rect(&shapes, u.failed_prefix).unwrap();
        let close = hub.ctx.interactive_rects_last_pass().into_iter().find(|r| {
            r.left() > error.right() && (r.center().y - error.center().y).abs() < 12.0 && r.width() <= 48.0
        }).expect("error dismiss button");
        hub.click(&state, close.center());
        assert!(hub.out.is_empty());
        let shapes = hub.settled(&state);
        assert!(text_rect(&shapes, u.failed_prefix).is_none());
        assert!(text_rect(&shapes, u.retry_btn).is_none());
        hub.click(&state, text_rect(&shapes, u.check_now_btn).unwrap().center());
        assert_eq!(hub.out, [Command::MeshCheckPeerUpdate("pi".into())]);
        assert!(text_rect(&hub.settled(&state), u.retry_btn).is_some());
        hub.click(&state, close.center());
        state.mesh.nodes[0].update.as_mut().unwrap().status = Error { message: "E2".into() };
        assert!(text_rect(&hub.settled(&state), "E2").is_some());
    }

    #[test]
    fn auto_update_is_optimistic_for_an_owner_without_the_ring_key_and_disabled_offline() {
        let mut state = update_state(MeshPeerUpdateStatus::Idle);
        assert!(!state.mesh.ring_holder);
        let mut hub = update_hub();
        let loc = state.prefs.resolved_locale();
        let t = i18n::mesh_in(loc);
        let shapes = hub.settled(&state);
        let title = text_rect(&shapes, t.peer_auto_update).unwrap();
        let switch = hub.ctx.interactive_rects_last_pass().into_iter().find(|r| {
            r.left() > title.right() && r.width() == crate::components::switch::TRACK_WIDTH && r.contains(pos2(r.center().x, title.bottom()))
        }).expect("auto-update switch");
        let offset = switch.center() - title.min;
        for enabled in [true, false] {
            hub.out.clear();
            hub.click(&state, switch.center());
            assert_eq!(hub.out, [Command::MeshSetPeerAutoUpdate { node_id: "pi".into(), enabled }]);
        }
        state.mesh.nodes[0].online = false;
        let shapes = hub.settled(&state);
        assert!(text_rect(&shapes, t.peer_update_offline).is_some());
        assert!(text_rect(&shapes, i18n::update_in(loc).check_now_btn).is_none());
        hub.out.clear();
        hub.click(&state, text_rect(&shapes, t.peer_auto_update).unwrap().min + offset);
        assert!(hub.out.is_empty());
    }

    #[test]
    fn unsupported_daemons_and_guest_viewers_have_no_remote_actions() {
        let mut hub = update_hub();
        let mut state = update_state(MeshPeerUpdateStatus::Available { version: "0.2.9".into() });
        let loc = state.prefs.resolved_locale();
        let t = i18n::mesh_in(loc);
        let u = i18n::update_in(loc);
        let quiet = |hub: &mut Hub, state: &ViewState, legacy| {
            let shapes = hub.settled(state);
            assert_eq!(update_badge(&devices(state, 0)[1]), None);
            for label in [t.peer_update_section, t.peer_auto_update, u.download_btn, u.check_now_btn, "v0.2.4 → v0.2.9"] {
                assert!(text_rect(&shapes, label).is_none(), "{label}");
            }
            assert_eq!(text_rect(&shapes, t.peer_legacy_update_note).is_some(), legacy);
            shapes
        };
        state.mesh.my_scope = MeshScope::Guest;
        let guest = quiet(&mut hub, &state, false);
        assert!(text_rect(&guest, "v0.2.9").is_none());
        state.mesh.nodes[0].update = None;
        quiet(&mut hub, &state, false);
        state.mesh.my_scope = MeshScope::Owner;
        let legacy = quiet(&mut hub, &state, true);
        assert!(text_rect(&legacy, "v0.2.4").is_some());
        state.mesh.nodes[0].version = Some("0.2.9-rc.1".into());
        quiet(&mut hub, &state, true);
        state.mesh.nodes[0].update = Some(MeshPeerUpdate::default());
        quiet(&mut hub, &state, false);
        state.mesh.nodes[0].version = Some("v0.2.9".into());
        quiet(&mut hub, &state, false);
        // Non-daemon peers never surface daemon update controls even if can_update is set.
        state.mesh.nodes[0].version = Some("0.2.4".into());
        state.mesh.nodes[0].update = Some(MeshPeerUpdate {
            can_update: true,
            auto_update: true,
            status: MeshPeerUpdateStatus::Available { version: "0.2.9".into() },
        });
        for kind in [MeshKind::Pc, MeshKind::Phone, MeshKind::Tv] {
            state.mesh.nodes[0].kind = kind;
            let shapes = quiet(&mut hub, &state, false);
            assert!(text_rect(&shapes, "v0.2.4").is_some(), "{kind:?}");
            assert!(text_rect(&shapes, "v0.2.9").is_none(), "{kind:?}");
        }
    }

    #[test]
    fn opening_and_closing_passport_moves_sibling_cards_smoothly_without_jumps() {
        for (width, n) in [(1100.0, 3), (1040.0, 2)] {
            let mut state = card_state();
            state.mesh.nodes.truncate(n - 1);
            let ids = &["", "pi", "tv"][..n];
            let mut hub = Hub::new(width);
            let area = hub.step_cards(&state);
            let mut centres: Vec<_> = ids.iter().map(|id| hub.card_rect(id).center()).collect();
            let mut turned = false;
            let mut pane = 0.0;
            for open in [true, false] {
                if open {
                    hub.pages.mesh.map.select("pi".into());
                } else {
                    assert!(hub.pages.mesh.map.close());
                }
                for frame in 0..75 {
                    hub.step_cards(&state);
                    let k = anim::peek_f32(&hub.ctx, egui::Id::new("mesh-map-pane")).unwrap();
                    assert!(if open { k >= pane } else { k <= pane });
                    pane = k;
                    let field = field_of(mat_of(area, k));
                    let now_turned = hub.pages.mesh.map.prev_turned.unwrap();
                    if open && frame == 0 {
                        assert_eq!(now_turned, n == 3);
                    }
                    let (_, home) = layout(n, field.size()).unwrap();
                    for (i, (id, prev)) in ids.iter().zip(&mut centres).enumerate() {
                        let r = hub.card_rect(id);
                        assert!(field.expand(0.01).contains_rect(r), "{id} {frame}: {r:?} outside {field:?}");
                        let step = (r.center() - *prev).length();
                        assert!(step < CARD_H, "{id} jumped {step} on frame {frame}");
                        if now_turned != turned {
                            assert!(step < 0.01, "{id} moved {step} on the turn");
                        }
                        if n == 3 && i > 0 {
                            assert!(!r.intersects(hub.card_rect("")), "{id} crossed the hub on frame {frame}");
                        }
                        if n == 2 {
                            assert!((r.center().y - field.center().y).abs() < 0.01);
                            assert!((r.center().x - field.center().x - home[i].x).abs() < 0.01, "{id} lagged on frame {frame}");
                        }
                        *prev = r.center();
                    }
                    turned = now_turned;
                }
                assert_eq!(pane, if open { 1.0 } else { 0.0 });
                let field = field_of(mat_of(area, pane));
                let (_, home) = layout(n, field.size()).unwrap();
                for (&centre, slot) in centres.iter().zip(home) {
                    assert!((centre - (field.center() + slot)).length() < 0.01);
                }
            }
        }
    }

    #[test]
    fn fallback_discards_old_drops_and_returns_home_on_the_spring() {
        let mut state = card_state();
        state.mesh.nodes.truncate(1);
        let mut hub = Hub::new(NARROW);
        let area = hub.step_cards_at_height(&state, 300.0);
        let home = hub.card_rect("").center();
        hub.pages.mesh.map.dropped.insert(String::new(), vec2(-0.28, 0.0));
        hub.pages.mesh.map.dropped.insert("pi".into(), vec2(0.28, 0.0));
        for _ in 0..75 {
            hub.step_cards_at_height(&state, area.height());
        }
        let dropped = hub.card_rect("").center();
        assert!((home - dropped).length() > 30.0);
        // A first card in the middle blocks both free edges on this short mat.
        hub.pages.mesh.map.dropped.insert(String::new(), Vec2::ZERO);
        hub.step_cards_at_height(&state, area.height());
        assert!(hub.pages.mesh.map.dropped.is_empty());
        assert!((dropped - hub.card_rect("").center()).length() < 0.01);
        for _ in 0..75 {
            hub.step_cards_at_height(&state, area.height());
        }
        assert!((home - hub.card_rect("").center()).length() < 0.01);
        hub.width = 920.0;
        hub.step_cards_at_height(&state, area.height());
        assert!((home - hub.card_rect("").center()).length() < 0.01);
        for _ in 0..75 {
            hub.step_cards_at_height(&state, area.height());
        }
        assert!(hub.card_rect("").center().x > home.x + 8.0);
        assert!(hub.pages.mesh.map.dropped.is_empty());
    }

    #[test]
    fn key_banner_moves_cards_smoothly_and_disables_repeat_requests() {
        let mut state = card_state();
        state.mesh.nodes.truncate(1);
        state.prefs.language = i18n::LangPref::En;
        state.mesh.enabled = true;
        state.mesh.running = true;
        state.mesh.outdated_holders.push("Studio PC".into());
        let loc = state.prefs.resolved_locale();
        let t = i18n::mesh_in(loc);
        let mut hub = Hub::new(1040.0);
        hub.settled(&state);
        let old = hub.pages.mesh.map.prev_screen["pi"];
        state.mesh.awaiting_ring_key = true;
        let shapes = hub.frame(&state, vec![]);
        assert!((hub.pages.mesh.map.prev_screen["pi"] - old).length() < 0.01);
        let update = i18n::mesh::fmt_ring_key_holder_outdated_in(loc, "Studio PC");
        assert!(text_rect(&shapes, &update).is_some());
        let shapes = hub.settled(&state);
        assert!(hub.pages.mesh.map.prev_screen["pi"].y > old.y + 8.0);
        hub.click(&state, text_rect(&shapes, t.sync_ring_key_btn).unwrap().center());
        assert_eq!(hub.out, [Command::MeshSyncRingKey]);
        hub.out.clear();
        state.mesh.ring_key_sync_busy = true;
        let shapes = hub.settled(&state);
        let status = text_rect(&shapes, t.ring_key_sync_requested).unwrap();
        let button = text_rect(&shapes, t.sync_ring_key_btn).unwrap();
        assert!(status.right() < button.left());
        hub.click(&state, button.center());
        assert!(hub.out.is_empty());
        let with_banner = hub.pages.mesh.map.prev_screen["pi"];
        state.mesh.awaiting_ring_key = false;
        hub.frame(&state, vec![]);
        assert!((hub.pages.mesh.map.prev_screen["pi"] - with_banner).length() < 0.01);
        hub.settled(&state);
        assert!((hub.pages.mesh.map.prev_screen["pi"] - old).length() < 0.01);
    }

    #[test]
    fn unpaired_hint_wraps_above_the_action_in_the_selected_language() {
        let mut state = ViewState::default();
        state.mesh.enabled = true;
        state.mesh.running = true;
        assert_eq!(pairing_help_height(&state.mesh), 140.0);
        for language in [i18n::LangPref::Ru, i18n::LangPref::En] {
            state.prefs.language = language;
            let t = i18n::mesh_in(state.prefs.resolved_locale());
            for width in [NARROW, 280.0] {
                let mut hub = Hub::new(width);
                let shapes = hub.settled(&state);
                let hint = text_rect(&shapes, t.qr_join_have_invite).unwrap();
                let add = text_rect(&shapes, t.add_device).unwrap();
                assert!(hint.bottom() + 8.0 <= add.center().y - Size::S.height() * 0.5);
                assert!(add.center().y + Size::S.height() * 0.5 < hint.top() + pairing_help_height(&state.mesh));
            }
        }
    }

    #[test]
    fn card_height_collapse_and_expand_are_monotonic_for_siblings_in_map_and_column() {
        for width in [1200.0, 500.0] {
            let mut state = card_state();
            state.mesh.nodes[0].playing = Some(nikgob_view::MeshPlaying::default());
            let mut hub = Hub::new(width);
            for _ in 0..4 {
                hub.step_cards(&state);
            }
            // The playing card also has a decorative scale. Check its layout height.
            let height_id = egui::Id::new(("mesh-map-card-h", "pi"));
            let mut h = anim::peek_f32(&hub.ctx, height_id).unwrap();
            assert_eq!(h, CARD_H);
            let mut tv = hub.card_rect("tv");
            for expand in [false, true] {
                state.mesh.nodes[0].playing = expand.then(nikgob_view::MeshPlaying::default);
                let start_y = tv.center().y;
                let direction = if expand { 1.0 } else { -1.0 };
                for _ in 0..75 {
                    hub.step_cards(&state);
                    let next_h = anim::peek_f32(&hub.ctx, height_id).unwrap();
                    assert!((CARD_SHORT..=CARD_H).contains(&next_h));
                    assert!((next_h - h) * direction >= 0.0);
                    h = next_h;
                    let next_tv = hub.card_rect("tv");
                    if width < NARROW {
                        assert!((next_tv.center().y - tv.center().y) * direction >= -0.001);
                    } else {
                        assert_eq!(next_tv, tv);
                    }
                    tv = next_tv;
                }
                assert_eq!(h, if expand { CARD_H } else { CARD_SHORT });
                if width < NARROW {
                    assert!(((tv.center().y - start_y) * direction - (CARD_H - CARD_SHORT)).abs() < 0.01);
                }
            }
        }
    }

    #[test]
    fn passport_keeps_the_header_pinned_and_forget_reachable_on_short_windows() {
        let ctx = Hub::new(320.0).ctx;
        let mut state = ViewState::default();
        state.mesh.paired = true;
        state.mesh.ring_holder = true;
        state.mesh.nodes.push(MeshNodeView {
            id: "phone".into(), name: "Phone".into(), online: true,
            version: Some("1.2.3".into()), addr: Some("192.168.0.10:47210".into()),
            storage: Some(MeshStorage { used: 10 << 30, free: 90 << 30 }),
            playing: Some(nikgob_view::MeshPlaying {
                title: "Song".into(), artists: vec!["Artist".into()], duration_ms: Some(180_000),
                ..Default::default()
            }),
            ..Default::default()
        });
        let devs = devices(&state, 0);
        let d = &devs[1];
        let draw = |height| {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(320.0, height))),
                ..Default::default()
            };
            let mut id = None;
            let frame = ctx.run_ui(input, |ui| {
                id = Some(passport(ui, &state, d, &mut MeshUi::default(), &mut Vec::new()));
            });
            (frame.shapes, id.unwrap())
        };
        let check_button = |shapes: &Shapes, height| {
            let label = text_rect(shapes, i18n::mesh_in(state.prefs.resolved_locale()).forget_device).expect("Forget device");
            let half = Size::S.height() * 0.5;
            assert!(label.center().y + half <= height && label.center().y - half > PASSPORT_HEAD);
        };
        check_button(&draw(560.0).0, 560.0);
        let (top, id) = draw(240.0);
        let header = text_rect(&top, &d.name).unwrap();
        let mut scroll = egui::containers::scroll_area::State::load(&ctx, id).unwrap();
        scroll.offset.y = 1000.0;
        scroll.store(&ctx, id);
        draw(240.0); // ScrollArea clamps the offset at the end of the pass.
        let (bottom, _) = draw(240.0);
        assert_eq!(text_rect(&bottom, &d.name), Some(header));
        check_button(&bottom, 240.0);
    }

    #[test]
    fn unpaired_code_stands_beside_or_below_this_computer_until_pairing() {
        let mut state = ViewState::default();
        state.mesh.enabled = true;
        state.mesh.running = true;
        state.mesh.code = Some("042917".into());
        state.mesh.this.name = "Studio PC".into();
        for width in [1400.0, 360.0] {
            let mut hub = Hub::new(width);
            let shapes = hub.frame(&state, vec![]);
            let pc = text_rect(&shapes, "Studio PC").unwrap();
            let code = text_rect(&shapes, "042 917").unwrap();
            let hint = text_rect(&shapes, i18n::mesh_in(state.prefs.resolved_locale()).this_device_code_hint).unwrap();
            let add = text_rect(&shapes, i18n::mesh_in(state.prefs.resolved_locale()).add_device).unwrap();
            if width >= NARROW {
                assert!(pc.right() < code.left());
            } else {
                assert!(pc.bottom() < code.top());
            }
            assert!(code.bottom() <= hint.top() && hint.bottom() <= add.top());
            assert!(!hub.pages.mesh.map.is_open());
            assert!(hub.out.is_empty());
            hub.click(&state, add.center());
            assert!(add_device::is_open(&hub.pages.mesh.add));
            assert!(!hub.pages.mesh.map.is_open());
        }
        state.mesh.paired = true;
        let shapes = Hub::new(1100.0).frame(&state, vec![]);
        assert!(text_rect(&shapes, "042 917").is_none());
    }

    #[test]
    fn settings_gear_opens_cloud_backup_without_selecting_a_device() {
        let state = ViewState::default();
        let mut hub = Hub::new(1100.0);
        let shapes = hub.frame(&state, vec![]);
        assert_eq!(title(), i18n::nav().mesh);
        let heading = text_rect(&shapes, title()).unwrap();
        assert!(!hub.pages.mesh.has_overlay());
        let gear = pos2(hub.width - Size::S.height() * 0.5, heading.center().y);
        hub.click(&state, gear);
        let shapes = hub.settled(&state);
        let t = i18n::mesh_in(state.prefs.resolved_locale());
        assert!(text_rect(&shapes, t.mesh_settings_title).is_some());
        assert!(!hub.pages.mesh.map.is_open());
        hub.click(&state, text_rect(&shapes, t.cloud_backup_link).unwrap().center());
        assert_eq!(hub.pages.pending_nav, Some(Route::Settings));
        assert_eq!(hub.pages.focus_setting, Some(super::super::SettingId::CloudBackupEnabled));
        assert!(!hub.pages.mesh.take_open_cloud_backup());
    }

    fn token(id: &str, name: &str, actor: ApiActor, revoked: bool) -> ApiTokenView {
        ApiTokenView {
            id: id.into(),
            name: name.into(),
            preset: Default::default(),
            actor,
            created_ms: 0,
            last_used_ms: None,
            revoked,
            hash: String::new(),
        }
    }

    #[test]
    fn only_a_live_guest_can_be_disconnected_in_the_foot_or_overflow_menu() {
        let mut state = ViewState::default();
        let tv = "Living room television";
        state.mesh.paired = true;
        state.api.tokens = vec![
            token("owner", "Owner token", ApiActor::Owner, false),
            token("old", "Old guest", ApiActor::Guest, true),
            token("mcp_guest", &nikgob_view::mcp_token_name("Claude Desktop"), ApiActor::Guest, false),
            token("guest", tv, ApiActor::Guest, false),
        ];
        for width in [1200.0, 304.0] {
            let mut hub = Hub::new(width);
            let mut shapes = hub.frame(&state, vec![]);
            if width < NARROW {
                let more = text_rect(&shapes, "+1").expect("one hidden TV");
                let add = text_rect(&shapes, i18n::mesh_in(state.prefs.resolved_locale()).add_device).unwrap();
                assert!(!more.intersects(add));
                hub.click(&state, more.center());
                shapes = hub.settled(&state);
            }
            assert!(text_rect(&shapes, "Owner token").is_none());
            assert!(text_rect(&shapes, "Old guest").is_none());
            assert!(text_rect(&shapes, "MCP: Claude Desktop").is_none());
            let name = text_rect(&shapes, tv).unwrap();
            assert!(hub.out.is_empty());
            let close = name.right_center() + vec2(8.0 + Size::Xs.height() * 0.5, 0.0);
            hub.click(&state, close);
            assert_eq!(hub.out, [Command::ApiRevokeToken("guest".into())]);
            assert!(!hub.pages.mesh.map.is_open());
        }
    }

    #[test]
    fn offline_guest_and_nearby_actions_are_separate_from_add_device() {
        let mut state = ViewState::default();
        state.mesh.enabled = true;
        state.mesh.running = true;
        state.mesh.paired = true;
        state.mesh.ring_holder = true;
        state.mesh.nodes.push(MeshNodeView { id: "away".into(), name: "Away".into(), ..Default::default() });
        state.api.tokens.push(token("tv", "OLED", ApiActor::Guest, false));
        state.mesh.nearby.push(MeshNearbyView { id: "phone".into(), name: "Mobile".into(), ..Default::default() });
        let mut hub = Hub::new(1400.0);
        let shapes = hub.frame(&state, vec![]);
        let away = text_rect(&shapes, "Away").unwrap();
        let tv = text_rect(&shapes, "OLED").unwrap();
        let nearby = text_rect(&shapes, "Mobile").unwrap();
        let connect = text_rect(&shapes, i18n::mesh_in(state.prefs.resolved_locale()).connect).unwrap();
        let add = text_rect(&shapes, i18n::mesh_in(state.prefs.resolved_locale()).add_device).unwrap();
        assert!(away.right() < tv.left() && tv.right() < nearby.left());
        assert!(nearby.right() < connect.left() && connect.right() < add.left());
        hub.click(&state, tv.center());
        assert!(hub.out.is_empty());
        hub.click(&state, away.center());
        assert_eq!(hub.pages.mesh.map.selected.as_deref(), Some("away"));
        let shapes = hub.settled(&state);
        hub.click(&state, text_rect(&shapes, i18n::mesh_in(state.prefs.resolved_locale()).connect).unwrap().center());
        assert!(hub.pages.mesh.pair.open);
        assert!(!add_device::is_open(&hub.pages.mesh.add));
    }

    /// The page draws on a wide and on a narrow window and sends nothing by
    /// drawing.
    #[test]
    fn the_page_draws_wide_and_narrow() {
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
        let mut hub = Hub::new(1400.0);
        hub.pages.mesh.map.select("pi".into());
        for w in [1400.0, 1400.0, 500.0, 500.0] {
            hub.width = w;
            hub.frame(&state, vec![]);
        }
        assert!(hub.out.is_empty(), "{:?}", hub.out);
    }

    #[test]
    fn network_map_has_no_standalone_tv_button_and_add_device_opens_unified_modal() {
        let mut state = ViewState::default();
        state.prefs.language = i18n::LangPref::Ru;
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
        let mut hub = Hub::new(1400.0);
        let shapes = hub.frame(&state, vec![]);
        let t = i18n::mesh_in(state.prefs.resolved_locale());
        assert!(text_rect(&shapes, t.connect_tv).is_none());
        assert!(text_rect(&shapes, t.tv_connect_by_code).is_none());
        let add = text_rect(&shapes, t.add_device).expect("Add device button in Mesh footer");
        hub.click(&state, add.center());
        assert!(add_device::is_open(&hub.pages.mesh.add));

        let shapes = hub.settled(&state);
        assert!(text_rect(&shapes, t.tv_connect_by_code).is_none());
        let install = text_rect(&shapes, t.install_other_devices).expect("install action");
        let tv = hub.ctx.interactive_rects_last_pass().into_iter().find(|r| {
            r.left() > install.right() && (r.center().y - install.center().y).abs() < 3.0
                && r.width() <= 48.0 && r.height() <= 48.0
        }).expect("compact TV button beside Install");
        hub.out.clear();
        hub.click(&state, tv.center());
        assert!(hub.out.contains(&Command::MeshCancelInvite));
        assert!(text_rect(&hub.settled(&state), t.connect_tv).is_some());
    }
}
