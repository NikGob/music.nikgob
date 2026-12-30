//! Shared Mesh device controls, status graphics and dialogs.

use std::f32::consts::TAU;
use std::sync::Arc;

use egui::{Color32, Pos2, Rect, Sense, Stroke, Ui, pos2, vec2};
use nikgob_core::i18n;
use nikgob_core::i18n::mesh::{fmt_peer_downloading_in, fmt_version_tag};
use nikgob_shapes::MaterialShape;
use nikgob_view::{
    Command, FAVORITES_CAP_DEFAULT, FAVORITES_CAP_MAX_GB, FAVORITES_CAP_MIN_GB, KeepMasters, LIKED_PLAYLIST, MeshKind, MeshNodeView, MeshPairing, MeshPairingError,
    MeshPeerUpdate, MeshPeerUpdateStatus, MeshPendingKind, MeshPins, MeshTransfer, PendingMeshJoin,
    MeshProfile, MeshScope, MeshView, PlaylistId, StorageView, ViewState, free_in, size_in,
};

use crate::{
    Icon, Theme, TypeRole,
    components::{
        Button, Checkbox, ConnectedGroup, Dialog, DialogAction, Divider, Equalizer, FilterChip,
        IconButton, LoadingIndicator, Menu, MenuItem, Size, Slider, Style, Switch, TextField, anim,
        wavy_progress, wavy_progress_indeterminate,
    },
    tokens::state,
};

const GB: u64 = 1 << 30;
/// Free space under this on a device that stores music is a blocker.
pub(crate) const LOW_FREE: u64 = 2 * GB;
/// How long to show a choice while waiting for the peer to acknowledge it.
const SENT_S: f64 = 3.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum QueuedJoinAction {
    Join,
    LeaveAndJoin,
    Merge,
    Admit { scope: MeshScope },
}

/// Keep the same ticket and scope through startup, pairing and retries.
struct ActiveJoin {
    pending: PendingMeshJoin,
    action: QueuedJoinAction,
    saw_enabled: bool,
    waiting_mesh_start: bool,
    working: bool,
    error: Option<MeshPairingError>,
    stale_pairing: Option<MeshPairing>,
}

impl ActiveJoin {
    fn start(&mut self, m: &MeshView, out: &mut Vec<Command>) {
        self.saw_enabled = m.enabled;
        self.waiting_mesh_start = !m.enabled || !m.running || m.error.is_some();
        self.working = !self.waiting_mesh_start;
        self.error = None;
        self.stale_pairing = super::add_device::previous_result(m);
        if self.working {
            let ticket = self.pending.ticket.clone();
            out.push(match self.action {
                QueuedJoinAction::Join => Command::MeshJoin { ticket },
                QueuedJoinAction::LeaveAndJoin => Command::MeshLeaveAndJoin { ticket },
                QueuedJoinAction::Merge => Command::MeshMergeInto { ticket },
                QueuedJoinAction::Admit { scope } => Command::MeshAdmitJoinTicket { ticket, scope },
            });
        } else if !m.enabled {
            out.push(Command::MeshSetEnabled(true));
        }
    }

    /// Ignore results that predate this attempt, including a failure still
    /// visible on the frame the user retries.
    fn succeeded(&mut self, pairing: &MeshPairing, out: &mut Vec<Command>) -> bool {
        if self.stale_pairing.as_ref() == Some(pairing) {
            return false;
        }
        self.stale_pairing = None;
        let error = match pairing {
            MeshPairing::Idle | MeshPairing::WaitingCode { .. } => return false,
            MeshPairing::Working => {
                self.working = true;
                self.error = None;
                return false;
            }
            MeshPairing::Done { .. } => return true,
            MeshPairing::Failed(error) => error.clone(),
            MeshPairing::FailedWrongCode => MeshPairingError::Refused(nikgob_view::MeshRefusal::WrongCode),
        };
        self.working = false;
        self.error = Some(error);
        self.stale_pairing = Some(pairing.clone());
        out.push(Command::MeshClearPairing);
        false
    }
}

/// What the devices' surfaces keep between frames: the dialogs and the
/// window they share, choices sent but not shown yet.
#[derive(Default)]
pub(crate) struct MeshUi {
    /// «Добавить устройство».
    pub(crate) add: super::add_device::AddState,
    /// A nearby device's code window.
    pub(crate) pair: super::add_device::PairState,
    settings_open: bool,
    name_draft: String,
    open_cloud_backup: bool,
    confirm_leave: bool,
    confirm_rotate: bool,
    /// The runtime owns the ticket until pairing succeeds or the user dismisses it.
    pending_join: Option<u64>,
    answered_join: Option<u64>,
    active_join: Option<ActiveJoin>,
    join_confirm_leave: Option<u64>,
    rename: Option<Rename>,
    favorites: Option<Favorites>,
    /// The forget asked about whose answer went (until the view drops it).
    answered: Option<String>,
    /// The device id whose forget-confirmation dialog is currently shown.
    forget_open: Option<String>,
    /// «Гость» clicked: (device, scope, when), until the view has it.
    scope_sent: Vec<(String, MeshScope, f64)>,
    auto_update_sent: Vec<(String, bool, f64)>,
    dismissed_update_errors: Vec<(String, String)>,
    /// «Карта сети».
    pub(crate) map: super::network::MapState,
}

impl MeshUi {
    fn reconcile_updates(&mut self, mesh: &MeshView, now: f64) {
        self.auto_update_sent.retain(|(id, enabled, at)| {
            now - at < SENT_S && mesh.node(id).and_then(peer_updater)
                .is_some_and(|u| u.auto_update != *enabled)
        });
        self.dismissed_update_errors.retain(|(id, dismissed)| {
            matches!(mesh.node(id).and_then(peer_updater).map(|u| &u.status),
                Some(MeshPeerUpdateStatus::Error { message }) if message == dismissed)
        });
    }

    pub(crate) fn open_settings(&mut self, mesh: &MeshView) {
        self.name_draft.clone_from(&mesh.name_setting);
        self.settings_open = true;
    }

    pub(crate) fn take_open_cloud_backup(&mut self) -> bool {
        std::mem::take(&mut self.open_cloud_backup)
    }

    pub(crate) fn ask_leave(&mut self) {
        self.settings_open = false;
        self.confirm_leave = true;
    }

    fn clear_join(&mut self, out: &mut Vec<Command>) {
        self.active_join = None;
        self.join_confirm_leave = None;
        if let Some(seq) = self.pending_join.take() {
            self.answered_join = Some(seq);
            out.push(Command::ClearPendingMeshJoin { seq });
        }
    }

    /// True while any mesh dialog, pairing sheet, or device passport is open.
    pub(crate) fn has_overlay(&self) -> bool {
        self.pending_join.is_some()
            || self.active_join.is_some()
            || self.join_confirm_leave.is_some()
            || self.settings_open
            || self.confirm_leave
            || self.confirm_rotate
            || self.forget_open.is_some()
            || self.rename.is_some()
            || self.favorites.is_some()
            || self.pair.open
            || super::add_device::is_open(&self.add)
            || self.map.is_open()
    }

    pub(crate) fn has_overlay_for(&self, ctx: &egui::Context, state: &ViewState) -> bool {
        self.has_overlay() || (!crate::is_phone(ctx) && state.pending_mesh_join.as_ref().is_some_and(|p| self.answered_join != Some(p.seq)))
    }

    /// Closes the topmost open mesh dialog/window/passport. True when one closed.
    pub(crate) fn close_overlay(&mut self, out: &mut Vec<Command>) -> bool {
        if self.pending_join.is_some() || self.active_join.is_some() {
            if self.active_join.as_ref().is_some_and(|a| a.working) {
                out.push(Command::MeshClearPairing);
            }
            self.clear_join(out);
            return true;
        }
        if std::mem::take(&mut self.confirm_rotate)
            || std::mem::take(&mut self.confirm_leave)
            || std::mem::take(&mut self.settings_open)
        {
            return true;
        }
        if let Some(node_id) = self.forget_open.take() {
            out.push(Command::MeshForgetAnswer {
                node_id: node_id.clone(),
                forget: false,
            });
            self.answered = Some(node_id);
            return true;
        }
        if self.rename.take().is_some() {
            return true;
        }
        if self.favorites.take().is_some() {
            return true;
        }
        if super::add_device::close_pair_window(&mut self.pair, out) {
            return true;
        }
        if super::add_device::close(&mut self.add, out) {
            return true;
        }
        if self.map.close() {
            return true;
        }
        false
    }
}

/// «Переименовать»: of this device (`None`) or of a paired one.
struct Rename {
    node: Option<String>,
    name: String,
    /// This device's own name as the field's placeholder when it has one
    /// (data, not text); with an empty name the placeholder is the
    /// localized «Компьютер», drawn each frame.
    placeholder: Option<String>,
    empty_name: bool,
    focus: bool,
}

/// «Избранное…» of a device: its cap and what it keeps.
struct Favorites {
    node: String,
    name: String,
    cap_gb: u64,
    liked: bool,
    playlists: Vec<PlaylistId>,
}

/// What a control of a device asked for.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Act {
    Rename,
    Forget,
    Profile(MeshProfile),
    /// «Избранное…»: its dialog.
    Favorites,
    Scope(MeshScope),
}

/// The shape a kind of device stands in.
pub(crate) fn kind_shape(k: MeshKind) -> MaterialShape {
    match k {
        MeshKind::Pc => MaterialShape::Square,
        MeshKind::Pi => MaterialShape::Cookie6Sided,
        MeshKind::Phone => MaterialShape::Pill,
        MeshKind::Tv => MaterialShape::PuffyDiamond,
        MeshKind::Server => MaterialShape::Cookie4Sided,
    }
}

/// The icon of a kind of device.
pub(crate) fn kind_icon(k: MeshKind) -> Icon {
    match k {
        MeshKind::Pc => Icon::Computer,
        MeshKind::Pi => Icon::DeveloperBoard,
        MeshKind::Phone => Icon::Smartphone,
        MeshKind::Tv => Icon::Tv,
        MeshKind::Server => Icon::Dns,
    }
}

/// How a device's avatar looks: online (its colour), music playing there
/// (accent fill, the outline turning, bars in place of the icon).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Look {
    pub online: bool,
    pub playing: bool,
}

/// This device's name: the one set in Settings, else its own, else
/// «Этот компьютер».
#[cfg(test)]
pub(crate) fn this_name(m: &MeshView) -> &str {
    this_name_in(i18n::Locale::Ru, m)
}

pub(crate) fn this_name_in(loc: i18n::Locale, m: &MeshView) -> &str {
    let set = m.name_setting.trim();
    if !set.is_empty() {
        set
    } else if !m.this.name.is_empty() {
        m.this.name.as_str()
    } else {
        i18n::mesh_in(loc).this_computer
    }
}

pub(crate) fn node_look(n: &MeshNodeView) -> Look {
    Look { online: n.online, playing: n.online && n.playing.as_ref().is_some_and(|p| !p.paused) }
}

/// This computer: online while the mesh runs (or there is none to be off
/// from), playing while its player plays.
pub(crate) fn this_look(state: &ViewState) -> Look {
    // While another device plays, this one is its remote: nothing plays here.
    Look { online: true, playing: state.target.is_none() && state.player.status == nikgob_view::Status::Playing }
}

/// A turning that advances only while `running` (`period` seconds a turn)
/// and holds where it stopped, so the next start goes on from there.
pub(crate) fn spin(ctx: &egui::Context, id: egui::Id, running: bool, period: f32) -> f32 {
    let now = anim::now(ctx);
    if running {
        ctx.request_repaint();
    }
    ctx.data_mut(|d| {
        let (turns, last) = d.get_temp_mut_or_insert_with(id, || (0.0_f64, now));
        // A frame that comes late (a hidden window) does not spin it on.
        let dt = (now - *last).clamp(0.0, 0.1);
        if running {
            *turns = (*turns + dt / f64::from(period.max(0.1))).rem_euclid(1.0);
        }
        *last = now;
        *turns as f32 * TAU
    })
}

/// A device's avatar of `size` centred at `center`.
pub(crate) fn paint_avatar(ui: &Ui, center: Pos2, size: f32, salt: &str, kind: MeshKind, look: Look) {
    let ctx = ui.ctx().clone();
    let theme = Theme::get(&ctx);
    let (s, motion) = (theme.scheme, theme.motion);
    let id = egui::Id::new(("mesh-avatar", salt));
    let (fill, on) = if look.playing {
        (s.primary, s.on_primary)
    } else if look.online {
        (s.primary_container, s.on_primary_container)
    } else {
        (s.surface_container_highest, s.on_surface_variant.gamma_multiply(state::DISABLED_CONTENT))
    };
    let fill = anim::color(&ctx, id.with("fill"), fill, motion.default_effects);
    let on = anim::color(&ctx, id.with("on"), on, motion.default_effects);
    // Online it stands at full size; out of reach a little smaller, so
    // coming back is a small bounce of the shape.
    let k = anim::f32(&ctx, id.with("k"), if look.online { 1.0 } else { 0.9 }, motion.fast_spatial);
    let d = size * k;
    let rect = Rect::from_center_size(center, vec2(d, d));
    let turn = spin(&ctx, id.with("spin"), look.playing && !theme.reduced_motion, 20.0);
    crate::components::paint_shape_avatar_turned(ui, rect, None, "", kind_shape(kind), fill, on, turn);
    let glyph = (size * 0.5).round();
    let g = Rect::from_center_size(center, vec2(glyph, glyph));
    // The icon and the bars cross-fade.
    let p = anim::fraction(&ctx, id.with("bars-in"), if look.playing { 1.0 } else { 0.0 }, motion.fast_effects).clamp(0.0, 1.0);
    if p < 0.999 {
        kind_icon(kind).widget(look.online, on.gamma_multiply(1.0 - p), glyph).paint_at(ui, g);
    }
    if p > 0.001 {
        Equalizer::new(("mesh-avatar-bars", salt), on.gamma_multiply(p)).size(glyph * 0.9).playing(look.playing).paint_at(ui, g);
    }
}

/// One line of text cut to `max_w`.
pub(crate) fn text_line(painter: &egui::Painter, text: &str, role: TypeRole, color: Color32, max_w: f32) -> Arc<egui::Galley> {
    let mut job = role.style().job(text, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(max_w.max(1.0));
    crate::typography::layout(painter, job)
}

/// «18,4 / 25 ГБ» / "18.4 / 25 GB": the unit once when both are in it.
pub(crate) fn fraction_in(loc: nikgob_core::i18n::Locale, used: u64, cap: u64) -> String {
    let (u, c) = (size_in(loc, used), size_in(loc, cap));
    match (u.rsplit_once(' '), c.rsplit_once(' ')) {
        (Some((un, uu)), Some((_, cu))) if uu == cu => format!("{un} / {c}"),
        _ => format!("{u} / {c}"),
    }
}

/// «1,2 из 27,6 ГБ»: how much of the files on their way came.
#[cfg(test)]
pub(crate) fn transfer_line(t: &MeshTransfer) -> String {
    transfer_line_in(i18n::Locale::Ru, t)
}

pub(crate) fn transfer_line_in(loc: i18n::Locale, t: &MeshTransfer) -> String {
    let (d, w) = (size_in(loc, t.done), size_in(loc, t.total));
    let of = nikgob_core::i18n::mesh_in(loc).size_of;
    match (d.rsplit_once(' '), w.rsplit_once(' ')) {
        (Some((dn, du)), Some((_, wu))) if du == wu => format!("{dn} {of} {w}"),
        _ => format!("{d} {of} {w}"),
    }
}

/// The disk's goal for a device of profile `p` — the card's fallback while
/// no plan's numbers are there (an older device): all of this computer's
/// music with «Полная копия», the tracks without the originals with
/// «Библиотека» (none: no such goal, or this computer's not counted yet).
pub(crate) fn copy_goal(p: MeshProfile, here: &StorageView) -> Option<u64> {
    if !here.known {
        return None;
    }
    match p {
        MeshProfile::Full => Some(here.music()),
        MeshProfile::Library => Some(here.library),
        _ => None,
    }
    .filter(|g| *g > 0)
}

/// A device's bar and line on the map: of a full copy or the library, how
/// much of its plan's files it holds («14 из 27,6 ГБ») — the plan's own
/// numbers whenever there are any, so 98 of 100 is said as it is and the
/// whole goal alone gives the storage line; else while files come, how far
/// they got; else what it holds. A nearly full disk says so before
/// anything.
#[cfg(test)]
pub(crate) fn node_bar_and_line(n: &MeshNodeView, here: &StorageView) -> (Option<(f32, f32)>, Option<(String, bool)>) {
    node_bar_and_line_in(i18n::Locale::Ru, n, here)
}

pub(crate) fn node_bar_and_line_in(loc: i18n::Locale, n: &MeshNodeView, here: &StorageView) -> (Option<(f32, f32)>, Option<(String, bool)>) {
    let line = storage_line_in(loc, n);
    if line.as_ref().is_some_and(|(_, error)| *error) {
        return (bar_parts(n), line);
    }
    // The plan's numbers (the device's own word, or this computer's count
    // of it): the whole goal is there when none is left, and the disk says.
    if let Some(c) = n.copy {
        if c.goal == 0 || c.done >= c.goal {
            return (bar_parts(n), line);
        }
        let t = MeshTransfer { done: c.done, total: c.goal, paused: false, speed: 0 };
        let f = (c.done as f64 / c.goal as f64).clamp(0.0, 1.0) as f32;
        return (Some((f, 0.0)), Some((transfer_line_in(loc, &t), false)));
    }
    // No plan's numbers (a device of an older build none was counted for):
    // the disk's use against this computer's music, as before — sizes
    // counted at two ends, so within a few per cent it is there.
    if let Some((done, goal)) = n.storage.and_then(|st| copy_goal(n.profile, here).map(|goal| (st.used, goal))) {
        if done.saturating_mul(100) < goal.saturating_mul(98) {
            let t = MeshTransfer { done, total: goal, paused: false, speed: 0 };
            let f = (done as f64 / goal as f64).clamp(0.0, 1.0) as f32;
            return (Some((f, 0.0)), Some((transfer_line_in(loc, &t), false)));
        }
        return (bar_parts(n), line);
    }
    match n.transfer {
        Some(t) => {
            let f = if t.total == 0 { 0.0 } else { (t.done as f64 / t.total as f64).clamp(0.0, 1.0) as f32 };
            (Some((f, 0.0)), Some((transfer_line_in(loc, &t), false)))
        }
        _ => (bar_parts(n), line),
    }
}

/// What a device's second line says: the music it holds (of its cap with
/// «Избранное»), or that its disk is nearly full (an error); nothing for
/// «Только звук» or before it said.
#[cfg(test)]
pub(crate) fn storage_line(n: &MeshNodeView) -> Option<(String, bool)> {
    storage_line_in(i18n::Locale::Ru, n)
}

pub(crate) fn storage_line_in(loc: i18n::Locale, n: &MeshNodeView) -> Option<(String, bool)> {
    if !n.profile.stores() {
        return None;
    }
    let st = n.storage?;
    if st.free < LOW_FREE {
        return Some((nikgob_core::i18n::mesh::fmt_low_space_in(loc, &free_in(loc, st.free)), true));
    }
    Some(match n.profile {
        MeshProfile::Favorites { cap_bytes } => (fraction_in(loc, st.used, cap_bytes), false),
        _ => (size_in(loc, st.used), false),
    })
}

/// This computer's second line: all the music it holds, the originals
/// included — the number the other devices show of it — and of that the
/// originals when it has some («296 ГБ · оригиналы 112 ГБ»).
#[cfg(test)]
pub(crate) fn this_storage_line(st: &StorageView) -> Option<String> {
    this_storage_line_in(i18n::Locale::Ru, st)
}

pub(crate) fn this_storage_line_in(loc: i18n::Locale, st: &StorageView) -> Option<String> {
    if !st.known {
        return None;
    }
    Some(if st.masters > 0 { nikgob_core::i18n::mesh::fmt_masters_in(loc, &size_in(loc, st.music()), &size_in(loc, st.masters)) } else { size_in(loc, st.music()) })
}

/// The share of a device's bar each part takes: (music, originals, rest)
/// of its disk or its cap, as fractions.
pub(crate) fn bar_parts(n: &MeshNodeView) -> Option<(f32, f32)> {
    let st = n.storage?;
    let whole = match n.profile {
        MeshProfile::Favorites { cap_bytes } => cap_bytes.max(1),
        _ => st.used.saturating_add(st.free).max(1),
    };
    Some(((st.used as f64 / whole as f64).clamp(0.0, 1.0) as f32, 0.0))
}

/// This computer's bar: the music, the originals, of its first disk.
pub(crate) fn this_bar_parts(st: &StorageView) -> Option<(f32, f32)> {
    if !st.known {
        return None;
    }
    let disk = st.disks.first()?;
    let whole = disk.total.max(1) as f64;
    Some(((st.library as f64 / whole).clamp(0.0, 1.0) as f32, (st.masters as f64 / whole).clamp(0.0, 1.0) as f32))
}

/// A storage bar `thick` high: the music in primary, the originals in
/// tertiary, the rest in secondary-container, 2 apart; past 95 % the music
/// is in error.
pub(crate) fn paint_bar(ui: &Ui, rect: Rect, music: f32, masters: f32) {
    let s = Theme::get(ui.ctx()).scheme;
    let r = rect.height() * 0.5;
    let p = ui.painter();
    let w = rect.width();
    let full = music + masters >= 0.95;
    let gap = 2.0;
    let mut x = rect.left();
    let part = |frac: f32, color: Color32, x: &mut f32| {
        if frac <= 0.0 {
            return;
        }
        let pw = (frac * w).max(rect.height());
        let seg = Rect::from_min_max(pos2(*x, rect.top()), pos2((*x + pw).min(rect.right()), rect.bottom()));
        p.rect_filled(seg, r, color);
        *x = seg.right() + gap;
    };
    part(music, if full { s.error } else { s.primary }, &mut x);
    part(masters, s.tertiary, &mut x);
    if x < rect.right() - rect.height() {
        p.rect_filled(Rect::from_min_max(pos2(x, rect.top()), rect.max), r, s.secondary_container);
    }
}

/// A sine line from `a` to `b` (its phase running from `a` toward `b`), of
/// `amp` across its way, its ends round.
pub(crate) fn wave_between(ui: &Ui, a: Pos2, b: Pos2, amp: f32, wavelength: f32, phase: f32, stroke: Stroke) {
    let d = b - a;
    let len = d.length();
    if len < 1.0 {
        return;
    }
    let (dir, normal) = (d / len, vec2(-d.y, d.x) / len);
    let n = (len / 2.0).ceil().max(2.0) as usize;
    let k = TAU / wavelength.max(1.0);
    // The crests fade in over the first and last half wave: the line
    // leaves and meets the cards flat.
    let ease = (wavelength * 0.5).max(1.0);
    let pts: Vec<Pos2> = (0..=n)
        .map(|i| {
            let t = len * i as f32 / n as f32;
            let edge = (t.min(len - t) / ease).clamp(0.0, 1.0);
            a + dir * t + normal * (amp * edge * (k * t - phase).sin())
        })
        .collect();
    let feather = 1.0 / ui.painter().pixels_per_point().max(0.5);
    ui.painter().add(crate::components::paint::ribbon(&pts, stroke.width, false, stroke.color, feather));
}

fn profile_options(kind: MeshKind) -> &'static [MeshProfile] {
    const ALL: [MeshProfile; 4] = [
        MeshProfile::Full,
        MeshProfile::Library,
        MeshProfile::Favorites { cap_bytes: FAVORITES_CAP_DEFAULT },
        MeshProfile::SoundOnly,
    ];
    if kind == MeshKind::Phone { &ALL[1..] } else { &ALL }
}

fn profile_action(profile: MeshProfile) -> Act {
    match profile {
        MeshProfile::Favorites { .. } => Act::Favorites,
        other => Act::Profile(other),
    }
}

pub(crate) fn profile_label(profile: MeshProfile, loc: i18n::Locale) -> &'static str {
    let t = i18n::mesh_in(loc);
    match profile {
        MeshProfile::Full => t.profile_full,
        MeshProfile::Library => t.profile_library,
        MeshProfile::Favorites { .. } => t.favorites,
        MeshProfile::SoundOnly => t.profile_sound_only,
    }
}

/// The profile chip of a device with its menu. Favorites opens its dialog.
pub(crate) fn profile_chip(ui: &mut Ui, salt: &str, n: &MeshNodeView, loc: i18n::Locale, enabled: bool) -> Option<Act> {
    let options = profile_options(n.kind);
    let chip = FilterChip::new(profile_label(n.profile, loc), false)
        .trailing_icon(Icon::ExpandMore)
        .enabled(enabled)
        .id_salt(("mesh-profile", salt));
    let resp = ui.add(chip);
    let mut menu = Menu::new(("mesh-profile-menu", salt));
    for &option in options {
        let label = match option {
            MeshProfile::Favorites { .. } => i18n::mesh_in(loc).profile_favorites_ellipsis,
            _ => profile_label(option, loc),
        };
        menu = menu.item(MenuItem::new(label).selected(profile_action(option) == profile_action(n.profile)));
    }
    options.get(menu.attach(&resp)?).copied().map(profile_action)
}

/// «Гость»: on while the device is a guest (as clicked, until the ring
/// has it); only the device holding the ring changes it.
pub(crate) fn guest_chip(ui: &mut Ui, salt: &str, n: &MeshNodeView, loc: i18n::Locale, holder: bool, mem: &MeshUi) -> Option<Act> {
    let guest = shown_scope(mem, n, anim::now(ui.ctx())) == MeshScope::Guest;
    let r = ui.add(FilterChip::new(i18n::mesh_in(loc).guest, guest).enabled(holder).id_salt(("mesh-guest", salt)));
    r.clicked().then_some(Act::Scope(if guest { MeshScope::Owner } else { MeshScope::Guest }))
}

/// The scope a device shows: the one clicked, for a moment, until the
/// ring has it.
fn shown_scope(mem: &MeshUi, n: &MeshNodeView, now: f64) -> MeshScope {
    mem.scope_sent.iter().find(|(id, s, at)| *id == n.id && *s != n.scope && now - at < SENT_S).map_or(n.scope, |(_, s, _)| *s)
}

/// Parses `major.minor.patch[-prerelease][+build]`. The trailing `bool` is
/// `true` for a final release and `false` for a prerelease so `0.2.9-rc.1 < 0.2.9`.
fn parse_semver(raw: &str) -> Option<((u32, u32, u32), bool)> {
    let raw = raw.trim();
    let mut parts = raw.strip_prefix('v').unwrap_or(raw).splitn(3, '.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let tail = parts.next()?;
    let before_build = tail.split('+').next()?;
    let (patch_str, prerelease) = match before_build.split_once('-') {
        Some((p, pre)) if !pre.is_empty() => (p, true),
        Some(_) => return None,
        None => (before_build, false),
    };
    let patch = patch_str.parse().ok()?;
    Some(((major, minor, patch), !prerelease))
}

pub(super) fn peer_updater(node: &MeshNodeView) -> Option<&MeshPeerUpdate> {
    matches!(node.kind, MeshKind::Pi | MeshKind::Server)
        .then_some(node.update.as_ref())
        .flatten()
        .filter(|u| u.can_update)
}

fn is_legacy_daemon(node: &MeshNodeView) -> bool {
    if !matches!(node.kind, MeshKind::Pi | MeshKind::Server) || node.update.is_some() {
        return false;
    }
    match node.version.as_deref() {
        Some(raw) => parse_semver(raw).is_some_and(|v| v < ((0, 2, 9), true)),
        None => node.online,
    }
}

pub(super) fn peer_update_target(node: &MeshNodeView, can_manage: bool) -> Option<&str> {
    use MeshPeerUpdateStatus::*;
    let update = peer_updater(node).filter(|_| can_manage)?;
    match &update.status {
        Available { version } | Downloading { version, .. } | Deferred { version } | Installing { version } => Some(version),
        Idle | Checking | UpToDate | Error { .. } | Unknown => None,
    }
}

fn update_label(ui: &mut Ui, text: &str, role: TypeRole, color: Color32) {
    ui.add(egui::Label::new(role.style().rich_para(text, color)).wrap());
}

/// Only owner passports for paired peers call this. Unsupported devices take no space.
pub(super) fn peer_update(ui: &mut Ui, n: &MeshNodeView, loc: i18n::Locale, mem: &mut MeshUi, out: &mut Vec<Command>) {
    let t = i18n::mesh_in(loc);
    let s = Theme::get(ui.ctx()).scheme;
    let card = egui::Frame::NONE.fill(s.surface_container_high);
    let Some(update) = peer_updater(n) else {
        if is_legacy_daemon(n) {
            ui.add_space(12.0);
            card.corner_radius(14).inner_margin(10).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.add(Icon::Info.widget(false, s.on_surface_variant, 16.0));
                    update_label(ui, t.peer_legacy_update_note, TypeRole::BodySmall, s.on_surface_variant);
                });
            });
        }
        return;
    };
    ui.add_space(12.0);
    card.corner_radius(16).inner_margin(12).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(TypeRole::LabelLarge.style().rich(t.peer_update_section, s.on_surface_variant));
        ui.add_space(8.0);
        if n.online {
            peer_update_status(ui, &n.id, &update.status, loc, mem, out);
        } else {
            update_label(ui, t.peer_update_offline, TypeRole::BodyMedium, s.on_surface_variant);
        }
        ui.add(Divider::new().margin(10.0));
        let now = anim::now(ui.ctx());
        let mut on = mem.auto_update_sent.iter()
            .find(|(id, _, at)| *id == n.id && now - at < SENT_S)
            .map_or(update.auto_update, |(_, enabled, _)| *enabled);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 12.0;
            let width = (ui.available_width() - crate::components::switch::TRACK_WIDTH - 12.0).max(1.0);
            ui.vertical(|ui| {
                ui.set_width(width);
                update_label(ui, t.peer_auto_update, TypeRole::TitleSmall, s.on_surface);
                ui.add_space(2.0);
                update_label(ui, t.peer_auto_update_note, TypeRole::BodySmall, s.on_surface_variant);
            });
            let switch = Switch::new(&mut on).enabled(n.online).label(t.peer_auto_update)
                .id_salt(("mesh-peer-auto-update", n.id.as_str()));
            if ui.add(switch).changed() && n.online {
                mem.auto_update_sent.retain(|(id, _, _)| *id != n.id);
                mem.auto_update_sent.push((n.id.clone(), on, now));
                ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(SENT_S));
                out.push(Command::MeshSetPeerAutoUpdate { node_id: n.id.clone(), enabled: on });
            }
        });
    });
}

fn peer_update_status(
    ui: &mut Ui,
    id: &str,
    status: &MeshPeerUpdateStatus,
    loc: i18n::Locale,
    mem: &mut MeshUi,
    out: &mut Vec<Command>,
) {
    use MeshPeerUpdateStatus::*;
    let t = i18n::mesh_in(loc);
    let u = i18n::update_in(loc);
    let s = Theme::get(ui.ctx()).scheme;
    let versioned = |label: &str, version: &str| {
        let tag = fmt_version_tag(version);
        if tag.is_empty() { label.to_owned() } else { format!("{label} · {tag}") }
    };
    let check = || Button::new(u.check_now_btn).icon(Icon::Refresh).style(Style::Outlined).id_salt(("mesh-peer-update-check", id));
    let button = match status {
        Idle | Unknown => check(),
        UpToDate => {
            ui.horizontal(|ui| {
                ui.add(Icon::Check.widget(false, s.primary, 16.0));
                update_label(ui, u.up_to_date, TypeRole::BodyMedium, s.on_surface_variant);
            });
            ui.add_space(8.0);
            check()
        }
        Checking | Installing { .. } => {
            ui.horizontal(|ui| {
                ui.add(LoadingIndicator::new().size(20.0));
                if let Installing { version } = status {
                    update_label(ui, &versioned(t.peer_update_restarting, version), TypeRole::BodyMedium, s.on_surface);
                } else {
                    update_label(ui, u.checking, TypeRole::BodyMedium, s.on_surface_variant);
                }
            });
            return;
        }
        Available { version } => {
            update_label(ui, &versioned(t.peer_update_available, version), TypeRole::TitleSmall, s.on_surface);
            ui.add_space(8.0);
            Button::new(u.download_btn).icon(Icon::Download).style(Style::Filled).id_salt(("mesh-peer-update-install", id))
        }
        Downloading { version, percent } => {
            ui.horizontal(|ui| {
                update_label(ui, &fmt_peer_downloading_in(loc, *percent), TypeRole::BodyMedium, s.on_surface);
                update_label(ui, &fmt_version_tag(version), TypeRole::LabelMedium, s.on_surface_variant);
            });
            ui.add_space(8.0);
            let width = ui.available_width();
            if let Some(p) = *percent {
                wavy_progress(ui, ("mesh-peer-dl", id), f32::from(p.min(100)) / 100.0, width);
            } else {
                wavy_progress_indeterminate(ui, width);
            }
            return;
        }
        Deferred { version } => {
            ui.horizontal(|ui| {
                ui.add(Icon::HourglassEmpty.widget(false, s.primary, 16.0));
                update_label(ui, &versioned(t.peer_update_deferred, version), TypeRole::BodyMedium, s.on_surface);
            });
            ui.add_space(8.0);
            Button::new(t.peer_update_install_now).icon(Icon::Download).style(Style::Tonal).id_salt(("mesh-peer-update-install-now", id))
        }
        Error { message } if mem.dismissed_update_errors.iter().any(|(node, err)| node == id && err == message) => check(),
        Error { message } => {
            ui.horizontal_top(|ui| {
                let close = IconButton::new(Icon::Close).size(Size::Xs).style(Style::Standard)
                    .tooltip(i18n::common_in(loc).close).id_salt(("mesh-peer-update-err-close", id));
                ui.spacing_mut().item_spacing.x = 8.0;
                let width = (ui.available_width() - close.natural_width() - 8.0).max(1.0);
                ui.vertical(|ui| {
                    ui.set_width(width);
                    let error = if message.trim().is_empty() { u.failed_prefix } else { message.trim() };
                    update_label(ui, error, TypeRole::BodyMedium, s.error);
                });
                if ui.add(close).clicked() {
                    mem.dismissed_update_errors.push((id.to_owned(), message.clone()));
                }
            });
            ui.add_space(8.0);
            Button::new(u.retry_btn).icon(Icon::Refresh).style(Style::Tonal).id_salt(("mesh-peer-update-retry", id))
        }
    };
    if ui.add(button.size(Size::S)).clicked() {
        if matches!(status, Available { .. } | Deferred { .. }) {
            out.push(Command::MeshInstallPeerUpdate(id.to_owned()));
        } else {
            mem.dismissed_update_errors.retain(|(node, _)| node != id);
            out.push(Command::MeshCheckPeerUpdate(id.to_owned()));
        }
    }
}

/// Does what a control of device `node` (`None`: this one) asked for.
pub(crate) fn act(ui: &Ui, m: &MeshView, node: Option<&MeshNodeView>, a: Act, mem: &mut MeshUi, state: &ViewState, out: &mut Vec<Command>) {
    let now = anim::now(ui.ctx());
    match (a, node) {
        (Act::Rename, None) => {
            let empty_name = m.this.name.is_empty();
            mem.rename = Some(Rename {
                node: None,
                name: m.name_setting.clone(),
                placeholder: (!empty_name).then(|| m.this.name.clone()),
                empty_name,
                focus: true,
            });
        }
        (Act::Rename, Some(n)) => mem.rename = Some(Rename { node: Some(n.id.clone()), name: n.name.clone(), placeholder: None, empty_name: false, focus: true }),
        // Checked by the loop first (the originals only it holds): it asks
        // through the view when some would go.
        (Act::Forget, Some(n)) if m.ring_holder => out.push(Command::MeshForget { node_id: n.id.clone() }),
        (Act::Profile(p), Some(n)) if p != n.profile => out.push(Command::MeshSetProfile { node_id: n.id.clone(), profile: p }),
        (Act::Profile(p), None) if !m.this.id.is_empty() && p != m.this.profile => {
            out.push(Command::MeshSetProfile { node_id: m.this.id.clone(), profile: p });
        }
        (Act::Favorites, target) => {
            let n = target.unwrap_or(&m.this);
            if n.id.is_empty() {
                return;
            }
            let cap = match n.profile {
                MeshProfile::Favorites { cap_bytes } => cap_bytes,
                _ => FAVORITES_CAP_DEFAULT,
            };
            let lists: Vec<PlaylistId> = n.pins.playlists.iter().copied().filter(|p| state.library.playlists.iter().any(|c| c.id == *p)).collect();
            mem.favorites = Some(Favorites {
                node: n.id.clone(),
                name: if n.name.is_empty() { m.name_setting.clone() } else { n.name.clone() },
                cap_gb: (cap / GB).clamp(FAVORITES_CAP_MIN_GB, FAVORITES_CAP_MAX_GB),
                // A first choice of «Избранное» keeps «Любимые».
                liked: n.pins.liked || (!matches!(n.profile, MeshProfile::Favorites { .. }) && n.pins.playlists.is_empty()),
                playlists: lists,
            });
        }
        (Act::Scope(scope), Some(n)) if m.ring_holder => {
            mem.scope_sent.retain(|(id, _, _)| *id != n.id);
            mem.scope_sent.push((n.id.clone(), scope, now));
            out.push(Command::MeshSetScope { node_id: n.id.clone(), scope });
        }
        _ => {}
    }
}

fn overlays_pass_id() -> egui::Id {
    egui::Id::new("mesh-overlays-pass")
}

/// [`overlays`] ran this frame already.
pub(crate) fn overlays_drawn(ctx: &egui::Context) -> bool {
    let pass = ctx.cumulative_pass_nr();
    ctx.data(|d| d.get_temp::<u64>(overlays_pass_id())) == Some(pass)
}

/// The dialogs and the window of the devices, wherever they were opened
/// (once a frame).
pub(crate) fn overlays(ui: &mut Ui, state: &ViewState, mem: &mut MeshUi, out: &mut Vec<Command>) {
    if overlays_drawn(ui.ctx()) {
        return;
    }
    let pass = ui.ctx().cumulative_pass_nr();
    ui.ctx().data_mut(|d| d.insert_temp(overlays_pass_id(), pass));
    let now = anim::now(ui.ctx());
    mem.scope_sent.retain(|(id, s, at)| now - at < SENT_S && state.mesh.node(id).is_some_and(|n| n.scope != *s));
    mem.reconcile_updates(&state.mesh, now);
    if join_dialog(ui.ctx(), state, mem, out) {
        return;
    }
    if mem.confirm_leave || mem.confirm_rotate {
        security_dialog(ui.ctx(), state, mem, out);
        return;
    }
    if mem.settings_open {
        settings_dialog(ui.ctx(), state, mem, out);
        return;
    }
    rename_dialog(ui, state, mem, out);
    favorites_dialog(ui, state, mem, out);
    forget_dialog(ui, state, mem, out);
    super::add_device::window(ui, state, mem, out);
    super::add_device::pair_window(ui, state, mem, out);
}

fn settings_dialog(ctx: &egui::Context, state: &ViewState, mem: &mut MeshUi, out: &mut Vec<Command>) {
    let loc = state.prefs.resolved_locale();
    let t = i18n::mesh_in(loc);
    let common = i18n::common_in(loc);
    let s = Theme::get(ctx).scheme;
    let m = &state.mesh;
    let mut open = true;
    Dialog::new("mesh-settings-dialog", t.mesh_settings_title)
        .max_width(440.0)
        .show_with(ctx, &mut open, |ui| {
            ui.add_space(16.0);
            let room = (ctx.content_rect().height() - 172.0).max(120.0);
            egui::ScrollArea::vertical().id_salt("mesh-settings-body").max_height(room).auto_shrink([false, true]).show(ui, |ui| {
                let row = egui::Layout::left_to_right(egui::Align::Center);
                ui.allocate_ui_with_layout(vec2(ui.available_width(), crate::components::switch::TRACK_HEIGHT), row, |ui| {
                    ui.label(TypeRole::TitleMedium.style().rich(t.mesh_network, s.on_surface));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let mut on = m.enabled;
                        ui.add(Switch::new(&mut on).label(t.mesh_network).enabled(m.configurable).id_salt("mesh-enabled"));
                        if on != m.enabled {
                            out.push(Command::MeshSetEnabled(on));
                        }
                    });
                });
                ui.add_space(16.0);
                ui.allocate_ui_with_layout(vec2(ui.available_width(), crate::components::textfield::HEIGHT), row, |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let save = Button::new(common.save).size(Size::Xs).style(Style::Tonal).id_salt("mesh-save-name");
                    let width = (ui.available_width() - save.natural_width(ui) - 8.0).max(80.0);
                    let field = TextField::new(&mut mem.name_draft, t.device_name)
                        .placeholder(if m.this.name.is_empty() { t.kind_pc } else { m.this.name.as_str() })
                        .background(s.surface_container_high)
                        .width(width)
                        .enabled(m.configurable)
                        .id_salt("mesh-this-name")
                        .show(ui);
                    let changed = m.configurable && mem.name_draft.trim() != m.name_setting;
                    if (ui.add(save.enabled(changed)).clicked() || field.submitted) && changed {
                        out.push(Command::MeshRename { node_id: None, name: mem.name_draft.trim().to_owned() });
                    }
                });
                ui.add_space(16.0);
                ui.label(TypeRole::TitleSmall.style().rich(t.keep_masters, s.on_surface));
                ui.add_space(8.0);
                let choices = i18n::mesh::keep_masters_choices_in(loc);
                let at = KeepMasters::ALL.iter().position(|k| *k == m.keep_masters).unwrap_or(0);
                if let Some(i) = keep_masters_choice(ui, &choices, at, m.configurable) {
                    out.push(Command::MeshSetKeepMasters(KeepMasters::ALL[i]));
                }
                ui.add_space(6.0);
                ui.add(egui::Label::new(TypeRole::BodySmall.style().rich_para(
                    i18n::settings_in(loc).mesh_keep_masters_note,
                    s.on_surface_variant,
                )).wrap());
                ui.add_space(8.0);
                let link = Button::new(t.cloud_backup_link).icon(Icon::OpenInNew).style(Style::Text).size(Size::S);
                if ui.add(link.id_salt("mesh-backup")).clicked() {
                    mem.settings_open = false;
                    mem.open_cloud_backup = true;
                }
                if m.paired {
                    ui.add(Divider::new().margin(16.0));
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                        let leave = Button::new(t.leave_network).style(Style::Outlined).id_salt("mesh-leave");
                        let rotate = Button::new(t.rotate_key).style(Style::Outlined).id_salt("mesh-rotate");
                        let width = ui.available_width().floor();
                        let pair = width - ui.spacing().item_spacing.x;
                        let a = leave.natural_width(ui).ceil();
                        let b = rotate.natural_width(ui).ceil();
                        let (left, right) = if m.ring_holder && a + b <= pair {
                            let left = (pair * 0.5).floor().clamp(a, pair - b);
                            (left, pair - left)
                        } else {
                            (width, width)
                        };
                        if ui.add(leave.min_width(left)).clicked() {
                            mem.ask_leave();
                        }
                        if m.ring_holder && ui.add(rotate.min_width(right)).clicked() {
                            mem.settings_open = false;
                            mem.confirm_rotate = true;
                        }
                    });
                }
            });
            // Keep Close outside the scroll area and one section gap below it.
            ui.add_space(16.0);
            let row = vec2(ui.available_width(), Size::S.height());
            ui.allocate_ui_with_layout(row, egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add(Button::new(common.close).style(Style::Text).id_salt("mesh-settings-close")).clicked() {
                    mem.settings_open = false;
                }
            });
        });
    mem.settings_open &= open;
}

fn keep_masters_choice(ui: &mut Ui, choices: &[&str; 3], selected: usize, enabled: bool) -> Option<usize> {
    let widths = choices.map(|label| Button::new(label).natural_width(ui));
    let room = ui.available_width() - 4.0; // Two 2 dp gaps in the connected group.
    if widths.iter().sum::<f32>() <= room {
        let enabled = [enabled; 3];
        let mut group = ConnectedGroup::new("mesh-masters", choices).enabled(&enabled);
        let equal = (room / 3.0).floor();
        if widths.iter().all(|w| *w <= equal) {
            group = group.equal_width(equal);
        }
        return group.show(ui, selected);
    }

    // At narrow widths the choices can wrap without hiding any of the labels.
    let mut changed = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
        for (i, label) in choices.iter().enumerate() {
            let chip = FilterChip::new(*label, i == selected).one_of().enabled(enabled).id_salt(("mesh-masters", i));
            if ui.add(chip).clicked() && enabled && i != selected {
                changed = Some(i);
            }
        }
    });
    changed
}

fn security_dialog(ctx: &egui::Context, state: &ViewState, mem: &mut MeshUi, out: &mut Vec<Command>) {
    let loc = state.prefs.resolved_locale();
    let t = i18n::mesh_in(loc);
    let cancel = i18n::common_in(loc).cancel;
    // The device can lose its role while the confirmation is on screen.
    mem.confirm_leave &= state.mesh.paired;
    mem.confirm_rotate &= state.mesh.paired && state.mesh.ring_holder;
    if mem.confirm_leave {
        let response = Dialog::new("mesh-leave-dialog", t.leave_network_title)
            .supporting(t.leave_network_body)
            .max_width(440.0)
            .action(cancel)
            .action(t.leave_network_confirm)
            .show(ctx, &mut mem.confirm_leave);
        if response.action == Some(1) {
            out.push(Command::MeshLeave);
        }
    } else if mem.confirm_rotate {
        let response = Dialog::new("mesh-rotate-dialog", t.rotate_key_title)
            .supporting(t.rotate_key_body)
            .max_width(440.0)
            .action(cancel)
            .action_with(DialogAction::new(t.rotate_key_confirm).cooldown(3.0))
            .show(ctx, &mut mem.confirm_rotate);
        if response.action == Some(1) {
            out.push(Command::MeshRotateKey);
        }
    }
}

pub(crate) fn awaiting_ring_key_detail(m: &MeshView, loc: i18n::Locale) -> String {
    let t = i18n::mesh_in(loc);
    if m.ring_key_sync_busy {
        t.ring_key_sync_requested.to_owned()
    } else if let Some(holder) = m.online_holder_name() {
        i18n::mesh::fmt_awaiting_ring_key_from_in(loc, holder)
    } else if let Some(holder) = m.outdated_holder_name() {
        i18n::mesh::fmt_ring_key_holder_outdated_in(loc, holder)
    } else {
        t.ring_key_holder_offline.to_owned()
    }
}

fn sync_button(m: &MeshView, loc: i18n::Locale, style: Style) -> Button {
    let button = Button::new(i18n::mesh_in(loc).sync_ring_key_btn).style(style).size(Size::S);
    if m.ring_key_sync_busy { button.enabled(false) } else { button.icon(Icon::Sync).enabled(m.running) }
}

const SYNC_SPINNER: f32 = 18.0;
const SYNC_GAP: f32 = 8.0;

pub(crate) fn sync_ring_key_width(ui: &Ui, m: &MeshView, loc: i18n::Locale, style: Style) -> f32 {
    sync_button(m, loc, style).natural_width(ui) + if m.ring_key_sync_busy { SYNC_SPINNER + SYNC_GAP } else { 0.0 }
}

pub(crate) fn sync_ring_key_button(ui: &mut Ui, m: &MeshView, loc: i18n::Locale, style: Style, id_salt: impl egui::AsId + Copy) -> bool {
    let size = vec2(sync_ring_key_width(ui, m, loc, style), Size::S.height());
    ui.allocate_ui_with_layout(size, egui::Layout::left_to_right(egui::Align::Center), |ui| {
        ui.spacing_mut().item_spacing.x = SYNC_GAP;
        if m.ring_key_sync_busy {
            ui.add(LoadingIndicator::new().size(SYNC_SPINNER));
        }
        ui.add(sync_button(m, loc, style).id_salt(id_salt)).clicked() && m.running && !m.ring_key_sync_busy
    }).inner
}

fn admit_title(pending: &PendingMeshJoin, loc: i18n::Locale) -> String {
    pending.device_name.as_deref().filter(|n| !n.is_empty())
        .map(|n| i18n::mesh::fmt_admit_device_title_in(loc, n))
        .unwrap_or_else(|| i18n::mesh_in(loc).admit_device_title.to_owned())
}

/// Show startup and pairing as one cancellable operation.
fn active_join_dialog(ctx: &egui::Context, state: &ViewState, mem: &mut MeshUi, out: &mut Vec<Command>) -> bool {
    let Some(active) = mem.active_join.as_mut() else { return false };
    let m = &state.mesh;
    if active.waiting_mesh_start {
        let obsolete = match active.action {
            QueuedJoinAction::Join => m.paired,
            QueuedJoinAction::LeaveAndJoin => false,
            QueuedJoinAction::Merge => false,
            QueuedJoinAction::Admit { .. } => m.paired && !m.ring_holder,
        };
        if obsolete {
            mem.active_join = None;
            return false;
        }
        active.saw_enabled |= m.enabled;
    } else if active.succeeded(&m.pairing, out) {
        mem.clear_join(out);
        out.push(Command::MeshClearPairing);
        ctx.request_repaint();
        return true;
    }

    let loc = state.prefs.resolved_locale();
    let t = i18n::mesh_in(loc);
    let common = i18n::common_in(loc);
    let s = Theme::get(ctx).scheme;
    let title = match active.action {
        QueuedJoinAction::Join => t.qr_join_title.to_owned(),
        QueuedJoinAction::LeaveAndJoin => t.leave_and_join.to_owned(),
        QueuedJoinAction::Merge => t.merge_networks.to_owned(),
        QueuedJoinAction::Admit { .. } => admit_title(&active.pending, loc),
    };
    // Allow time for the initial enable request to reach the worker.
    let disabled = active.waiting_mesh_start && !m.enabled && (active.saw_enabled || m.error.is_some());
    let mut open = true;
    let mut dialog = Dialog::new(("mesh-qr-progress", active.pending.seq), title)
        .max_width(440.0)
        .action(if active.error.is_some() { common.close } else { t.qr_join_cancel });
    if disabled || active.error.is_some() {
        dialog = dialog.action(common.retry);
    }
    let response = dialog.show_with(ctx, &mut open, |ui| {
        ui.add_space(16.0);
        host_hint_pill(ui, t, active.pending.host_hint.as_deref());
        if let Some(error) = &active.error {
            ui.label(TypeRole::BodyMedium.style().rich_para(error.text_in(loc), s.error));
        } else if active.waiting_mesh_start && (disabled || m.error.is_some()) {
            if let Some(error) = &m.error {
                ui.label(TypeRole::BodyMedium.style().rich_para(error.text_in(loc), s.error));
                ui.add_space(8.0);
            }
            let status = if disabled { t.mesh_off } else { t.qr_join_retrying };
            ui.label(TypeRole::BodyMedium.style().rich_para(status, s.on_surface_variant));
        } else {
            ui.horizontal(|ui| {
                ui.add(LoadingIndicator::new().size(28.0));
                ui.label(TypeRole::BodyMedium.style().rich(t.tv_pair_connecting, s.on_surface_variant));
            });
        }
    });
    // Cancel and Escape must win on the very frame the service becomes ready.
    if response.action == Some(1) {
        active.start(m, out);
        ctx.request_repaint();
    } else if !open {
        mem.close_overlay(out);
    } else if active.waiting_mesh_start && m.enabled && m.running && m.error.is_none() {
        active.start(m, out);
        ctx.request_repaint();
    }
    true
}

fn dispatch_or_queue_join(
    state: &ViewState,
    mem: &mut MeshUi,
    pending: &PendingMeshJoin,
    action: QueuedJoinAction,
    out: &mut Vec<Command>,
) {
    super::add_device::close_pair_window(&mut mem.pair, out);
    super::add_device::close(&mut mem.add, out);
    mem.join_confirm_leave = None;
    let mut active = ActiveJoin {
        pending: pending.clone(),
        action,
        saw_enabled: false,
        waiting_mesh_start: false,
        working: false,
        error: None,
        stale_pairing: None,
    };
    active.start(&state.mesh, out);
    mem.active_join = Some(active);
}

fn host_hint_pill(ui: &mut Ui, t: &i18n::MeshStrings, host: Option<&str>) {
    let Some(host) = host.filter(|h| !h.is_empty()) else { return };
    let s = Theme::get(ui.ctx()).scheme;
    egui::Frame::NONE
        .fill(s.surface_container)
        .corner_radius(12)
        .inner_margin(egui::Margin::symmetric(10, 5))
        .show(ui, |ui| {
            let hint = format!("{} · {host}", t.lan_network_label);
            ui.add(egui::Label::new(TypeRole::LabelMedium.style().rich(hint, s.on_surface_variant)).truncate());
        });
    ui.add_space(12.0);
}

/// A link arriving over another page or modal must be answered only once,
/// even if the view still holds it on the next pass.
fn join_dialog(ctx: &egui::Context, state: &ViewState, mem: &mut MeshUi, out: &mut Vec<Command>) -> bool {
    // A new link wins even on the frame the previous attempt becomes ready.
    if let Some(pending) = &state.pending_mesh_join
        && mem.pending_join != Some(pending.seq)
    {
        mem.active_join = None;
        mem.join_confirm_leave = None;
    }
    if active_join_dialog(ctx, state, mem, out) {
        return true;
    }
    let Some(pending) = state.pending_mesh_join.as_ref().filter(|_| !crate::is_phone(ctx)) else {
        mem.pending_join = None;
        mem.join_confirm_leave = None;
        mem.answered_join = None;
        return false;
    };
    if mem.answered_join == Some(pending.seq) {
        return false;
    }
    mem.pending_join = Some(pending.seq);
    let loc = state.prefs.resolved_locale();
    let t = i18n::mesh_in(loc);
    let common = i18n::common_in(loc);
    let mut open = true;
    match pending.kind {
        MeshPendingKind::AdmitDevice => {
            if state.mesh.paired && state.mesh.awaiting_ring_key {
                let m = &state.mesh;
                let s = Theme::get(ctx).scheme;
                Dialog::new(("mesh-admit-await-key-dialog", pending.seq), t.awaiting_ring_key_title)
                    .max_width(440.0)
                    .action(common.close)
                    .show_with(ctx, &mut open, |ui| {
                        ui.add_space(16.0);
                        host_hint_pill(ui, t, pending.host_hint.as_deref());
                        ui.label(TypeRole::BodyMedium.style().rich_para(awaiting_ring_key_detail(m, loc), s.on_surface_variant));
                        ui.add_space(12.0);
                        if sync_ring_key_button(ui, m, loc, Style::Tonal, ("mesh-admit-sync", pending.seq)) {
                            out.push(Command::MeshSyncRingKey);
                        }
                    });
                if !open {
                    mem.clear_join(out);
                }
            } else if state.mesh.paired && !state.mesh.ring_holder {
                Dialog::new(("mesh-admit-guest-dialog", pending.seq), t.admit_device_title)
                    .supporting(t.guest_cannot_add)
                    .max_width(440.0)
                    .action(common.close)
                    .show(ctx, &mut open);
                if !open {
                    mem.clear_join(out);
                }
            } else {
                let s = Theme::get(ctx).scheme;
                let title = admit_title(pending, loc);
                let mut picked_scope: Option<MeshScope> = None;
                Dialog::new(("mesh-admit-device-dialog", pending.seq), title.as_str())
                    .max_width(440.0)
                    .action(common.cancel)
                    .show_with(ctx, &mut open, |ui| {
                        ui.add_space(16.0);
                        host_hint_pill(ui, t, pending.host_hint.as_deref());
                        ui.label(TypeRole::BodyMedium.style().rich_para(t.admit_device_body, s.on_surface_variant));
                        ui.add_space(16.0);
                        let width = ui.available_width();
                        if ui
                            .add(
                                Button::new(t.admit_as_owner)
                                    .style(Style::Filled)
                                    .size(Size::S)
                                    .min_width(width)
                                    .id_salt(("mesh-admit-owner", pending.seq)),
                            )
                            .clicked()
                        {
                            picked_scope = Some(MeshScope::Owner);
                        }
                        ui.add_space(8.0);
                        if ui
                            .add(
                                Button::new(t.admit_as_guest)
                                    .style(Style::Tonal)
                                    .size(Size::S)
                                    .min_width(width)
                                    .id_salt(("mesh-admit-guest", pending.seq)),
                            )
                            .clicked()
                        {
                            picked_scope = Some(MeshScope::Guest);
                        }
                    });
                if let Some(scope) = picked_scope {
                    dispatch_or_queue_join(state, mem, pending, QueuedJoinAction::Admit { scope }, out);
                } else if !open {
                    mem.clear_join(out);
                }
            }
        }
        MeshPendingKind::Invite if state.mesh.paired => {
            let s = Theme::get(ctx).scheme;
            let can_merge = state.mesh.ring_holder && !state.mesh.solo_empty && !state.mesh.nodes.is_empty();
            if can_merge {
                let mut merge = false;
                let mut switch_only = false;
                let count = state.mesh.nodes.len();
                let old_peer = state.mesh.nodes.iter().any(|n| {
                    n.version.as_deref().is_some_and(|v| {
                        let raw = v.trim().trim_start_matches('v');
                        let mut it = raw.split('.').filter_map(|x| x.parse::<u32>().ok());
                        match (it.next(), it.next(), it.next()) {
                            (Some(0), Some(major), Some(patch)) => (major, patch) < (2, 6),
                            (Some(major), ..) => major < 1,
                            _ => true,
                        }
                    })
                });
                let response = Dialog::new(("mesh-qr-merge-dialog", pending.seq), t.qr_already_paired_title)
                    .max_width(440.0)
                    .action(common.close)
                    .show_with(ctx, &mut open, |ui| {
                        ui.add_space(16.0);
                        host_hint_pill(ui, t, pending.host_hint.as_deref());
                        ui.label(TypeRole::BodyMedium.style().rich_para(t.merge_networks_body.replace("{n}", &count.to_string()), s.on_surface_variant));
                        if old_peer {
                            ui.add_space(8.0);
                            ui.label(TypeRole::LabelMedium.style().rich_para(t.merge_old_version_warning, s.on_surface_variant));
                        }
                        ui.add_space(16.0);
                        merge = ui.add(Button::new(t.merge_networks).style(Style::Filled).size(Size::S).min_width(ui.available_width()).id_salt(("mesh-merge", pending.seq))).clicked();
                        ui.add_space(8.0);
                        switch_only = ui.add(Button::new(t.switch_device_only).style(Style::Tonal).size(Size::S).min_width(ui.available_width()).id_salt(("mesh-switch", pending.seq))).clicked();
                    });
                if merge {
                    dispatch_or_queue_join(state, mem, pending, QueuedJoinAction::Merge, out);
                } else if switch_only {
                    dispatch_or_queue_join(state, mem, pending, QueuedJoinAction::LeaveAndJoin, out);
                } else if !open || response.action == Some(0) {
                    mem.clear_join(out);
                }
                return true;
            }
            let confirming = mem.join_confirm_leave == Some(pending.seq);
            let (title, body, cancel, confirm) = if confirming {
                (t.leave_and_join, t.leave_and_join_body, common.cancel, t.qr_join_confirm)
            } else {
                (t.qr_already_paired_title, t.qr_already_paired_body, common.close, t.leave_and_join)
            };
            let mut add = false;
            let response = Dialog::new(("mesh-qr-already-paired-dialog", pending.seq, confirming), title)
                .max_width(440.0)
                .action(cancel)
                .action(confirm)
                .show_with(ctx, &mut open, |ui| {
                    ui.add_space(16.0);
                    host_hint_pill(ui, t, pending.host_hint.as_deref());
                    ui.label(TypeRole::BodyMedium.style().rich_para(body, s.on_surface_variant));
                    if !confirming && !state.mesh.ring_holder {
                        ui.add_space(8.0);
                        ui.label(TypeRole::BodySmall.style().rich_para(t.merge_owner_required, s.on_surface_variant));
                    }
                    if !confirming && state.mesh.ring_holder {
                        ui.add_space(16.0);
                        add = ui.add(Button::new(t.add_device).icon(Icon::Add).style(Style::Tonal).size(Size::S).id_salt("mesh-qr-add")).clicked();
                    }
                });
            if add || (confirming && response.action == Some(1)) {
                mem.settings_open = false;
                mem.confirm_rotate = false;
                mem.confirm_leave = false;
                if add {
                    mem.clear_join(out);
                    super::add_device::close_pair_window(&mut mem.pair, out);
                    super::add_device::close(&mut mem.add, out);
                    super::add_device::open(ctx, &state.mesh, mem, None, super::add_device::AddTab::Connect, out);
                } else {
                    dispatch_or_queue_join(state, mem, pending, QueuedJoinAction::LeaveAndJoin, out);
                }
            } else if response.action == Some(1) {
                mem.join_confirm_leave = Some(pending.seq);
                ctx.request_repaint();
            } else if confirming && response.action == Some(0) {
                mem.join_confirm_leave = None;
                ctx.request_repaint();
            } else if !open {
                mem.clear_join(out);
            }
        }
        MeshPendingKind::Invite => {
            mem.join_confirm_leave = None;
            let s = Theme::get(ctx).scheme;
            let response = Dialog::new(("mesh-qr-join-dialog", pending.seq), t.qr_join_title)
                .max_width(440.0)
                .action(t.qr_join_cancel)
                .action(t.qr_join_confirm)
                .show_with(ctx, &mut open, |ui| {
                    ui.add_space(16.0);
                    host_hint_pill(ui, t, pending.host_hint.as_deref());
                    ui.label(TypeRole::BodyMedium.style().rich_para(t.qr_join_body, s.on_surface_variant));
                });
            if response.action == Some(1) {
                dispatch_or_queue_join(state, mem, pending, QueuedJoinAction::Join, out);
            } else if !open {
                mem.clear_join(out);
            }
        }
    }
    true
}

/// «Переименовать»: the name this device goes by everywhere (empty: the
/// computer's own), or the one this computer shows for another.
fn rename_dialog(ui: &mut Ui, state: &ViewState, mem: &mut MeshUi, out: &mut Vec<Command>) {
    let loc = state.prefs.resolved_locale();
    let Some(d) = mem.rename.as_mut() else { return };
    let ctx = ui.ctx().clone();
    let mut open = true;
    let mut submitted = false;
    // This device may go back to the computer's name; another needs one.
    let can = d.node.is_none() || !d.name.trim().is_empty();
    let r = Dialog::new("mesh-rename-dialog", i18n::common_in(loc).rename)
        .max_width(400.0)
        .action(i18n::common_in(loc).cancel)
        .action_with(DialogAction::new(i18n::common_in(loc).save).enabled(can))
        .show_with(&ctx, &mut open, |ui| {
            ui.add_space(16.0);
            let mut f = TextField::new(&mut d.name, i18n::mesh_in(loc).name_label).width(ui.available_width()).request_focus(d.focus).id_salt("mesh-rename-field");
            if d.empty_name {
                f = f.placeholder(i18n::mesh_in(loc).kind_pc);
            } else if let Some(p) = &d.placeholder {
                f = f.placeholder(p.clone());
            }
            let f = f.show(ui);
            d.focus = false;
            submitted = f.submitted;
        });
    if (r.action == Some(1) || submitted) && can {
        out.push(Command::MeshRename { node_id: d.node.clone(), name: d.name.trim().to_owned() });
        mem.rename = None;
    } else if r.action.is_some() || r.dismissed || !open {
        mem.rename = None;
    }
}

/// «Избранное»: how much the device may fill and what it keeps — «Любимые»
/// and any playlists.
fn favorites_dialog(ui: &mut Ui, state: &ViewState, mem: &mut MeshUi, out: &mut Vec<Command>) {
    let loc = state.prefs.resolved_locale();
    let Some(d) = mem.favorites.as_mut() else { return };
    let ctx = ui.ctx().clone();
    let s = Theme::get(&ctx).scheme;
    let mut open = true;
    let lists: Vec<(PlaylistId, String)> = state.library.playlists.iter().filter(|p| p.id != LIKED_PLAYLIST).map(|p| (p.id, p.name.clone())).collect();
    let r = Dialog::new("mesh-favorites-dialog", d.name.clone())
        .max_width(440.0)
        .action(i18n::common_in(loc).cancel)
        .action_with(DialogAction::new(i18n::common_in(loc).save))
        .show_with(&ctx, &mut open, |ui| {
            ui.add_space(16.0);
            let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::hover());
            ui.painter().text(row.left_center(), egui::Align2::LEFT_CENTER, i18n::mesh_in(loc).favorites, TypeRole::LabelLarge.font_id(), s.on_surface_variant);
            ui.painter().text(row.right_center(), egui::Align2::RIGHT_CENTER, format!("{} {}", d.cap_gb, i18n::common_in(loc).gb), TypeRole::TitleMedium.font_id(), s.on_surface);
            ui.add_space(8.0);
            let span = (FAVORITES_CAP_MAX_GB - FAVORITES_CAP_MIN_GB) as f32;
            let frac = (d.cap_gb - FAVORITES_CAP_MIN_GB) as f32 / span;
            let o = Slider::new("mesh-favorites-cap", frac)
                .width(ui.available_width())
                .value_label(move |v| format!("{} {}", cap_at(v, span), i18n::common_in(loc).gb))
                .show(ui);
            if let Some(v) = o.dragging.or(o.committed) {
                d.cap_gb = cap_at(v, span);
            }
            ui.add_space(12.0);
            check_row(ui, "mesh-favorites-liked", i18n::mesh_in(loc).liked, &mut d.liked);
            egui::ScrollArea::vertical().id_salt("mesh-favorites-lists").max_height(240.0).auto_shrink([false, true]).show(ui, |ui| {
                for (id, name) in &lists {
                    let mut on = d.playlists.contains(id);
                    if check_row(ui, ("mesh-favorites-list", *id), name, &mut on) {
                        if on {
                            d.playlists.push(*id);
                        } else {
                            d.playlists.retain(|p| p != id);
                        }
                    }
                }
            });
        });
    if r.action == Some(1) {
        out.push(Command::MeshSetProfile { node_id: d.node.clone(), profile: MeshProfile::Favorites { cap_bytes: d.cap_gb * GB } });
        out.push(Command::MeshSetPins { node_id: d.node.clone(), pins: MeshPins { liked: d.liked, playlists: d.playlists.clone() } });
        mem.favorites = None;
    } else if r.action.is_some() || r.dismissed || !open {
        mem.favorites = None;
    }
}

/// The cap at `v` of the slider, in whole GiB.
fn cap_at(v: f32, span: f32) -> u64 {
    FAVORITES_CAP_MIN_GB + (v.clamp(0.0, 1.0) * span).round() as u64
}

/// A checkbox and its name, the name a click target too. True when it
/// changed.
fn check_row(ui: &mut Ui, salt: impl egui::AsId + Copy, name: &str, on: &mut bool) -> bool {
    let s = Theme::get(ui.ctx()).scheme;
    let was = *on;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        ui.add(Checkbox::new(on).label(name).id_salt(("check", salt)));
        let l = ui.add(egui::Label::new(TypeRole::BodyLarge.style().rich(name, s.on_surface)).truncate().sense(Sense::click()));
        if l.clicked() {
            *on = !*on;
        }
    });
    *on != was
}

/// «Забыть» stopped by the check made at that moment: originals have their
/// only copy on that device (or the check failed). It asks; the answer goes
/// once.
fn forget_dialog(ui: &mut Ui, state: &ViewState, mem: &mut MeshUi, out: &mut Vec<Command>) {
    let loc = state.prefs.resolved_locale();
    let Some(d) = state.mesh.forget_ask.as_ref() else {
        mem.answered = None;
        mem.forget_open = None;
        return;
    };
    if mem.answered.as_deref() == Some(d.node_id.as_str()) {
        mem.forget_open = None;
        return;
    }
    mem.forget_open = Some(d.node_id.clone());
    let ctx = ui.ctx().clone();
    let mut open = true;
    let r = Dialog::new("mesh-forget-dialog", i18n::mesh::fmt_forget_in(loc, &d.name))
        .icon(Icon::Error)
        .supporting(i18n::mesh::fmt_forget_text_in(loc, d.originals))
        .max_width(420.0)
        .action(i18n::common_in(loc).cancel)
        .action_with(
            DialogAction::new(i18n::mesh_in(loc).forget_anyway)
                .cooldown(crate::components::dialog::DESTRUCTIVE_COOLDOWN_S),
        )
        .show_with(&ctx, &mut open, |_| {});
    let answer = if r.action == Some(1) {
        Some(true)
    } else if r.action.is_some() || r.dismissed || !open {
        Some(false)
    } else {
        None
    };
    if let Some(forget) = answer {
        out.push(Command::MeshForgetAnswer { node_id: d.node_id.clone(), forget });
        mem.answered = Some(d.node_id.clone());
        mem.forget_open = None;
    }
}

/// What the forget's dialog says: how many originals only that device
/// holds, or that it could not be checked.
#[cfg(test)]
fn forget_text(originals: Option<u64>) -> String {
    i18n::mesh::fmt_forget_text_in(i18n::Locale::Ru, originals)
}

#[cfg(test)]
mod tests {
    use nikgob_view::{MeshCopy, MeshPlaying, MeshStorage};

    use super::*;

    #[test]
    fn only_old_headless_peers_need_a_manual_upgrade() {
        assert_eq!(parse_semver(" v0.2.8-rc.2+build.5 "), Some(((0, 2, 8), false)));
        assert_eq!(parse_semver("0.2.9-rc.1"), Some(((0, 2, 9), false)));
        assert_eq!(parse_semver("0.2.9+linux"), Some(((0, 2, 9), true)));
        assert_eq!(parse_semver("0.2.9+linux-musl"), Some(((0, 2, 9), true)));
        assert_eq!(parse_semver("0.2"), None);
        assert_eq!(parse_semver("0.2.4.1"), None);
        assert_eq!(parse_semver("0.2.9-"), None);
        assert_eq!(parse_semver("0.2.dev"), None);
        for kind in MeshKind::ALL {
            let daemon = matches!(kind, MeshKind::Pi | MeshKind::Server);
            let mut n = MeshNodeView { kind, ..Default::default() };
            assert!(!is_legacy_daemon(&n));
            n.online = true;
            assert_eq!(is_legacy_daemon(&n), daemon);
            n.update = Some(MeshPeerUpdate::default());
            assert!(!is_legacy_daemon(&n));
            for online in [false, true] {
                n.online = online;
                for (version, old_semver) in [
                    ("v0.2.8-rc.1", true),
                    ("0.2.9-rc.1", true),
                    ("0.2.9", false),
                    ("0.2.9+linux", false),
                    ("0.2.10+linux", false),
                    ("dev", false),
                ] {
                    n.version = Some(version.into());
                    n.update = None;
                    assert_eq!(is_legacy_daemon(&n), daemon && old_semver, "{kind:?} {version}");
                    // Peers that already publish Presence.update are modern even with can_update == false.
                    n.update = Some(MeshPeerUpdate::default());
                    assert!(!is_legacy_daemon(&n), "{kind:?} {version}");
                    n.update = Some(MeshPeerUpdate {
                        can_update: true,
                        status: MeshPeerUpdateStatus::Available { version: "0.2.10".into() },
                        ..Default::default()
                    });
                    assert!(!is_legacy_daemon(&n));
                    assert_eq!(peer_updater(&n).is_some(), daemon, "{kind:?}");
                    assert_eq!(peer_update_target(&n, true), daemon.then_some("0.2.10"));
                }
            }
        }
    }

    #[test]
    fn update_choices_expire_on_ack_or_timeout_and_dismissals_follow_the_exact_error() {
        let mut mesh = MeshView::default();
        let mut mem = MeshUi::default();
        for (id, kind) in [("pi", MeshKind::Pi), ("server", MeshKind::Server)] {
            mesh.nodes.push(MeshNodeView {
                id: id.into(),
                kind,
                update: Some(MeshPeerUpdate {
                    can_update: true,
                    auto_update: false,
                    status: MeshPeerUpdateStatus::Error { message: "E1".into() },
                }),
                ..Default::default()
            });
            mem.auto_update_sent.push((id.into(), true, 1.0));
            mem.dismissed_update_errors.push((id.into(), "E1".into()));
        }
        mem.reconcile_updates(&mesh, 2.0);
        assert_eq!(mem.auto_update_sent.len(), 2);
        assert_eq!(mem.dismissed_update_errors.len(), 2);
        let pi = mesh.nodes[0].update.as_mut().unwrap();
        pi.auto_update = true;
        pi.status = MeshPeerUpdateStatus::Error { message: "E2".into() };
        mem.reconcile_updates(&mesh, 2.5);
        assert_eq!(mem.auto_update_sent, [("server".into(), true, 1.0)]);
        assert_eq!(mem.dismissed_update_errors, [("server".into(), "E1".into())]);
        mesh.nodes[1].update.as_mut().unwrap().status = MeshPeerUpdateStatus::Checking;
        mem.reconcile_updates(&mesh, 1.0 + SENT_S);
        assert!(mem.auto_update_sent.is_empty());
        assert!(mem.dismissed_update_errors.is_empty());
    }

    #[test]
    fn closing_settings_and_security_prompts_never_confirms_them() {
        let mut mem = MeshUi::default();
        let m = MeshView { name_setting: "Studio".into(), paired: true, ring_holder: true, ..Default::default() };
        let mut out = Vec::new();
        mem.open_settings(&m);
        assert!(mem.has_overlay());
        assert_eq!(mem.name_draft, "Studio");
        assert!(mem.close_overlay(&mut out));
        assert!(!mem.has_overlay());

        mem.open_settings(&m);
        mem.ask_leave();
        assert!(mem.confirm_leave && !mem.settings_open);
        assert!(mem.close_overlay(&mut out));
        mem.confirm_rotate = true;
        assert!(mem.has_overlay());
        assert!(mem.close_overlay(&mut out));
        assert!(!mem.has_overlay());
        assert!(out.is_empty());
    }

    const TICKET: &str = "nkm1abcdefghijklmn234567";

    struct DialogUi {
        ctx: egui::Context,
        width: f32,
        time: f64,
        state: ViewState,
        mem: MeshUi,
        out: Vec<Command>,
    }

    impl DialogUi {
        fn new(width: f32) -> Self {
            let ctx = egui::Context::default();
            let mut fonts = egui::FontDefinitions::default();
            crate::typography::install_fonts(&mut fonts);
            ctx.set_fonts(fonts);
            crate::icons::install(&ctx);
            Theme::default().install(&ctx);
            Self { ctx, width, time: 0.0, state: ViewState::default(), mem: MeshUi::default(), out: Vec::new() }
        }

        fn frame(&mut self, events: Vec<egui::Event>) -> Vec<egui::epaint::ClippedShape> {
            self.time += 0.2;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(self.width, 760.0))),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            self.ctx.run_ui(input, |ui| overlays(ui, &self.state, &mut self.mem, &mut self.out)).shapes
        }

        fn settled(&mut self) -> Vec<egui::epaint::ClippedShape> {
            for _ in 0..7 {
                self.frame(vec![]);
            }
            self.frame(vec![])
        }

        fn click(&mut self, label: &str) {
            let pos = text_rect(&self.settled(), label).center();
            self.frame(vec![egui::Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                self.frame(vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                }]);
            }
        }

        fn invite(&mut self, seq: u64, ticket: &str) {
            self.state.pending_mesh_join = Some(nikgob_view::PendingMeshJoin {
                seq,
                ticket: ticket.into(),
                kind: MeshPendingKind::Invite,
                host_hint: Some("192.168.1.42".into()),
                device_name: None,
            });
        }

        fn admit(&mut self, seq: u64, ticket: &str, device_name: Option<&str>) {
            self.state.pending_mesh_join = Some(nikgob_view::PendingMeshJoin {
                seq,
                ticket: ticket.into(),
                kind: MeshPendingKind::AdmitDevice,
                host_hint: Some("192.168.1.55".into()),
                device_name: device_name.map(str::to_owned),
            });
        }

        fn confirm(&mut self) {
            self.click(i18n::mesh_in(self.state.prefs.resolved_locale()).qr_join_confirm);
        }

        fn starting() -> Self {
            let mut ui = Self::new(1000.0);
            ui.invite(1, TICKET);
            ui.confirm();
            assert_eq!(ui.out, [Command::MeshSetEnabled(true)]);
            ui.out.clear();
            ui.state.mesh.enabled = true;
            ui
        }
    }

    fn text_rect(shapes: &[egui::epaint::ClippedShape], label: &str) -> Rect {
        shapes.iter().find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.text() == label => Some(t.galley.rect.translate(t.pos.to_vec2())),
            _ => None,
        }).unwrap_or_else(|| panic!("missing dialog label {label:?}"))
    }

    #[test]
    fn settings_fit_the_choices_and_keep_security_actions_together_when_possible() {
        for width in [1000.0, 360.0] {
            let mut ui = DialogUi::new(width);
            ui.state.mesh.paired = true;
            ui.state.mesh.ring_holder = true;
            ui.mem.open_settings(&ui.state.mesh);
            let shapes = ui.settled();
            let loc = ui.state.prefs.resolved_locale();
            let t = i18n::mesh_in(loc);
            let backup = text_rect(&shapes, t.cloud_backup_link);
            let note = text_rect(&shapes, i18n::settings_in(loc).mesh_keep_masters_note);
            assert!(note.bottom() < backup.top());
            for choice in i18n::mesh::keep_masters_choices_in(loc) {
                let rect = text_rect(&shapes, choice);
                assert!(rect.left() >= 0.0 && rect.right() <= width && rect.bottom() < note.top());
            }
            let leave = text_rect(&shapes, t.leave_network);
            let rotate = text_rect(&shapes, t.rotate_key);
            let close = text_rect(&shapes, i18n::common_in(loc).close);
            assert!(backup.bottom() < leave.top());
            if width > 440.0 {
                assert!(leave.right() < rotate.left() && (leave.center().y - rotate.center().y).abs() < 1.0);
            } else {
                assert!(leave.bottom() < rotate.top());
            }
            assert!(rotate.bottom() < close.top() && close.center().y - rotate.center().y <= 66.0);
        }
    }

    #[test]
    fn desktop_links_wait_for_confirmation_and_only_clear_once_per_sequence() {
        let mut ui = DialogUi::new(1000.0);
        for seq in [1, 2] {
            ui.state.mesh.paired = seq == 2;
            ui.invite(seq, TICKET);
            ui.frame(vec![]);
            assert!(ui.mem.has_overlay());
            assert!(ui.out.is_empty());
            assert!(ui.mem.close_overlay(&mut ui.out));
            ui.frame(vec![]);
            assert!(!ui.mem.has_overlay());
            assert_eq!(ui.out, [Command::ClearPendingMeshJoin { seq }]);
            ui.out.clear();
        }
        crate::set_phone(&ui.ctx, true);
        ui.invite(3, TICKET);
        ui.frame(vec![]);
        assert!(!ui.mem.has_overlay());
        assert!(ui.out.is_empty());
    }

    #[test]
    fn confirming_qr_join_enables_mesh_and_waits_until_running() {
        let mut ui = DialogUi::starting();
        ui.frame(vec![]);
        assert!(ui.mem.has_overlay());
        assert!(ui.out.is_empty());

        ui.state.mesh.running = true;
        ui.frame(vec![]);
        ui.frame(vec![]);
        assert_eq!(ui.out, [Command::MeshJoin { ticket: TICKET.into() }]);
        assert!(ui.mem.has_overlay());
    }

    #[test]
    fn running_mesh_joins_once_even_if_the_view_still_holds_the_invitation() {
        let mut ui = DialogUi::new(1000.0);
        ui.state.mesh.enabled = true;
        ui.state.mesh.running = true;
        ui.invite(3, TICKET);
        ui.confirm();
        ui.frame(vec![]);
        assert_eq!(ui.out, [Command::MeshJoin { ticket: TICKET.into() }]);
        assert!(ui.mem.has_overlay());
        ui.out.clear();
        ui.state.mesh.pairing = MeshPairing::Working;
        let loc = ui.state.prefs.resolved_locale();
        let t = i18n::mesh_in(loc);
        let shapes = ui.settled();
        text_rect(&shapes, t.tv_pair_connecting);
        text_rect(&shapes, t.qr_join_cancel);
        text_rect(&shapes, &format!("{} · 192.168.1.42", t.lan_network_label));
        assert!(ui.out.is_empty());

        let err = MeshPairingError::NoLink;
        ui.state.mesh.pairing = MeshPairing::Failed(err.clone());
        text_rect(&ui.settled(), &err.text_in(loc));
        assert_eq!(ui.out, [Command::MeshClearPairing]);
        ui.out.clear();
        ui.click(i18n::common_in(loc).retry);
        // The previous failure is still visible until the worker catches up.
        text_rect(&ui.settled(), t.tv_pair_connecting);
        assert_eq!(ui.out, [Command::MeshJoin { ticket: TICKET.into() }]);
        ui.out.clear();
        ui.state.mesh.pairing = MeshPairing::Working;
        ui.frame(vec![]);
        ui.state.mesh.pairing = MeshPairing::Done { node_id: "Laptop".into() };
        ui.settled();
        assert_eq!(ui.out, [Command::ClearPendingMeshJoin { seq: 3 }, Command::MeshClearPairing]);
        assert!(!ui.mem.has_overlay_for(&ui.ctx, &ui.state));
    }

    #[test]
    fn cancelling_work_or_closing_a_failure_answers_once() {
        for failed in [false, true] {
            let mut ui = DialogUi::new(1000.0);
            ui.state.prefs.language = i18n::LangPref::En;
            ui.state.mesh.enabled = true;
            ui.state.mesh.running = true;
            ui.state.mesh.pairing = MeshPairing::Done { node_id: "old".into() };
            ui.invite(4, TICKET);
            ui.confirm();
            ui.out.clear();
            let loc = ui.state.prefs.resolved_locale();
            let t = i18n::mesh_in(loc);
            text_rect(&ui.settled(), t.tv_pair_connecting);
            assert!(ui.out.is_empty());
            ui.state.mesh.pairing = MeshPairing::Working;
            ui.frame(vec![]);
            if failed {
                ui.state.mesh.pairing = MeshPairing::FailedWrongCode;
                let wrong = MeshPairingError::Refused(nikgob_view::MeshRefusal::WrongCode);
                text_rect(&ui.settled(), &wrong.text_in(loc));
                ui.state.mesh.pairing = MeshPairing::Idle;
                ui.click(i18n::common_in(loc).close);
            } else {
                ui.click(t.qr_join_cancel);
            }
            ui.frame(vec![]);
            assert_eq!(ui.out, [Command::MeshClearPairing, Command::ClearPendingMeshJoin { seq: 4 }]);
            assert!(!ui.mem.has_overlay());
        }
    }

    #[test]
    fn new_invitation_wins_even_on_the_frame_mesh_finishes_starting() {
        let mut ui = DialogUi::starting();
        ui.state.mesh.error = Some(nikgob_view::MeshServiceError::Network("bind failed".into()));
        ui.frame(vec![]);
        ui.invite(2, "replacement");
        ui.state.mesh.error = None;
        ui.state.mesh.running = true;
        ui.frame(vec![]);
        assert!(ui.out.is_empty());
        assert_eq!(ui.mem.pending_join, Some(2));
        assert!(ui.mem.active_join.is_none());
        ui.confirm();
        assert_eq!(ui.out, [Command::MeshJoin { ticket: "replacement".into() }]);
    }

    #[test]
    fn startup_error_stays_visible_until_recovery_or_cancel() {
        for cancel in [false, true] {
            let mut ui = DialogUi::starting();
            let loc = ui.state.prefs.resolved_locale();
            let t = i18n::mesh_in(loc);
            let error = nikgob_view::MeshServiceError::Network("bind failed".into());
            ui.state.mesh.error = Some(error.clone());
            let shapes = ui.settled();
            text_rect(&shapes, &error.text_in(loc));
            text_rect(&shapes, t.qr_join_retrying);
            assert!(ui.mem.has_overlay());
            assert!(ui.out.is_empty());
            if cancel {
                ui.click(t.qr_join_cancel);
                assert!(!ui.mem.has_overlay());
            }
            ui.state.mesh.error = None;
            ui.state.mesh.running = true;
            ui.frame(vec![]);
            ui.frame(vec![]);
            assert_eq!(ui.mem.has_overlay(), !cancel);
            if cancel {
                assert_eq!(ui.out, [Command::ClearPendingMeshJoin { seq: 1 }]);
            } else {
                assert_eq!(ui.out, [Command::MeshJoin { ticket: TICKET.into() }]);
            }
        }
    }

    #[test]
    fn cancelling_on_the_frame_mesh_starts_prevents_dispatch() {
        let mut ui = DialogUi::starting();
        let cancel = i18n::mesh_in(ui.state.prefs.resolved_locale()).qr_join_cancel;
        let pos = text_rect(&ui.settled(), cancel).center();
        let click = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        ui.frame(vec![egui::Event::PointerMoved(pos), click(true)]);
        ui.state.mesh.running = true;
        ui.frame(vec![click(false)]);
        ui.frame(vec![]);
        assert_eq!(ui.out, [Command::ClearPendingMeshJoin { seq: 1 }]);
        assert!(!ui.mem.has_overlay());
    }

    #[test]
    fn switching_mesh_off_during_startup_requires_a_retry_to_enable_it_again() {
        let mut ui = DialogUi::starting();
        ui.frame(vec![]);
        ui.state.mesh.enabled = false;
        ui.frame(vec![]);
        assert!(ui.out.is_empty());
        ui.click(i18n::common_in(ui.state.prefs.resolved_locale()).retry);
        assert_eq!(ui.out, [Command::MeshSetEnabled(true)]);
        ui.state.mesh.enabled = true;
        ui.state.mesh.running = true;
        ui.frame(vec![]);
        assert_eq!(ui.out, [Command::MeshSetEnabled(true), Command::MeshJoin { ticket: TICKET.into() }]);
    }

    #[test]
    fn every_kind_has_its_own_shape_and_icon() {
        let shapes: std::collections::HashSet<MaterialShape> = MeshKind::ALL.iter().map(|k| kind_shape(*k)).collect();
        let icons: std::collections::HashSet<Icon> = MeshKind::ALL.iter().map(|k| kind_icon(*k)).collect();
        assert_eq!(shapes.len(), MeshKind::ALL.len());
        assert_eq!(icons.len(), MeshKind::ALL.len());
    }

    #[test]
    fn storage_reads_as_numbers_and_a_full_disk_as_a_blocker() {
        let mut n = MeshNodeView { storage: Some(MeshStorage { used: 184 * GB + GB / 5, free: 500 * GB }), ..MeshNodeView::default() };
        assert_eq!(storage_line(&n), Some(("184 ГБ".to_owned(), false)));
        n.profile = MeshProfile::Favorites { cap_bytes: 25 * GB };
        n.storage = Some(MeshStorage { used: 18 * GB + 2 * GB / 5, free: 40 * GB });
        assert_eq!(storage_line(&n), Some(("18,4 / 25 ГБ".to_owned(), false)));
        n.storage = Some(MeshStorage { used: 18 * GB, free: GB });
        assert_eq!(storage_line(&n), Some(("Мало места: свободно 1 ГБ".to_owned(), true)));
        n.profile = MeshProfile::SoundOnly;
        assert_eq!(storage_line(&n), None, "nothing stored, nothing said");
        let st = StorageView { known: true, library: 184 * GB, masters: 112 * GB, disks: Vec::new(), ..StorageView::default() };
        assert_eq!(this_storage_line(&st).as_deref(), Some("296 ГБ · оригиналы 112 ГБ"), "the whole, as the other devices show it");
        let st = StorageView { known: true, library: 4 * GB + 4 * GB / 5, masters: 11 * GB, disks: Vec::new(), ..StorageView::default() };
        assert_eq!(this_storage_line(&st).as_deref(), Some("15,8 ГБ · оригиналы 11 ГБ"));
        assert_eq!(this_storage_line(&StorageView::default()), None);
        assert_eq!(fraction_in(nikgob_core::i18n::Locale::Ru, 512 << 20, 25 * GB), "512 МБ / 25 ГБ");
        assert_eq!(fraction_in(nikgob_core::i18n::Locale::En, 512 << 20, 25 * GB), "512 MB / 25 GB");
    }

    #[test]
    fn files_on_their_way_show_how_much_came() {
        let t = MeshTransfer { done: GB + GB / 5, total: 27 * GB + 3 * GB / 5, paused: false, speed: 0 };
        let none = StorageView::default();
        let fav = MeshProfile::Favorites { cap_bytes: 25 * GB };
        let mut n = MeshNodeView { storage: Some(MeshStorage { used: 0, free: 197 * GB }), transfer: Some(t), profile: fav, ..MeshNodeView::default() };
        let (bar, line) = node_bar_and_line(&n, &none);
        assert_eq!(line, Some(("1,2 из 27,6 ГБ".to_owned(), false)));
        assert!(bar.is_some_and(|(f, _)| (f - 1.2 / 27.6).abs() < 0.01), "{bar:?}");
        assert_eq!(transfer_line(&MeshTransfer { done: 300 << 20, total: 2 * GB, ..t }), "300 МБ из 2 ГБ");
        n.storage = Some(MeshStorage { used: 18 * GB, free: GB });
        assert!(node_bar_and_line(&n, &none).1.is_some_and(|(_, error)| error), "a full disk still says so");
        // A full copy: how much of this computer's music is there, whether
        // files come now or not.
        // «16,2 ГБ · оригиналы 11,4 ГБ» here: the originals are of the 16,2.
        let here = StorageView { known: true, library: 4 * GB + 4 * GB / 5, masters: 11 * GB + 2 * GB / 5, disks: Vec::new(), ..StorageView::default() };
        n.profile = MeshProfile::Full;
        n.transfer = None;
        n.storage = Some(MeshStorage { used: 14 * GB, free: 197 * GB });
        let (bar, line) = node_bar_and_line(&n, &here);
        assert_eq!(line, Some(("14 из 16,2 ГБ".to_owned(), false)));
        assert!(bar.is_some_and(|(f, _)| (f - 14.0 / 16.2).abs() < 0.01), "{bar:?}");
        n.storage = Some(MeshStorage { used: 2 * GB, free: 197 * GB });
        n.profile = MeshProfile::Library;
        assert_eq!(node_bar_and_line(&n, &here).1, Some(("2 из 4,8 ГБ".to_owned(), false)));
        n.storage = Some(MeshStorage { used: 16 * GB + GB / 5, free: 197 * GB });
        n.profile = MeshProfile::Full;
        assert_eq!(node_bar_and_line(&n, &here).1, Some(("16,2 ГБ".to_owned(), false)), "all there: what it holds");
    }

    /// The plan's numbers, once there are any, win over the disk's use:
    /// files the device has beyond its plan and the ones it lacks are
    /// neither counted nor missed, and a plan nearly done is said as it is.
    #[test]
    fn the_plans_numbers_win_over_the_disks_use() {
        let none = StorageView::default();
        let mut n = MeshNodeView {
            profile: MeshProfile::Full,
            storage: Some(MeshStorage { used: 15 * GB, free: 100 * GB }),
            copy: Some(MeshCopy { done: 14 * GB, goal: 16 * GB }),
            ..MeshNodeView::default()
        };
        let (bar, line) = node_bar_and_line(&n, &none);
        assert_eq!(line, Some(("14 из 16 ГБ".to_owned(), false)));
        assert!(bar.is_some_and(|(f, _)| (f - 14.0 / 16.0).abs() < 0.001), "{bar:?}");
        // 98 and 99 of 100 are not «all there»: the plan's numbers stay,
        // whatever the disk holds.
        n.copy = Some(MeshCopy { done: 98 * GB, goal: 100 * GB });
        n.storage = Some(MeshStorage { used: 150 * GB, free: 100 * GB });
        let (bar, line) = node_bar_and_line(&n, &none);
        assert_eq!(line, Some(("98 из 100 ГБ".to_owned(), false)));
        assert!(bar.is_some_and(|(f, _)| (f - 0.98).abs() < 0.001), "{bar:?}");
        n.copy = Some(MeshCopy { done: 99 * GB + GB / 2, goal: 100 * GB });
        assert_eq!(node_bar_and_line(&n, &none).1, Some(("99,5 из 100 ГБ".to_owned(), false)));
        // There: the disk's line, as before.
        n.copy = Some(MeshCopy { done: 100 * GB, goal: 100 * GB });
        n.storage = Some(MeshStorage { used: 16 * GB + GB / 2, free: 100 * GB });
        let (bar, line) = node_bar_and_line(&n, &none);
        assert_eq!(line, Some(("16,5 ГБ".to_owned(), false)));
        assert!(bar.is_some_and(|(f, _)| (f - 16.5 / 116.5).abs() < 0.01), "{bar:?}");
        // Not counted here: the disk's use against this computer's music
        // still says, and over its goal it is all there.
        n.copy = None;
        let here = StorageView { known: true, library: 4 * GB, masters: 2 * GB, disks: Vec::new(), ..StorageView::default() };
        assert_eq!(node_bar_and_line(&n, &here).1, Some(("16,5 ГБ".to_owned(), false)));
        // A device's own word of an empty plan is no disk comparison.
        n.copy = Some(MeshCopy { done: 0, goal: 0 });
        assert_eq!(node_bar_and_line(&n, &here).1, Some(("16,5 ГБ".to_owned(), false)));
    }

    #[test]
    fn a_device_plays_only_while_online_and_not_paused() {
        let mut n = MeshNodeView { online: true, playing: Some(MeshPlaying { paused: false, ..MeshPlaying::default() }), ..MeshNodeView::default() };
        assert_eq!(node_look(&n), Look { online: true, playing: true });
        n.playing.as_mut().unwrap().paused = true;
        assert!(!node_look(&n).playing);
        n.online = false;
        assert_eq!(node_look(&n), Look::default());
    }

    /// The forget's question says how many originals would go, or that the
    /// check failed.
    #[test]
    fn the_forget_says_what_would_go() {
        assert_eq!(forget_text(Some(12)), "Только на этом устройстве лежат проверенные копии: 12 оригиналов FLAC.");
        assert_eq!(forget_text(Some(1)), "Только на этом устройстве лежат проверенные копии: 1 оригинал FLAC.");
        assert!(forget_text(None).starts_with("Не удалось проверить"));
    }

    #[test]
    fn the_cap_moves_in_whole_gigabytes() {
        let span = (FAVORITES_CAP_MAX_GB - FAVORITES_CAP_MIN_GB) as f32;
        assert_eq!(cap_at(0.0, span), FAVORITES_CAP_MIN_GB);
        assert_eq!(cap_at(1.0, span), FAVORITES_CAP_MAX_GB);
        assert_eq!(cap_at(2.0, span), FAVORITES_CAP_MAX_GB);
    }

    #[test]
    fn admit_device_link_dispatches_admit_join_ticket_with_selected_scope() {
        let join_ticket = "nkj1abcdefghijklmn234567";
        let mut ui = DialogUi::new(1000.0);
        ui.state.mesh.enabled = true;
        ui.state.mesh.running = true;
        ui.state.mesh.paired = true;
        ui.state.mesh.ring_holder = true;
        let loc = ui.state.prefs.resolved_locale();
        let t = i18n::mesh_in(loc);

        ui.admit(10, join_ticket, Some("Pixel 9"));
        let shapes = ui.settled();
        text_rect(&shapes, &i18n::mesh::fmt_admit_device_title_in(loc, "Pixel 9"));
        ui.click(t.admit_as_guest);
        assert_eq!(ui.out, [Command::MeshAdmitJoinTicket { ticket: join_ticket.into(), scope: MeshScope::Guest }]);
        assert!(ui.mem.has_overlay());
        ui.out.clear();
        ui.admit(14, join_ticket, Some("MacBook"));
        ui.click(t.admit_as_owner);
        assert_eq!(ui.out, [Command::MeshAdmitJoinTicket { ticket: join_ticket.into(), scope: MeshScope::Owner }]);
        assert!(ui.mem.has_overlay());
    }

    #[test]
    fn invite_while_paired_dispatches_atomic_leave_and_join() {
        let mut ui = DialogUi::new(1000.0);
        ui.state.mesh.enabled = true;
        ui.state.mesh.running = true;
        ui.state.mesh.paired = true;
        ui.state.mesh.ring_holder = true;
        let loc = ui.state.prefs.resolved_locale();
        let t = i18n::mesh_in(loc);

        ui.invite(11, TICKET);
        let shapes = ui.settled();
        text_rect(&shapes, t.add_device);
        text_rect(&shapes, t.qr_already_paired_body);
        text_rect(&shapes, &format!("{} · 192.168.1.42", t.lan_network_label));
        ui.state.mesh.ring_holder = false;
        assert!(!ui.settled().iter().any(|s| matches!(&s.shape, egui::Shape::Text(g) if g.galley.text() == t.add_device)));
        ui.click(t.leave_and_join);
        assert_eq!(ui.mem.join_confirm_leave, Some(11));
        text_rect(&ui.settled(), t.leave_and_join_body);
        ui.click(i18n::common_in(loc).cancel);
        assert_eq!(ui.mem.join_confirm_leave, None);
        ui.click(t.leave_and_join);
        assert!(ui.out.is_empty());
        ui.confirm();
        assert_eq!(ui.out, [Command::MeshLeaveAndJoin { ticket: TICKET.into() }]);
        assert!(ui.mem.has_overlay());
        ui.out.clear();
        ui.state.mesh.pairing = MeshPairing::Failed(MeshPairingError::NoLink);
        ui.state.mesh.running = false;
        ui.click(i18n::common_in(loc).retry);
        assert_eq!(ui.out, [Command::MeshClearPairing]);
        ui.state.mesh.running = true;
        ui.frame(vec![]);
        assert_eq!(ui.out.last(), Some(&Command::MeshLeaveAndJoin { ticket: TICKET.into() }));
        assert_eq!(ui.mem.pending_join, Some(11));
    }

    #[test]
    fn paired_holder_with_members_offers_merge_and_switch_only() {
        let mut ui = DialogUi::new(1000.0);
        ui.state.mesh.enabled = true;
        ui.state.mesh.running = true;
        ui.state.mesh.paired = true;
        ui.state.mesh.ring_holder = true;
        ui.state.mesh.solo_empty = false;
        ui.state.mesh.nodes.push(MeshNodeView { version: Some("0.2.5".into()), ..Default::default() });
        let t = i18n::mesh_in(ui.state.prefs.resolved_locale());

        ui.invite(12, TICKET);
        text_rect(&ui.settled(), t.merge_networks);
        text_rect(&ui.settled(), t.switch_device_only);
        text_rect(&ui.settled(), t.merge_old_version_warning);
        ui.click(t.merge_networks);
        assert_eq!(ui.out, [Command::MeshMergeInto { ticket: TICKET.into() }]);

        let mut ui = DialogUi::new(1000.0);
        ui.state.mesh.enabled = true;
        ui.state.mesh.running = true;
        ui.state.mesh.paired = true;
        ui.state.mesh.ring_holder = true;
        ui.state.mesh.solo_empty = false;
        ui.state.mesh.nodes.push(MeshNodeView::default());
        ui.invite(13, TICKET);
        ui.click(t.switch_device_only);
        assert_eq!(ui.out, [Command::MeshLeaveAndJoin { ticket: TICKET.into() }]);
    }

    #[test]
    fn phone_profile_choices_keep_their_own_menu_indices() {
        let actions = |kind| profile_options(kind).iter().copied().map(profile_action).collect::<Vec<_>>();
        let phone = actions(MeshKind::Phone);
        assert_eq!(phone, [Act::Profile(MeshProfile::Library), Act::Favorites, Act::Profile(MeshProfile::SoundOnly)]);
        let pc = actions(MeshKind::Pc);
        assert_eq!(pc[0], Act::Profile(MeshProfile::Full));
        assert_eq!(pc[1..], phone);
        assert_eq!(profile_label(MeshProfile::Library, i18n::Locale::En), "Library");
    }

    #[test]
    fn admit_device_while_awaiting_ring_key_and_guest_handled_cleanly() {
        let join_ticket = "nkj1abcdefghijklmn234567";
        let mut ui = DialogUi::new(1000.0);
        ui.state.mesh.enabled = true;
        ui.state.mesh.running = true;
        ui.state.mesh.paired = true;
        ui.state.mesh.awaiting_ring_key = true;
        ui.state.mesh.online_holders = vec!["Studio PC".into()];
        let loc = ui.state.prefs.resolved_locale();
        let t = i18n::mesh_in(loc);

        ui.admit(12, join_ticket, Some("Laptop"));
        text_rect(&ui.settled(), &i18n::mesh::fmt_awaiting_ring_key_from_in(loc, "Studio PC"));
        ui.click(t.sync_ring_key_btn);
        assert_eq!(ui.out, [Command::MeshSyncRingKey]);
        ui.out.clear();
        ui.state.mesh.ring_key_sync_busy = true;
        text_rect(&ui.settled(), t.ring_key_sync_requested);
        ui.click(t.sync_ring_key_btn);
        ui.state.mesh.ring_key_sync_busy = false;
        ui.state.mesh.online_holders.clear();
        ui.state.mesh.outdated_holders = vec!["Studio PC".into()];
        text_rect(&ui.settled(), &i18n::mesh::fmt_ring_key_holder_outdated_in(loc, "Studio PC"));
        ui.state.mesh.outdated_holders.clear();
        text_rect(&ui.settled(), t.ring_key_holder_offline);
        assert!(ui.out.is_empty());
        assert_eq!(ui.mem.pending_join, Some(12));

        ui.state.mesh.awaiting_ring_key = false;
        ui.state.mesh.ring_holder = true;
        let shapes = ui.settled();
        text_rect(&shapes, t.admit_as_owner);
        text_rect(&shapes, t.admit_as_guest);
        assert!(ui.out.is_empty());
        ui.state.mesh.ring_holder = false;
        ui.state.mesh.my_scope = MeshScope::Guest;
        ui.admit(13, join_ticket, Some("Laptop"));
        let shapes = ui.settled();
        text_rect(&shapes, t.guest_cannot_add);
        ui.click(i18n::common_in(loc).close);
        assert_eq!(ui.out, [Command::ClearPendingMeshJoin { seq: 13 }]);
    }
}
