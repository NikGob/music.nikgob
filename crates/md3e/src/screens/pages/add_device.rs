//! Add Device keeps Mesh invitations, nearby codes, TV and installation
//! in one modal. Only the main view and installation can request an invite.

use std::sync::{Arc, Mutex, PoisonError};

use egui::{Align, Layout, Rect, Sense, Stroke, Ui, UiBuilder, pos2, vec2};
use nikgob_core::{i18n, releases::{self, LinuxBuild}};
use nikgob_view::{
    ApiAccess, ApiView, Command, MeshKind, MeshNearbyView, MeshPairing, MeshPairingError,
    MeshScope, MeshView, TvPairStatus, ViewState,
};

use super::mesh_ui::{self, Look, MeshUi};
use crate::screens::tv_pair_dialog::{self, TvPairForm, format_six_digits, pair_entry_with_id};
use crate::{
    Icon, Theme, TypeRole,
    components::{
        Button, ConnectedGroup, Divider, FilterChip, IconButton, LoadingIndicator, ModalWindow,
        Size, Style, TooltipExt, anim, modal_window, paint, paint::Radii, qr,
    },
    tokens::{shape, spacing, state},
};

const MAX_W: f32 = 440.0;
const WINDOW_INSETS: f32 = 2.0 * modal_window::SHELL_PADDING;
const HEADER_H: f32 = 40.0;
const HEADER_GAP: f32 = 12.0;
const CARD_PAD: f32 = 20.0;
const QR: f32 = 216.0;
const PASTE_ROW_H: f32 = 48.0;
const RENEW_BEFORE_MS: i64 = 60_000;
const RENEW_EVERY_S: f64 = 10.0;
const INVITE_WAIT_S: f64 = 5.0;
const COPIED_S: f64 = 2.5;
const DONE_SHOW_S: f64 = 1.4;

/// Entry points used by the desktop and screenshot automation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum AddTab {
    #[default]
    Connect,
    Tv,
    Install,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
enum SubView {
    #[default]
    Main,
    NearbyCode,
    Tv,
    Install,
}

#[derive(Default)]
enum Action {
    #[default]
    Stay,
    Close,
    Back,
    Nearby(String),
    Tv,
    Install,
    Leave,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Platform {
    #[default]
    Pi,
    Linux,
    Windows,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum UnpairedMode {
    #[default]
    JoinExisting,
    CreateNew,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CopyTarget {
    Invite,
    Command,
    Network,
    Lan,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Builds {
    linux: Vec<LinuxBuild>,
    linux_desktop: bool,
    windows: bool,
}

const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Default)]
pub(crate) struct AddState {
    open: bool,
    view: SubView,
    from: Option<Rect>,
    error: Option<MeshPairingError>,
    done_at: Option<f64>,
    guest: bool,
    unpaired_mode: UnpairedMode,
    paste_open: bool,
    focus_join: bool,
    pending_leave_join: Option<String>,
    join_text: String,
    invalid_ticket: bool,
    copied_at: Option<(CopyTarget, f64)>,
    requested: Option<MeshScope>,
    missing_since: Option<f64>,
    renewed_at: f64,
    platform: Platform,
    builds: Option<Arc<Mutex<Option<Builds>>>>,
    lan: Option<String>,
    stale: Option<MeshPairing>,
    tv: TvPairForm,
    nearby: PairState,
}

fn window_id() -> egui::Id {
    egui::Id::new("mesh-add-device")
}

pub(super) fn previous_result(m: &MeshView) -> Option<MeshPairing> {
    matches!(m.pairing, MeshPairing::Done { .. } | MeshPairing::Failed(_) | MeshPairing::FailedWrongCode)
        .then(|| m.pairing.clone())
}

fn start(ctx: &egui::Context, m: &MeshView, mem: &mut MeshUi, from: Option<Rect>, out: &mut Vec<Command>) {
    close_pair_window(&mut mem.pair, out);
    if !mem.add.open {
        ModalWindow::rewind(ctx, window_id());
        anim::snap_f32(ctx, window_id().with("paste-fold"), 0.0);
        anim::snap_f32(ctx, window_id().with("paste-full-h-anim"), PASTE_ROW_H);
        ctx.data_mut(|d| d.insert_temp(window_id().with("paste-full-h"), PASTE_ROW_H));
        anim::snap_f32(ctx, window_id().with("view-alpha"), 1.0);
        // Keep the TV deep-link sequence across modal sessions.
        let tv = std::mem::take(&mut mem.add.tv);
        mem.add = AddState { open: true, from, tv, stale: previous_result(m), ..Default::default() };
    }
}

pub(crate) fn open(ctx: &egui::Context, m: &MeshView, mem: &mut MeshUi, from: Option<Rect>, tab: AddTab, out: &mut Vec<Command>) {
    start(ctx, m, mem, from, out);
    let a = &mut mem.add;
    a.done_at = None;
    if tab != AddTab::Tv && m.pairing != MeshPairing::Working {
        out.push(Command::MeshClearPairing);
    }
    let next = match tab {
        AddTab::Connect => Action::Back,
        AddTab::Tv => Action::Tv,
        AddTab::Install => Action::Install,
    };
    transition(ctx, m, a, next, out);
}

pub(crate) fn is_open(a: &AddState) -> bool {
    a.open
}

pub(crate) fn close(a: &mut AddState, out: &mut Vec<Command>) -> bool {
    if !a.open {
        return false;
    }
    close_window(a, out);
    true
}

fn wanted_scope(a: &AddState) -> MeshScope {
    if a.guest { MeshScope::Guest } else { MeshScope::Owner }
}

fn transition(ctx: &egui::Context, m: &MeshView, a: &mut AddState, next: Action, out: &mut Vec<Command>) {
    let prev_view = a.view;
    match next {
        Action::Stay => return,
        Action::Close | Action::Leave => {
            close_window(a, out);
            return;
        }
        Action::Back => {
            match a.view {
                SubView::Tv => out.push(Command::ClearTvPair),
                SubView::NearbyCode => {
                    a.nearby = PairState::default();
                    a.stale = previous_result(m);
                }
                _ => {}
            }
            a.view = SubView::Main;
        }
        Action::Tv => {
            cancel_invite(a, out);
            a.tv.reset(true);
            a.view = SubView::Tv;
            out.push(Command::ClearTvPair);
        }
        Action::Install => {
            a.view = SubView::Install;
            if a.builds.is_none() {
                a.lan = lan_of(m);
                a.builds = Some(look_for_builds(ctx));
            }
        }
        Action::Nearby(id) => {
            let Some(n) = m.nearby.iter().find(|n| n.id == id) else { return };
            a.nearby = PairState::new(m, n, None);
            a.view = SubView::NearbyCode;
            out.push(Command::MeshClearPairing);
        }
    }
    if a.view != prev_view {
        let fade_id = window_id().with("view-alpha");
        anim::snap_f32(ctx, fade_id, 0.0);
        if a.view != SubView::Main {
            a.paste_open = false;
            anim::snap_f32(ctx, window_id().with("paste-fold"), 0.0);
            anim::snap_f32(ctx, window_id().with("paste-full-h-anim"), PASTE_ROW_H);
            ctx.data_mut(|d| d.insert_temp(window_id().with("paste-full-h"), PASTE_ROW_H));
        }
    }
    sync_invite(ctx, a, m, out);
    ctx.request_repaint();
}

fn cancel_invite(a: &mut AddState, out: &mut Vec<Command>) {
    if a.requested.take().is_some() {
        out.push(Command::MeshCancelInvite);
    }
    a.copied_at = None;
    a.missing_since = None;
}

/// The same gate protects the initial request, scope changes and timed renewal.
fn sync_invite(ctx: &egui::Context, a: &mut AddState, m: &MeshView, out: &mut Vec<Command>) {
    if !a.open || a.done_at.is_some() || matches!(a.view, SubView::Tv | SubView::NearbyCode) || m.pairing == MeshPairing::Working {
        return;
    }
    if !m.enabled || !m.can_pair() || (!m.paired && a.unpaired_mode != UnpairedMode::CreateNew && a.view != SubView::Install) {
        cancel_invite(a, out);
        return;
    }
    let now = anim::now(ctx);
    let scope = wanted_scope(a);
    let wall = wall_ms();
    if a.requested != Some(scope) || (needs_invite(m, scope, wall) && now - a.renewed_at >= RENEW_EVERY_S) {
        a.requested = Some(scope);
        a.renewed_at = now;
        a.missing_since = Some(now);
        a.copied_at = None;
        a.error = None;
        out.push(Command::MeshCreateInvite { scope });
    }
    if let Some(inv) = shown_invite(m, scope) {
        a.missing_since = None;
        let renew_in = inv.expires_ms.saturating_sub(wall).saturating_sub(RENEW_BEFORE_MS);
        ctx.request_repaint_after(std::time::Duration::from_millis(renew_in.clamp(1_000, 60_000) as u64));
    } else {
        a.missing_since.get_or_insert(now);
        ctx.request_repaint_after_secs(if now - a.renewed_at < INVITE_WAIT_S { 0.2 } else { 1.0 });
    }
}

/// Looks for the builds on a thread (the tarballs' checksums take a
/// moment the first time); the window draws again when they are known.
fn look_for_builds(ctx: &egui::Context) -> Arc<Mutex<Option<Builds>>> {
    let slot = Arc::new(Mutex::new(None));
    let (to, ctx) = (slot.clone(), ctx.clone());
    let started = std::thread::Builder::new().name("nikgob-builds".into()).spawn(move || {
        let found = find_builds();
        *to.lock().unwrap_or_else(PoisonError::into_inner) = Some(found);
        ctx.request_repaint();
    });
    if started.is_err() {
        *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(Builds::default());
    }
    slot
}

/// The builds of this version in the releases folder.
fn find_builds() -> Builds {
    let Some(dir) = releases::releases_dir() else { return Builds::default() };
    Builds {
        linux: releases::linux_builds(&dir, VERSION),
        linux_desktop: releases::find_in(&dir, &releases::linux_desktop_tarball(VERSION)).is_some(),
        windows: releases::find_in(&dir, &releases::windows_exe(VERSION)).is_some(),
    }
}

/// This computer's home address: the mesh's, else the route out.
fn lan_of(m: &MeshView) -> Option<String> {
    let mesh = m.this.addr.as_deref().and_then(|a| a.parse::<std::net::SocketAddr>().ok()).map(|a| a.ip()).filter(|ip| !ip.is_loopback() && !ip.is_unspecified());
    mesh.map(|ip| ip.to_string()).or_else(super::settings::lan_ip)
}

/// Where another device reaches the API: the address set, else this
/// computer's home address.
pub(crate) fn api_host(api: &ApiView, lan: Option<&str>) -> Option<String> {
    let ip = api.bind_ip();
    let host = if ip == "0.0.0.0" || ip == "::" || api.local_only() { lan?.to_owned() } else { ip };
    Some(if host.contains(':') { format!("[{host}]") } else { host })
}

/// The line that installs the headless player on Linux from `host`
/// (host:port): the script the API serves for the ticket's download key,
/// pinned by the checksum of exactly those bytes, run with the ticket.
pub(crate) fn install_line(host: &str, ticket: &str, builds: &[LinuxBuild]) -> String {
    let key = releases::download_key(ticket);
    let script = releases::install_script(host, &key, VERSION, builds);
    releases::install_command(host, &key, &releases::sha256_hex(script.as_bytes()), ticket)
}

/// Where Windows downloads this version of the player from `host`
/// (host:port).
pub(crate) fn windows_url(host: &str, ticket: &str) -> String {
    releases::windows_url(host, &releases::download_key(ticket), VERSION)
}

/// A bind error has no automatic fix.
#[cfg(test)]
fn api_blocker(api: &ApiView) -> Option<(String, Option<(&'static str, Command)>)> {
    api_blocker_in(api, i18n::mesh_in(i18n::Locale::Ru))
}

fn api_blocker_in(api: &ApiView, s: &i18n::MeshStrings) -> Option<(String, Option<(&'static str, Command)>)> {
    if !api.enabled {
        Some((s.api_off.to_owned(), Some((s.enable_lan_api, Command::SetApiEnabled(true)))))
    } else if api.local_only() {
        Some((s.local_only.to_owned(), Some((s.enable_home_network, Command::SetApiAccess(ApiAccess::Network)))))
    } else {
        api.error.clone().map(|e| (e, None))
    }
}

/// Why this computer cannot add a device now, in words.
#[cfg(test)]
fn cannot_pair(m: &MeshView) -> Option<String> {
    cannot_pair_in(m, i18n::Locale::Ru)
}

fn cannot_pair_in(m: &MeshView, loc: i18n::Locale) -> Option<String> {
    let s = nikgob_core::i18n::mesh_in(loc);
    if !m.enabled {
        Some(s.links_off.to_owned())
    } else if !m.running {
        Some(m.error.as_ref().map_or_else(|| s.mesh_not_running.to_owned(), |e| e.text_in(loc)))
    } else if m.paired && !m.ring_holder {
        Some(if m.is_guest() { s.guest_cannot_add } else { s.only_holder_adds }.to_owned())
    } else {
        None
    }
}

/// The modal keeps its header fixed and lets long lists scroll inside the card.
pub(crate) fn window(ui: &mut Ui, state: &ViewState, mem: &mut MeshUi, out: &mut Vec<Command>) {
    let ctx = ui.ctx().clone();
    let theme = Theme::get(&ctx);
    let m = &state.mesh;
    if !crate::is_phone(&ctx) {
        let open_tv = tv_pair_dialog::take_open_request(&ctx);
        if mem.add.tv.take_pending(state) {
            start(&ctx, m, mem, None, out);
            // take_pending has already filled the form with the TV code.
            cancel_invite(&mut mem.add, out);
            mem.add.done_at = None;
            mem.add.view = SubView::Tv;
        } else if open_tv {
            open(&ctx, m, mem, None, AddTab::Tv, out);
        }
    }
    let a = &mut mem.add;
    if a.open {
        match a.view {
            SubView::NearbyCode => {
                follow_pair(&mut a.nearby, m, out);
                if !a.nearby.open {
                    a.open = false;
                    cancel_invite(a, out);
                }
            }
            SubView::Tv => {}
            _ => {
                follow_pairing(a, m, anim::now(&ctx), out);
                sync_invite(&ctx, a, m, out);
            }
        }
    }

    let view = a.view;
    let open = a.open;
    let loc = state.prefs.resolved_locale();
    let height_spring = theme.motion.default_spatial.without_bounce();
    let has_paste_fold = view == SubView::Main
        && a.done_at.is_none()
        && m.paired
        && !m.awaiting_ring_key
        && !m.is_guest()
        && cannot_pair_in(m, loc).is_none();
    let paste_k = if has_paste_fold {
        anim::fraction(&ctx, window_id().with("paste-fold"), if a.paste_open { 1.0 } else { 0.0 }, height_spring).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let paste_full_h_key = window_id().with("paste-full-h");
    let paste_full_anim_id = window_id().with("paste-full-h-anim");
    if has_paste_fold && !a.paste_open && paste_k <= 0.001 {
        ctx.data_mut(|d| d.insert_temp(paste_full_h_key, PASTE_ROW_H));
        anim::snap_f32(&ctx, paste_full_anim_id, PASTE_ROW_H);
    }
    let raw_paste_h = ctx.data(|d| d.get_temp::<f32>(paste_full_h_key)).unwrap_or(PASTE_ROW_H);
    let paste_full_h = if has_paste_fold && paste_k > 0.001 {
        anim::f32(&ctx, paste_full_anim_id, raw_paste_h, height_spring).max(Size::S.height())
    } else {
        raw_paste_h
    };
    // Step in 2 dp increments so vertical centring (`min.y = (cy - h/2).round()`)
    // moves the top edge by -1 dp and the bottom row by +1 dp on every step,
    // preventing 1 px stair-step reversals near the tail of the spring.
    let fold_extra = if has_paste_fold && paste_k > 0.001 {
        let full_fold = ((spacing::S + paste_full_h) * 0.5).ceil() * 2.0;
        (full_fold * paste_k * 0.5).round() * 2.0
    } else {
        0.0
    };

    let has_invite = shown_invite(m, wanted_scope(a)).is_some();
    let pairing_working = m.pairing == MeshPairing::Working;
    let invite_late = a
        .missing_since
        .is_some_and(|at| anim::now(&ctx) - at > INVITE_WAIT_S);
    let height_key = window_id()
        .with("content-base")
        .with((
            view,
            a.done_at.is_some(),
            a.guest,
            a.platform as u8,
            a.unpaired_mode as u8,
            m.paired,
            m.awaiting_ring_key,
            m.nearby.len(),
        ))
        .with((a.error.is_some(), has_invite, pairing_working, invite_late));
    let known_base = ctx.data(|d| d.get_temp::<f32>(height_key));
    let initial = match view {
        SubView::Main => 430.0,
        SubView::Tv => 320.0,
        SubView::NearbyCode => 180.0,
        SubView::Install => 240.0,
    };
    let padding = WINDOW_INSETS + HEADER_H + HEADER_GAP + 2.0 * CARD_PAD;
    let base_height_id = window_id().with("base-height");
    let target_base = match known_base {
        Some(h) => h,
        None => anim::peek_f32(&ctx, base_height_id).unwrap_or(initial),
    };
    let base_h = anim::f32(&ctx, base_height_id, target_base, height_spring);
    let height = base_h + fold_extra + padding;
    let view_alpha = anim::fraction(&ctx, window_id().with("view-alpha"), 1.0, theme.motion.fast_effects).clamp(0.0, 1.0);
    let screen = ctx.content_rect();
    let compact = crate::is_phone(&ctx) || screen.width() < 520.0;
    let max_modal_h = screen.height() - if compact { 48.0 } else { 96.0 * 0.5 };
    let needs_scroll = (target_base + fold_extra + padding) > max_modal_h + 0.5;
    let shell = ModalWindow::new(window_id(), vec2(MAX_W, f32::INFINITY)).height(height).shell();
    let shell = match a.from {
        Some(from) => shell.origin(from),
        None => shell,
    };
    let mut next = Action::Stay;
    let busy = match view {
        SubView::Tv => matches!(state.tv_pair.status, TvPairStatus::Working),
        SubView::NearbyCode => a.nearby.sent || m.pairing == MeshPairing::Working,
        _ => false,
    };
    let dismissed = shell.show(&ctx, open, |ui, inner| {
        ui.spacing_mut().item_spacing.y = 0.0;
        next = header(ui, loc, view, busy);
        ui.add_space(HEADER_GAP);
        let card = Rect::from_min_max(ui.cursor().min, inner.max);
        paint::container(ui.painter(), card, Radii::all(24.0), theme.scheme.surface_container_high, Stroke::NONE);
        let room = card.shrink2(vec2(if card.width() < 380.0 { 12.0 } else { CARD_PAD }, CARD_PAD));
        if !room.is_positive() {
            return;
        }
        let mut body = ui.new_child(UiBuilder::new().max_rect(room).id_salt(("mesh-add-card", view)));
        body.shrink_clip_rect(card);
        if view_alpha < 0.999 {
            body.multiply_opacity(view_alpha);
        }
        let bar_vis = if needs_scroll {
            egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded
        } else {
            egui::scroll_area::ScrollBarVisibility::AlwaysHidden
        };
        let mut fold_drawn_h = 0.0_f32;
        let scroll = egui::ScrollArea::vertical()
            .id_salt(("mesh-add-scroll", view, a.done_at.is_some()))
            .scroll_bar_visibility(bar_vis)
            .auto_shrink([false, true])
            .max_height(room.height())
            .show(&mut body, |ui| {
                ui.set_width(ui.available_width());
                let action = match view {
                    SubView::Tv => {
                        if a.tv.show_body(ui, state, out) { Action::Close } else { Action::Stay }
                    }
                    SubView::NearbyCode => {
                        pair_body(ui, &mut a.nearby, m, loc, window_id().with("nearby"), out);
                        Action::Stay
                    }
                    SubView::Main => main_view_fold(ui, state, a, paste_k, fold_extra, &mut fold_drawn_h, out),
                    SubView::Install => {
                        if let Some(why) = cannot_pair_in(m, loc) {
                            error_line(ui, &why);
                        } else {
                            install(ui, state, a, anim::now(&ctx), out);
                        }
                        Action::Stay
                    }
                };
                if matches!(next, Action::Stay) {
                    next = action;
                }
            });
        let drawn_base = (scroll.content_size.y - fold_drawn_h).max(0.0).ceil();
        ctx.data_mut(|d| d.insert_temp(height_key, drawn_base));
        if open && known_base.is_none() {
            let had_any = anim::peek_f32(&ctx, base_height_id).is_some();
            if !had_any {
                anim::snap_f32(&ctx, base_height_id, drawn_base);
                ctx.request_discard("Fit add-device window to its content");
            } else {
                ctx.request_repaint();
            }
        } else if open && known_base.is_some_and(|prev| (prev - drawn_base).abs() >= 1.0) {
            ctx.request_repaint();
        }
    });
    if open {
        if dismissed {
            next = Action::Close;
        }
        let leave = matches!(next, Action::Leave);
        transition(&ctx, m, a, next, out);
        if leave {
            mem.ask_leave();
        }
    }
}

fn close_window(a: &mut AddState, out: &mut Vec<Command>) {
    a.open = false;
    cancel_invite(a, out);
    a.join_text.clear();
    a.pending_leave_join = None;
    a.paste_open = false;
    if a.view == SubView::Tv {
        out.push(Command::ClearTvPair);
    } else if a.done_at.is_none() {
        out.push(Command::MeshClearPairing);
    }
}

fn header(ui: &mut Ui, loc: i18n::Locale, view: SubView, busy: bool) -> Action {
    let t = i18n::mesh_in(loc);
    let s = Theme::get(ui.ctx()).scheme;
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), HEADER_H), Sense::hover());
    let mut right = ui.new_child(UiBuilder::new().max_rect(row).layout(Layout::right_to_left(Align::Center)));
    let close = IconButton::new(Icon::Close).size(Size::S).style(Style::Standard).tooltip(t.close_esc).id_salt("mesh-add-close");
    let close = right.add(close);
    let mut left = ui.new_child(UiBuilder::new().max_rect(row).layout(Layout::left_to_right(Align::Center)));
    let back = if view == SubView::Main {
        left.add_space(12.0);
        false
    } else {
        let back = IconButton::new(Icon::ArrowBack).size(Size::S).style(Style::Standard)
            .enabled(!busy).tooltip(i18n::common_in(loc).back).id_salt("mesh-add-back");
        left.add(back).clicked() && !busy
    };
    let title = match view {
        SubView::Main => t.add_device,
        SubView::NearbyCode => t.nearby_pair_title,
        SubView::Tv => t.kind_tv,
        SubView::Install => t.install,
    };
    let x = left.cursor().left();
    let text = mesh_ui::text_line(ui.painter(), title, TypeRole::TitleLarge, s.on_surface, close.rect.left() - x - 8.0);
    ui.painter().galley(pos2(x, row.center().y - text.size().y * 0.5), text, s.on_surface);
    if close.clicked() { Action::Close } else if back { Action::Back } else { Action::Stay }
}

fn error_line(ui: &mut Ui, text: &str) {
    let s = Theme::get(ui.ctx()).scheme;
    ui.add(egui::Label::new(TypeRole::BodyMedium.style().rich(text, s.error)).wrap());
}

/// The invite to show: the one held, if it makes what «Гость» asks for.
fn shown_invite(m: &MeshView, scope: MeshScope) -> Option<&nikgob_view::MeshInvite> {
    m.invite.as_ref().filter(|i| i.scope == scope && i.expires_ms > wall_ms() && !i.ticket.is_empty())
}

/// An open window wants another invite at `wall` (unix ms): none is held
/// (spent by a device that joined, gone with an expiry), it is of the
/// other scope, or it ends soon.
fn needs_invite(m: &MeshView, scope: MeshScope, wall: i64) -> bool {
    match &m.invite {
        None => true,
        Some(i) => i.scope != scope || i.ticket.is_empty() || i.expires_ms.saturating_sub(wall) <= RENEW_BEFORE_MS,
    }
}

fn wall_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(0))
}

/// Only consume results from the current session, once each.
fn follow_pairing(a: &mut AddState, m: &MeshView, now: f64, out: &mut Vec<Command>) {
    if a.done_at.is_some() || a.stale.as_ref() == Some(&m.pairing) {
        return;
    }
    a.stale = None;
    match &m.pairing {
        MeshPairing::Done { .. } => {
            cancel_invite(a, out);
            a.view = SubView::Main;
            a.done_at = Some(now);
            a.stale = Some(m.pairing.clone());
            a.error = None;
            a.invalid_ticket = false;
            a.join_text.clear();
            a.pending_leave_join = None;
            out.push(Command::MeshClearPairing);
        }
        MeshPairing::Failed(why) => {
            a.stale = Some(m.pairing.clone());
            a.error = Some(why.clone());
            out.push(Command::MeshClearPairing);
        }
        // The nearby device's window says it; this one never shows it.
        MeshPairing::FailedWrongCode => {
            a.stale = Some(m.pairing.clone());
            out.push(Command::MeshClearPairing);
        }
        _ => {}
    }
}

#[cfg(test)]
fn main_view(ui: &mut Ui, state: &ViewState, a: &mut AddState, out: &mut Vec<Command>) -> Action {
    let paste_k = if a.paste_open { 1.0 } else { 0.0 };
    let paste_full_h = ui
        .ctx()
        .data(|d| d.get_temp::<f32>(window_id().with("paste-full-h")))
        .unwrap_or(PASTE_ROW_H);
    let fold_extra = if a.paste_open { spacing::S + paste_full_h } else { 0.0 };
    let mut fold_drawn_h = 0.0;
    main_view_fold(ui, state, a, paste_k, fold_extra, &mut fold_drawn_h, out)
}

fn main_view_fold(
    ui: &mut Ui,
    state: &ViewState,
    a: &mut AddState,
    paste_k: f32,
    fold_extra: f32,
    fold_drawn_h: &mut f32,
    out: &mut Vec<Command>,
) -> Action {
    let m = &state.mesh;
    let loc = state.prefs.resolved_locale();
    let t = i18n::mesh_in(loc);
    let s = Theme::get(ui.ctx()).scheme;
    let mut next = Action::Stay;
    if let Some(at) = a.done_at {
        let remaining = DONE_SHOW_S - (anim::now(ui.ctx()) - at);
        if remaining > 0.0 && a.open {
            ui.ctx().request_repaint_after_secs(remaining as f32);
        }
        let done = ui.vertical_centered(|ui| {
            let (badge, _) = ui.allocate_exact_size(vec2(56.0, 56.0), Sense::hover());
            ui.painter().circle_filled(badge.center(), 28.0, s.primary_container);
            Icon::Check.widget(false, s.on_primary_container, 32.0).paint_at(ui, badge.shrink(12.0));
            ui.add_space(spacing::M);
            let connected = match loc {
                i18n::Locale::Ru => "Подключено",
                i18n::Locale::En => "Connected",
            };
            ui.label(TypeRole::TitleMedium.style().rich(connected, s.on_surface));
            ui.add_space(spacing::L);
            ui.add(Button::new(i18n::common_in(loc).done).size(Size::S).id_salt("mesh-add-done")).clicked()
        }).inner;
        return if done || remaining <= 0.0 { Action::Close } else { Action::Stay };
    }
    if m.paired && m.awaiting_ring_key {
        ui.label(TypeRole::TitleSmall.emphasized().rich(t.awaiting_ring_key_title, s.on_surface));
        ui.add_space(6.0);
        let detail = mesh_ui::awaiting_ring_key_detail(m, loc);
        ui.label(TypeRole::BodyMedium.style().rich_para(detail, s.on_surface_variant));
        ui.add_space(12.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(spacing::S, spacing::S);
            if mesh_ui::sync_ring_key_button(ui, m, loc, Style::Tonal, "mesh-add-sync-key") {
                out.push(Command::MeshSyncRingKey);
            }
            if ui.add(Button::new(t.leave_network).style(Style::Text).size(Size::S).id_salt("mesh-add-leave")).clicked() {
                next = Action::Leave;
            }
        });
    } else if m.enabled && m.running && m.paired && m.is_guest() {
        ui.label(TypeRole::BodyMedium.style().rich_para(t.guest_cannot_add, s.on_surface_variant));
        ui.add_space(8.0);
        if ui.add(Button::new(t.leave_network).style(Style::Text).size(Size::S).id_salt("mesh-add-leave")).clicked() {
            next = Action::Leave;
        }
    } else if let Some(why) = cannot_pair_in(m, loc) {
        ui.label(TypeRole::BodyMedium.style().rich_para(why, s.on_surface_variant));
        ui.add_space(8.0);
        if !m.enabled && m.configurable {
            if ui.add(Button::new(t.turn_on).style(Style::Tonal).size(Size::S).id_salt("mesh-add-enable")).clicked() {
                out.push(Command::MeshSetEnabled(true));
            }
        } else if m.paired && !m.ring_holder {
            if ui.add(Button::new(t.leave_network).style(Style::Text).size(Size::S).id_salt("mesh-add-leave")).clicked() {
                next = Action::Leave;
            }
        }
    } else {
        let mut error_shown = false;
        if !m.paired {
            ui.vertical_centered(|ui| {
                if let Some(mode) = unpaired_mode_picker(ui, t, a.unpaired_mode, m.pairing != MeshPairing::Working)
                    && mode != a.unpaired_mode
                {
                    a.unpaired_mode = mode;
                    a.error = None;
                    a.invalid_ticket = false;
                    a.pending_leave_join = None;
                    a.copied_at = None;
                    sync_invite(ui.ctx(), a, m, out);
                }
            });
            ui.add_space(spacing::M);
            match a.unpaired_mode {
                UnpairedMode::JoinExisting => join_me_view(ui, m, a, loc, out),
                UnpairedMode::CreateNew => error_shown = invite(ui, m, a, loc, out),
            }
        } else {
            error_shown = invite(ui, m, a, loc, out);
            ui.add_space(spacing::M);
            let arrow = if a.paste_open { Icon::ExpandLess } else { Icon::ExpandMore };
            let toggle = action_button(ui, t.connect_by_code_or_link, arrow)
                .style(Style::Text)
                .enabled(m.pairing != MeshPairing::Working)
                .id_salt("mesh-admit-toggle");
            ui.vertical_centered(|ui| {
                if ui.add(toggle).clicked() && m.pairing != MeshPairing::Working {
                    a.paste_open = !a.paste_open;
                    a.focus_join = a.paste_open;
                    a.error = None;
                    a.invalid_ticket = false;
                    a.pending_leave_join = None;
                }
            });
            if paste_k > 0.001 && (fold_extra > 0.0 || a.paste_open) {
                let start_y = ui.cursor().top();
                if a.paste_open && paste_k >= 0.999 {
                    ui.add_space(spacing::S);
                    let row_top = ui.cursor().top();
                    join_row(ui, m, a, loc, out);
                    let measured = (ui.cursor().top() - row_top).ceil().max(Size::S.height());
                    let key = window_id().with("paste-full-h");
                    let prev = ui.ctx().data(|d| d.get_temp::<f32>(key)).unwrap_or(PASTE_ROW_H);
                    if (measured - prev).abs() >= 1.0 {
                        ui.ctx().data_mut(|d| d.insert_temp(key, measured));
                        ui.ctx().request_repaint();
                    }
                    let used = ui.cursor().top() - start_y;
                    if fold_extra > used {
                        ui.add_space(fold_extra - used);
                    }
                    *fold_drawn_h = ui.cursor().top() - start_y;
                } else {
                    let gap = (spacing::S * paste_k).min(fold_extra);
                    let slot_h = (fold_extra - gap).max(0.0);
                    ui.add_space(gap);
                    let avail_w = ui.available_width();
                    let (fold_rect, _) = ui.allocate_exact_size(vec2(avail_w, slot_h), Sense::hover());
                    let layout_rect = Rect::from_min_size(fold_rect.min, vec2(avail_w, slot_h + 240.0));
                    let mut child = ui.new_child(UiBuilder::new().max_rect(layout_rect).id_salt("mesh-admit-fold"));
                    child.set_clip_rect(fold_rect.intersect(ui.clip_rect()));
                    if paste_k < 0.999 {
                        child.multiply_opacity(paste_k);
                    }
                    if !a.paste_open {
                        child.disable();
                    }
                    join_row(&mut child, m, a, loc, out);
                    let measured = child.min_rect().height().ceil().max(Size::S.height());
                    let key = window_id().with("paste-full-h");
                    let prev = ui.ctx().data(|d| d.get_temp::<f32>(key)).unwrap_or(PASTE_ROW_H);
                    if (measured - prev).abs() >= 1.0 {
                        ui.ctx().data_mut(|d| d.insert_temp(key, measured));
                        ui.ctx().request_repaint();
                    }
                    *fold_drawn_h = ui.cursor().top() - start_y;
                }
            }
        }
        if !error_shown
            && let Some(error) = &a.error
        {
            ui.add_space(8.0);
            error_line(ui, &error.text_in(loc));
        }
        if !m.nearby.is_empty() {
            ui.add_space(16.0);
            ui.label(TypeRole::TitleMedium.emphasized().rich(t.nearby_devices, s.on_surface));
            for n in &m.nearby {
                ui.add_space(6.0);
                if nearby_row(ui, n, t.connect, m.pairing != MeshPairing::Working) {
                    next = Action::Nearby(n.id.clone());
                }
            }
        }
    }
    ui.add(Divider::new().margin(spacing::L));
    let (row_rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), Size::S.height()), Sense::hover());
    let mut right = ui.new_child(UiBuilder::new().max_rect(row_rect).layout(Layout::right_to_left(Align::Center)));
    let tv = IconButton::new(Icon::Tv).size(Size::S).style(Style::Outlined)
        .tooltip(t.tv_connect_by_code).id_salt("mesh-add-tv");
    let tv_resp = right.add(tv);
    if tv_resp.clicked() {
        next = Action::Tv;
    }
    if m.can_pair() {
        let left_w = (tv_resp.rect.left() - row_rect.left() - spacing::S).max(0.0);
        let left_rect = Rect::from_min_size(row_rect.min, vec2(left_w, row_rect.height()));
        let mut left = ui.new_child(UiBuilder::new().max_rect(left_rect).layout(Layout::left_to_right(Align::Center)));
        let install = |label| Button::new(label).icon(Icon::Download).style(Style::Tonal)
            .size(Size::S).id_salt("mesh-add-install");
        let full = install(t.install_other_devices);
        let response = if full.natural_width(&left) <= left_w {
            left.add(full)
        } else {
            left.add(install(t.install)).md3_tooltip(t.install_other_devices, None)
        };
        if response.clicked() {
            next = Action::Install;
        }
    }
    next
}

fn unpaired_mode_picker(ui: &mut Ui, t: &i18n::MeshStrings, selected: UnpairedMode, enabled: bool) -> Option<UnpairedMode> {
    let labels = [t.qr_join_btn, t.qr_create_new_network];
    let room = ui.available_width().floor() - 2.0;
    let measure = |label: &str| Button::new(label).natural_width(ui).ceil();
    let widths = labels.map(measure);
    let group = ConnectedGroup::new("mesh-add-unpaired-mode", &labels);
    let equal = (room / 2.0).floor();
    let picked = ui.add_enabled_ui(enabled, |ui| {
        if widths.iter().all(|w| *w <= equal) {
            group.equal_width(equal).show(ui, selected as usize)
        } else {
            let w = (widths.iter().sum::<f32>() + 2.0).min(ui.available_width());
            ui.allocate_ui(vec2(w, Size::S.height()), |ui| group.show(ui, selected as usize)).inner
        }
    }).inner;
    picked.map(|i| if i == 0 { UnpairedMode::JoinExisting } else { UnpairedMode::CreateNew })
}

fn join_me_view(ui: &mut Ui, m: &MeshView, a: &mut AddState, loc: i18n::Locale, out: &mut Vec<Command>) {
    let s = Theme::get(ui.ctx()).scheme;
    let t = i18n::mesh_in(loc);
    ui.vertical_centered(|ui| {
        if let Some(url) = m.join_qr_url.as_deref() {
            let side = QR.min(ui.available_width());
            let (plate, _) = ui.allocate_exact_size(vec2(side, side), Sense::hover());
            qr::paint_qr(ui, plate, url, window_id().with("join-me"), None);
            ui.add_space(10.0);
            ui.label(TypeRole::BodyMedium.style().rich_para(t.join_me_qr_hint, s.on_surface_variant));
        } else if m.running {
            egui::Frame::NONE
                .fill(s.surface_container)
                .corner_radius(egui::CornerRadius::same(shape::MEDIUM as u8))
                .inner_margin(egui::Margin::symmetric(16, 12))
                .show(ui, |ui| {
                    ui.label(TypeRole::BodyMedium.style().rich_para(t.no_local_address, s.on_surface_variant));
                });
        } else {
            let (plate, _) = ui.allocate_exact_size(vec2(QR.min(ui.available_width()), 96.0), Sense::hover());
            ui.place(Rect::from_center_size(plate.center(), vec2(36.0, 36.0)), LoadingIndicator::new().size(36.0));
        }
        if let Some(code) = &m.code {
            ui.add_space(10.0);
            let pill = egui::Frame::NONE
                .fill(s.surface_container)
                .corner_radius(egui::CornerRadius::same(12))
                .inner_margin(egui::Margin::symmetric(14, 6))
                .show(ui, |ui| {
                    ui.label(egui::RichText::new(MeshUi::spaced_code(code)).monospace().size(22.0).color(s.on_surface));
                });
            pill.response.on_hover_text(t.this_device_code_hint);
        }
        if let Some(url) = m.join_qr_url.as_deref() {
            ui.add_space(10.0);
            if ui.add(CopyTarget::Invite.button(ui, a, loc)).clicked() {
                CopyTarget::Invite.copy(ui.ctx(), a, url.to_owned());
            }
        }
    });
    ui.add_space(spacing::M);
    join_row(ui, m, a, loc, out);
}

fn join_row(ui: &mut Ui, m: &MeshView, a: &mut AddState, loc: i18n::Locale, out: &mut Vec<Command>) {
    let t = i18n::mesh_in(loc);
    let ctx = ui.ctx().clone();
    let theme = Theme::get(&ctx);
    let (s, motion) = (theme.scheme, theme.motion);
    let busy = m.pairing == MeshPairing::Working;
    let enabled = !busy;
    let want_focus = ui.is_enabled() && enabled && std::mem::take(&mut a.focus_join);

    // Unified borderless MD3E capsule (48 dp, R=24) with concentric embedded
    // submit pill (40 dp, R=20, 4 dp inset): no outline flicker, tactile tonal
    // focus shift, primary link glyph on focus, inline clear icon.
    // Derived from the stable modal id so focus survives the animating -> settled
    // fold transition cleanly.
    let pill_id = window_id().with("mesh-join-capsule");
    let edit_id = pill_id.with("edit");
    let (capsule, _) = ui.allocate_exact_size(vec2(ui.available_width(), PASTE_ROW_H), Sense::hover());
    let bg = ui.interact(capsule, pill_id, if enabled { Sense::click() } else { Sense::hover() });
    if bg.clicked() {
        ctx.memory_mut(|mem| mem.request_focus(edit_id));
    }
    let focused = enabled && ctx.memory(|mem| mem.has_focus(edit_id));
    let hovered = enabled && bg.contains_pointer();

    let radii = Radii::all(PASTE_ROW_H * 0.5);
    let base_fill = if a.invalid_ticket {
        crate::lerp_color(s.surface_container_low, s.error_container, 0.35)
    } else if focused {
        crate::lerp_color(s.surface_container_low, s.primary_container, 0.14)
    } else {
        s.surface_container_low
    };
    let fill = anim::color(&ctx, pill_id.with("fill"), base_fill, motion.fast_effects);
    paint::container(ui.painter(), capsule, radii, fill, Stroke::NONE);
    let hover_a = anim::fraction(
        &ctx,
        pill_id.with("hover"),
        if hovered && !focused { state::HOVER * 0.5 } else { 0.0 },
        motion.fast_effects,
    );
    paint::state_layer(ui.painter(), capsule, radii, s.on_surface, hover_a);

    // Leading link icon: calm on_surface_variant at rest, primary on focus, error on invalid.
    let icon_target = if !enabled {
        s.on_surface.gamma_multiply(state::DISABLED_CONTENT)
    } else if a.invalid_ticket {
        s.error
    } else if focused {
        s.primary
    } else {
        s.on_surface_variant
    };
    let icon_color = anim::color(&ctx, pill_id.with("icon-c"), icon_target, motion.fast_effects);
    let lead_center = pos2(capsule.left() + 22.0, capsule.center().y);
    Icon::Link
        .widget(false, icon_color, 18.0)
        .paint_at(ui, Rect::from_center_size(lead_center, vec2(18.0, 18.0)));

    // Trailing embedded submit button (concentric 4 dp inset -> 40 dp pill, R=20).
    let btn_label = if m.paired { t.connect } else { t.qr_join_btn };
    let can_submit = enabled && !a.join_text.trim().is_empty();
    let join_btn = Button::new(btn_label)
        .style(if can_submit { Style::Filled } else { Style::Tonal })
        .size(Size::S)
        .enabled(can_submit)
        .id_salt("mesh-join");
    let btn_w = join_btn.natural_width(ui).min((capsule.width() - 80.0).max(64.0));
    let btn_rect = Rect::from_min_size(
        pos2(capsule.right() - 4.0 - btn_w, capsule.top() + 4.0),
        vec2(btn_w, Size::S.height()),
    );
    let mut btn_ui = ui.new_child(
        UiBuilder::new()
            .id(pill_id.with("btn-slot"))
            .max_rect(btn_rect)
            .layout(Layout::centered_and_justified(egui::Direction::LeftToRight)),
    );
    let btn_clicked = btn_ui.add(join_btn).clicked();

    // Optional inline clear button when non-empty.
    let has_text = !a.join_text.is_empty();
    let clear_room = if has_text && enabled { 30.0 } else { 0.0 };
    if has_text && enabled {
        let clear_center = pos2(btn_rect.left() - 16.0, capsule.center().y);
        let clear_r = ui.interact(
            Rect::from_center_size(clear_center, vec2(28.0, 28.0)),
            pill_id.with("clear"),
            Sense::click(),
        );
        let layer = anim::fraction(
            &ctx,
            pill_id.with("clear-l"),
            if clear_r.hovered() { state::HOVER } else { 0.0 },
            motion.fast_effects,
        );
        paint::state_layer(
            ui.painter(),
            Rect::from_center_size(clear_center, vec2(26.0, 26.0)),
            Radii::all(13.0),
            s.on_surface_variant,
            layer,
        );
        Icon::Close
            .widget(false, s.on_surface_variant, 16.0)
            .paint_at(ui, Rect::from_center_size(clear_center, vec2(16.0, 16.0)));
        if clear_r.clicked() {
            a.join_text.clear();
            a.invalid_ticket = false;
            a.error = None;
            a.pending_leave_join = None;
            ctx.memory_mut(|mem| mem.request_focus(edit_id));
        }
    }

    // Single-line text editor optically centered inside the capsule.
    let font = TypeRole::BodyMedium.font_id();
    let row_h = ctx.fonts_mut(|f| f.row_height(&font));
    let text_left = capsule.left() + 40.0;
    let text_right = (btn_rect.left() - 8.0 - clear_room).max(text_left + 24.0);
    let text_rect = Rect::from_min_max(
        pos2(text_left, capsule.center().y - row_h * 0.5),
        pos2(text_right, capsule.center().y + row_h * 0.5),
    );
    let mut edit_ui = ui.new_child(
        UiBuilder::new()
            .id(pill_id.with("edit-slot"))
            .max_rect(text_rect)
            .layout(Layout::left_to_right(Align::Center)),
    );
    edit_ui.spacing_mut().interact_size.y = row_h;
    let text_color = if enabled {
        s.on_surface
    } else {
        s.on_surface.gamma_multiply(state::DISABLED_CONTENT)
    };
    let hint_color = s.on_surface_variant.gamma_multiply(0.8);
    let edit = egui::TextEdit::singleline(&mut a.join_text)
        .id(edit_id)
        .frame(egui::Frame::NONE)
        .margin(egui::Margin::ZERO)
        .font(font)
        .text_color(text_color)
        .desired_width(text_rect.width())
        .min_size(vec2(text_rect.width(), row_h))
        .vertical_align(Align::Center)
        .interactive(enabled)
        .hint_text(egui::RichText::new(t.qr_paste_placeholder).color(hint_color))
        .show(&mut edit_ui);
    if want_focus {
        edit.response.request_focus();
    }
    if edit.response.changed() {
        a.invalid_ticket = false;
        a.error = None;
        a.pending_leave_join = None;
    }
    let submitted = edit.response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
    let submit = (btn_clicked || submitted) && enabled && !a.join_text.trim().is_empty();
    if submit {
        if let Some(ticket) = qr::extract_ticket(&a.join_text) {
            a.invalid_ticket = false;
            a.error = None;
            a.pending_leave_join = None;
            if qr::is_join_ticket(&ticket) {
                out.push(Command::MeshAdmitJoinTicket {
                    ticket,
                    scope: if m.paired { wanted_scope(a) } else { MeshScope::Owner },
                });
            } else if m.paired {
                a.pending_leave_join = Some(ticket);
            } else {
                a.unpaired_mode = UnpairedMode::JoinExisting;
                cancel_invite(a, out);
                out.push(Command::MeshJoin { ticket });
            }
        } else {
            a.invalid_ticket = true;
        }
    }
    if busy {
        let s = Theme::get(ui.ctx()).scheme;
        ui.add_space(spacing::S);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = spacing::S;
            ui.add(LoadingIndicator::new().size(18.0));
            ui.label(TypeRole::BodySmall.style().rich(t.tv_pair_connecting, s.on_surface_variant));
        });
        return;
    }
    if a.invalid_ticket {
        ui.add_space(4.0);
        error_line(ui, t.not_a_ticket);
    }
    if m.paired
        && let Some(ticket) = a.pending_leave_join.clone()
    {
        let s = Theme::get(ui.ctx()).scheme;
        ui.add_space(spacing::S);
        egui::Frame::NONE
            .fill(s.surface_container)
            .corner_radius(egui::CornerRadius::same(shape::MEDIUM as u8))
            .inner_margin(egui::Margin::symmetric(12, 10))
            .show(ui, |ui| {
                ui.label(TypeRole::BodySmall.style().rich_para(
                    if m.paired && !m.ring_holder { t.merge_owner_required } else { t.leave_and_join_body },
                    s.on_surface_variant,
                ));
                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(spacing::S, spacing::XS);
                    if m.ring_holder && !m.solo_empty && !m.nodes.is_empty()
                        && ui
                            .add(Button::new(t.merge_networks).style(Style::Filled).size(Size::S).enabled(!busy).id_salt("mesh-merge-confirm"))
                            .clicked()
                    {
                        a.pending_leave_join = None;
                        cancel_invite(a, out);
                        out.push(Command::MeshMergeInto { ticket: ticket.clone() });
                    }
                    if ui
                        .add(Button::new(if m.ring_holder && !m.solo_empty && !m.nodes.is_empty() { t.switch_device_only } else { t.leave_and_join }).style(Style::Tonal).size(Size::S).enabled(!busy).id_salt("mesh-leave-join-confirm"))
                        .clicked()
                    {
                        a.pending_leave_join = None;
                        cancel_invite(a, out);
                        out.push(Command::MeshLeaveAndJoin { ticket });
                    }
                    if ui
                        .add(Button::new(i18n::common_in(loc).cancel).style(Style::Text).size(Size::S).id_salt("mesh-leave-join-cancel"))
                        .clicked()
                    {
                        a.pending_leave_join = None;
                    }
                });
            });
    }
}

impl CopyTarget {
    fn button(self, ui: &Ui, a: &AddState, loc: i18n::Locale) -> Button {
        let t = i18n::mesh_in(loc);
        let (label, style, id) = match self {
            Self::Invite => (t.qr_join_copy_link, Style::Tonal, "mesh-copy-link"),
            Self::Command => (t.copy_command, Style::Tonal, "mesh-add-copy-command"),
            Self::Network => (t.copy_network_link, Style::Outlined, "mesh-add-copy-network"),
            Self::Lan => (t.copy_lan_link, Style::Text, "mesh-add-copy-lan"),
        };
        let button = action_button(ui, label, Icon::ContentCopy);
        let now = anim::now(ui.ctx());
        let button = if let Some((target, at)) = a.copied_at
            && target == self && now - at < COPIED_S
        {
            ui.ctx().request_repaint_after_secs((at + COPIED_S - now) as f32);
            Button::new(i18n::settings_tabs_in(loc).copied).icon(Icon::Check).min_width(button.natural_width(ui))
        } else {
            button
        };
        button.style(style).id_salt(id)
    }

    fn copy(self, ctx: &egui::Context, a: &mut AddState, text: String) {
        ctx.copy_text(text);
        a.copied_at = Some((self, anim::now(ctx)));
        ctx.request_repaint();
    }
}

/// Keep the leading icon and shorten the label only on very narrow windows.
fn action_button(ui: &Ui, label: &str, icon: Icon) -> Button {
    let size = Size::S;
    let button = Button::new(label).icon(icon).size(size);
    if button.natural_width(ui) <= ui.available_width() {
        return button;
    }
    let room = ui.available_width() - 2.0 * size.side_padding() - size.button_icon() - size.gap();
    let line = mesh_ui::text_line(ui.painter(), label, size.label(), egui::Color32::PLACEHOLDER, room);
    let text = line.rows.first().map_or_else(String::new, |row| row.text());
    Button::new(text).icon(icon).size(size)
}

fn invite(ui: &mut Ui, m: &MeshView, a: &mut AddState, loc: i18n::Locale, out: &mut Vec<Command>) -> bool {
    let s = Theme::get(ui.ctx()).scheme;
    let t = i18n::mesh_in(loc);
    let now = anim::now(ui.ctx());
    let late = a.missing_since.is_some_and(|at| now - at > INVITE_WAIT_S);
    let inv = shown_invite(m, wanted_scope(a));
    let url = inv.map(|inv| inv.qr_url());
    let mut error_shown = false;
    ui.vertical_centered(|ui| {
        if let Some(payload) = url {
            let side = QR.min(ui.available_width());
            let (plate, _) = ui.allocate_exact_size(vec2(side, side), Sense::hover());
            qr::paint_qr(ui, plate, &payload, window_id().with("invite"), a.guest.then_some(t.qr_guest_badge));
            ui.add_space(12.0);
            ui.label(TypeRole::BodyMedium.style().rich_para(t.qr_scan_hint, s.on_surface_variant));
            ui.add_space(12.0);
            let copy = CopyTarget::Invite.button(ui, a, loc);
            // The person and check share a slot so toggling Guest keeps the row centered.
            let chip = FilterChip::new(t.guest, a.guest)
                .icon(Icon::Person)
                .enabled(m.pairing != MeshPairing::Working)
                .id_salt("mesh-add-guest");
            let chip_text = crate::components::text_plain(ui.painter(), t.guest, TypeRole::LabelLarge.style(), s.on_surface);
            let chip_w = chip_text.size().x + 50.0; // 18 dp icon, 8 dp gap and 8/16 dp insets.
            let row_w = copy.natural_width(ui) + spacing::M + chip_w;
            let (copy_clicked, toggle) = if row_w <= ui.available_width() {
                ui.allocate_ui_with_layout(vec2(row_w, Size::S.height()), Layout::left_to_right(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = spacing::M;
                    (ui.add(copy).clicked(), ui.add(chip).clicked())
                }).inner
            } else {
                let clicked = ui.add(copy).clicked();
                ui.add_space(spacing::M);
                (clicked, ui.add(chip).clicked())
            };
            if copy_clicked {
                CopyTarget::Invite.copy(ui.ctx(), a, payload);
            }
            if toggle {
                a.guest = !a.guest;
                sync_invite(ui.ctx(), a, m, out);
            }
        } else {
            let avail_w = ui.available_width();
            if m.pairing == MeshPairing::Working {
                egui::Frame::NONE
                    .fill(s.surface_container)
                    .corner_radius(egui::CornerRadius::same(shape::MEDIUM as u8))
                    .inner_margin(egui::Margin::symmetric(16, 12))
                    .show(ui, |ui| {
                        ui.set_width((avail_w - 32.0).max(1.0));
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = spacing::S;
                            ui.add(LoadingIndicator::new().size(20.0));
                            ui.add(
                                egui::Label::new(
                                    TypeRole::BodyMedium
                                        .style()
                                        .rich_para(t.tv_pair_connecting, s.on_surface_variant),
                                )
                                .wrap(),
                            );
                        });
                    });
            } else if a.error.is_some() || late {
                let msg = if let Some(err) = &a.error {
                    error_shown = true;
                    err.text_in(loc)
                } else {
                    t.mesh_no_answer.to_owned()
                };
                egui::Frame::NONE
                    .fill(s.error_container)
                    .corner_radius(egui::CornerRadius::same(shape::MEDIUM as u8))
                    .inner_margin(egui::Margin::symmetric(16, 12))
                    .show(ui, |ui| {
                        ui.set_width((avail_w - 32.0).max(1.0));
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = spacing::S;
                            ui.add(Icon::Error.widget(true, s.on_error_container, 20.0));
                            ui.add(
                                egui::Label::new(
                                    TypeRole::BodyMedium
                                        .style()
                                        .rich_para(&msg, s.on_error_container),
                                )
                                .wrap(),
                            );
                        });
                    });
                ui.add_space(10.0);
                let retry = Button::new(i18n::common_in(loc).retry)
                    .icon(Icon::Refresh)
                    .style(Style::Tonal)
                    .size(Size::S)
                    .id_salt("mesh-invite-retry");
                if ui.add(retry).clicked() {
                    a.error = None;
                    a.requested = None;
                    a.missing_since = None;
                    sync_invite(ui.ctx(), a, m, out);
                }
            } else {
                let (plate, _) = ui.allocate_exact_size(vec2(avail_w, 80.0), Sense::hover());
                paint::container(ui.painter(), plate, Radii::all(shape::MEDIUM), s.surface_container, Stroke::NONE);
                ui.place(Rect::from_center_size(plate.center(), vec2(32.0, 32.0)), LoadingIndicator::new().size(32.0));
            }
            ui.add_space(12.0);
            let chip = FilterChip::new(t.guest, a.guest)
                .icon(Icon::Person)
                .enabled(m.pairing != MeshPairing::Working)
                .id_salt("mesh-add-guest");
            if ui.add(chip).clicked() {
                a.guest = !a.guest;
                sync_invite(ui.ctx(), a, m, out);
            }
        }
        if a.guest {
            ui.add_space(8.0);
            ui.label(TypeRole::BodySmall.style().rich_para(t.qr_guest_hint, s.on_surface_variant));
        }
    });
    error_shown
}

fn nearby_row(ui: &mut Ui, n: &MeshNearbyView, label: &str, enabled: bool) -> bool {
    let s = Theme::get(ui.ctx()).scheme;
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::hover());
    mesh_ui::paint_avatar(ui, pos2(row.left() + 16.0, row.center().y), 32.0, &format!("add-{}", n.id), n.kind, Look::default());
    let mut right = ui.new_child(UiBuilder::new().max_rect(row).layout(Layout::right_to_left(Align::Center)).id_salt(("mesh-add-near", &n.id)));
    let b = right.add(Button::new(label).style(Style::Text).size(Size::S).enabled(enabled).id_salt(("mesh-add-pair", &n.id)));
    let g = mesh_ui::text_line(ui.painter(), &n.name, TypeRole::BodyLarge, s.on_surface, b.rect.left() - row.left() - 52.0);
    ui.painter().galley(pos2(row.left() + 44.0, row.center().y - g.size().y * 0.5), g, s.on_surface);
    enabled && b.clicked()
}

fn platform_picker(ui: &mut Ui, t: &i18n::MeshStrings, selected: Platform) -> Option<Platform> {
    let mut labels = [t.platform_pi, t.platform_linux, t.platform_windows];
    let room = ui.available_width().floor() - 4.0; // Two 2 dp gaps.
    let measure = |label: &str| Button::new(label).natural_width(ui).ceil();
    let mut widths = labels.map(measure);
    if widths.iter().sum::<f32>() > room {
        labels[0] = "Pi";
        widths[0] = measure(labels[0]);
    }
    if widths.iter().sum::<f32>() > room {
        labels[2] = "Win";
        widths[2] = measure(labels[2]);
    }
    let group = ConnectedGroup::new("mesh-add-platform", &labels);
    let equal = (room / 3.0).floor();
    let picked = if widths.iter().all(|w| *w <= equal) {
        group.equal_width(equal).show(ui, selected as usize)
    } else {
        let row = vec2(widths.iter().sum::<f32>() + 4.0, Size::S.height());
        ui.allocate_ui(row, |ui| group.show(ui, selected as usize)).inner
    };
    picked.map(|i| [Platform::Pi, Platform::Linux, Platform::Windows][i])
}

/// Returns `host` only when the local REST API is enabled, listening on a
/// non-loopback address matching `api.port` (and `host`, if bound to a
/// specific IP), open to the home network, and error-free.
fn lan_api_ready<'a>(api: &ApiView, host: Option<&'a str>) -> Option<&'a str> {
    let host = host?;
    // The settings can change a frame before the server binds the new address.
    let bound = api.listening.as_deref()?.parse::<std::net::SocketAddr>().ok()?;
    if !api.enabled
        || api.local_only()
        || api.error.is_some()
        || bound.ip().is_loopback()
        || bound.port() != api.port
    {
        return None;
    }
    if let Ok(target) = host.parse::<std::net::SocketAddr>()
        && !bound.ip().is_unspecified()
        && bound != target
    {
        return None;
    }
    Some(host)
}

fn desktop_lan_url(platform: Platform, builds: &Builds, api: &ApiView, host: Option<&str>, ticket: &str) -> Option<String> {
    let host = lan_api_ready(api, host)?;
    match platform {
        Platform::Linux if builds.linux_desktop => {
            let name = releases::linux_desktop_tarball(VERSION);
            let key = releases::download_key(ticket);
            Some(format!("http://{host}/install/{name}?k={key}"))
        }
        Platform::Windows if builds.windows => Some(windows_url(host, ticket)),
        _ => None,
    }
}

fn install(ui: &mut Ui, state: &ViewState, a: &mut AddState, now: f64, out: &mut Vec<Command>) {
    let loc = state.prefs.resolved_locale();
    let t = i18n::mesh_in(loc);
    let s = Theme::get(ui.ctx()).scheme;
    ui.vertical_centered(|ui| {
        if let Some(platform) = platform_picker(ui, t, a.platform) {
            a.platform = platform;
            a.copied_at = None;
        }
        ui.add_space(spacing::M);
        let hint = match a.platform {
            Platform::Pi => t.install_pi_hint,
            Platform::Linux => t.install_linux_hint,
            Platform::Windows => t.install_windows_hint,
        };
        ui.label(TypeRole::BodyMedium.style().rich_para(hint, s.on_surface_variant));
        ui.add_space(spacing::L);

        let width = ui.available_width();
        let Some(inv) = shown_invite(&state.mesh, wanted_scope(a)) else {
            if a.platform != Platform::Pi {
                ui.label(TypeRole::BodySmall.style().rich_para(t.install_step_download, s.on_surface_variant));
                ui.add_space(spacing::XS);
                let download = action_button(ui, t.download_github, Icon::OpenInNew)
                    .style(Style::Tonal).min_width(width).id_salt("mesh-add-github");
                if ui.add(download).clicked() {
                    ui.ctx().open_url(egui::OpenUrl::new_tab("https://github.com/NikGob/music.nikgob/releases/latest"));
                }
                ui.add_space(spacing::M);
            }
            if let Some(error) = &a.error {
                error_line(ui, &error.text_in(loc));
            } else if a.missing_since.is_some_and(|at| now - at > INVITE_WAIT_S) {
                error_line(ui, t.mesh_no_answer);
            } else {
                ui.add(LoadingIndicator::new().size(32.0));
            }
            return;
        };
        let api = &state.api;
        let host = api_host(api, a.lan.as_deref())
            .map(|h| format!("{h}:{}", api.port))
            .filter(|h| releases::plain_host(h));
        let builds = a.builds.as_ref().and_then(|b| b.lock().unwrap_or_else(PoisonError::into_inner).clone());
        if a.platform == Platform::Pi {
            let Some(builds) = builds else {
                ui.add(LoadingIndicator::new().size(32.0));
                return;
            };
            let has_pi_build = builds.linux.iter().any(|b| b.arch == "aarch64");
            let lan_source = has_pi_build
                .then(|| lan_api_ready(api, host.as_deref()))
                .flatten();
            command_preview(ui, lan_source);
            ui.add_space(spacing::M);
            let copy = CopyTarget::Command.button(ui, a, loc).min_width(width);
            if ui.add(copy).clicked() {
                // Only the clipboard needs the full install + pair command.
                let line = match lan_source {
                    Some(h) => install_line(h, &inv.ticket, &builds.linux),
                    None => releases::github_install_command(VERSION, &inv.ticket),
                };
                CopyTarget::Command.copy(ui.ctx(), a, line);
            }
            if has_pi_build {
                api_notice(ui, api, host.is_some(), t, out);
            }
            return;
        }

        ui.label(TypeRole::BodySmall.style().rich_para(t.install_step_download, s.on_surface_variant));
        ui.add_space(spacing::XS);
        let download = action_button(ui, t.download_github, Icon::OpenInNew)
            .style(Style::Tonal).min_width(width).id_salt("mesh-add-github");
        if ui.add(download).clicked() {
            ui.ctx().open_url(egui::OpenUrl::new_tab("https://github.com/NikGob/music.nikgob/releases/latest"));
        }
        if let Some(builds) = &builds
            && let Some(url) = desktop_lan_url(a.platform, builds, api, host.as_deref(), &inv.ticket)
        {
            ui.add_space(spacing::XS);
            if ui.add(CopyTarget::Lan.button(ui, a, loc)).clicked() {
                CopyTarget::Lan.copy(ui.ctx(), a, url);
            }
        }
        ui.add_space(spacing::M);
        ui.label(TypeRole::BodySmall.style().rich_para(t.install_step_connect, s.on_surface_variant));
        ui.add_space(spacing::XS);
        let copy = CopyTarget::Network.button(ui, a, loc).min_width(width);
        if ui.add(copy).clicked() {
            CopyTarget::Network.copy(ui.ctx(), a, inv.qr_url());
        }
    });
}

fn command_preview(ui: &mut Ui, source: Option<&str>) {
    let preview = match source {
        Some(host) => format!("curl -fsSL http://{host}/install/{} … && sh …", releases::INSTALL_SCRIPT),
        None => format!("curl -fsSL {} … && sh … nkm1…", releases::INSTALLER_URL),
    };
    let s = Theme::get(ui.ctx()).scheme;
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), Size::S.height()), Sense::hover());
    paint::container(ui.painter(), rect, Radii::all(shape::MEDIUM), s.surface_container_low, Stroke::NONE);
    let line = mesh_ui::text_line(ui.painter(), &preview, TypeRole::BodySmall, s.on_surface, rect.width() - 2.0 * spacing::M);
    ui.painter().galley(pos2(rect.left() + spacing::M, rect.center().y - line.size().y * 0.5), line, s.on_surface);
}

fn api_notice(ui: &mut Ui, api: &ApiView, has_host: bool, t: &i18n::MeshStrings, out: &mut Vec<Command>) {
    let blocker = api_blocker_in(api, t).or_else(|| (!has_host).then(|| (t.no_lan_addr.to_owned(), None)));
    let Some((text, fix)) = blocker else { return };
    let s = Theme::get(ui.ctx()).scheme;
    ui.add_space(spacing::M);
    ui.label(TypeRole::BodyMedium.style().rich_para(text, s.on_surface_variant));
    if let Some((label, command)) = fix {
        ui.add_space(spacing::XS);
        let fix = Button::new(label).style(Style::Text).size(Size::S).id_salt("mesh-add-fix");
        let inset = (fix.natural_width(ui) - ui.available_width()).max(0.0);
        if ui.add(fix.width_delta(-inset)).clicked() {
            // A disabled API can also be restricted to this computer.
            if api.local_only() {
                if !api.address.is_empty() {
                    // Selecting Local clears an explicit loopback address.
                    out.push(Command::SetApiAccess(ApiAccess::Local));
                }
                if !api.enabled {
                    out.push(Command::SetApiAccess(ApiAccess::Network));
                }
            }
            out.push(command);
        }
    }
}

/// The line that pairs a headless player installed by hand (where the
/// README installs it: `~/.local/bin` is often not on the PATH of a fresh
/// shell).
#[cfg(test)]
pub(crate) fn mesh_ui_pair_line(ticket: &str) -> String {
    format!("~/.local/bin/nikgobd pair {ticket}")
}

/// Use the same editor for the nearby subview and direct map/automation entry.
#[derive(Default)]
pub(crate) struct PairState {
    pub(crate) open: bool,
    from: Option<Rect>,
    nearby: String,
    name: String,
    kind: MeshKind,
    code: String,
    sent: bool,
    wrong: bool,
    error: Option<MeshPairingError>,
    focus: bool,
    stale: Option<MeshPairing>,
}

impl PairState {
    fn new(m: &MeshView, n: &MeshNearbyView, from: Option<Rect>) -> Self {
        Self {
            open: true,
            from,
            nearby: n.id.clone(),
            name: n.name.clone(),
            kind: n.kind,
            focus: true,
            stale: previous_result(m),
            ..Default::default()
        }
    }
}

fn pair_id() -> egui::Id {
    egui::Id::new("mesh-pair-code")
}

pub(crate) fn open_pair(ctx: &egui::Context, m: &MeshView, mem: &mut MeshUi, from: Option<Rect>, nearby_id: &str, out: &mut Vec<Command>) {
    let Some(n) = m.nearby.iter().find(|n| n.id == nearby_id) else { return };
    close(&mut mem.add, out);
    if !mem.pair.open || mem.pair.nearby != nearby_id {
        ModalWindow::rewind(ctx, pair_id());
    }
    mem.pair = PairState::new(m, n, from);
    out.push(Command::MeshClearPairing);
}

pub(crate) fn close_pair_window(p: &mut PairState, out: &mut Vec<Command>) -> bool {
    if !p.open {
        return false;
    }
    p.open = false;
    p.sent = false;
    p.code.clear();
    out.push(Command::MeshClearPairing);
    true
}

fn follow_pair(p: &mut PairState, m: &MeshView, out: &mut Vec<Command>) {
    if p.stale.as_ref() == Some(&m.pairing) {
        return;
    }
    p.stale = None;
    match &m.pairing {
        MeshPairing::Done { .. } => {
            close_pair_window(p, out);
        }
        MeshPairing::Failed(_) | MeshPairing::FailedWrongCode => {
            p.stale = Some(m.pairing.clone());
            p.code.clear();
            p.sent = false;
            p.focus = true;
            p.wrong = m.pairing == MeshPairing::FailedWrongCode;
            p.error = if let MeshPairing::Failed(why) = &m.pairing { Some(why.clone()) } else { None };
            out.push(Command::MeshClearPairing);
        }
        _ => {}
    }
}

fn send_code(p: &mut PairState, m: &MeshView, out: &mut Vec<Command>) {
    let (digits, _) = format_six_digits(&p.code);
    if digits.len() == 6 && !p.sent && m.pairing != MeshPairing::Working {
        p.sent = true;
        p.wrong = false;
        p.error = None;
        out.push(Command::MeshPairNearby { nearby_id: p.nearby.clone(), code: digits });
    }
}

fn pair_body(ui: &mut Ui, p: &mut PairState, m: &MeshView, loc: i18n::Locale, id: egui::Id, out: &mut Vec<Command>) {
    let s = Theme::get(ui.ctx()).scheme;
    ui.vertical_centered(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        let (avatar, _) = ui.allocate_exact_size(vec2(56.0, 56.0), Sense::hover());
        mesh_ui::paint_avatar(ui, avatar.center(), 56.0, &format!("pair-{}", p.nearby), p.kind, Look::default());
        ui.add_space(12.0);
        ui.add(egui::Label::new(TypeRole::TitleLarge.style().rich(&p.name, s.on_surface)).truncate());
        ui.add_space(24.0);
        let working = p.sent || m.pairing == MeshPairing::Working || !p.open;
        let focus = ui.is_enabled() && !working && std::mem::take(&mut p.focus);
        let (ready, _) = pair_entry_with_id(ui, id, &mut p.code, i18n::mesh_in(loc).code_six_digits, focus, working, p.wrong);
        if !p.code.is_empty() {
            p.wrong = false;
            p.error = None;
        }
        if ready && ui.is_enabled() {
            send_code(p, m, out);
        }
        if let Some(e) = &p.error {
            ui.add_space(12.0);
            error_line(ui, &e.text_in(loc));
        }
    });
}

pub(crate) fn pair_window(ui: &mut Ui, state: &ViewState, mem: &mut MeshUi, out: &mut Vec<Command>) {
    let ctx = ui.ctx().clone();
    let m = &state.mesh;
    let p = &mut mem.pair;
    if p.open {
        follow_pair(p, m, out);
    }
    let content = 180.0 + if p.error.is_some() { 56.0 } else { 0.0 };
    let height = anim::f32(&ctx, pair_id().with("height"), content + 2.0 * modal_window::PADDING, Theme::get(&ctx).motion.default_spatial.without_bounce());
    let window = ModalWindow::new(pair_id(), vec2(460.0, f32::INFINITY)).height(height);
    let window = match p.from {
        Some(from) => window.origin(from),
        None => window,
    };
    if window.show(&ctx, p.open, |ui, _| pair_body(ui, p, m, state.prefs.resolved_locale(), pair_id().with("cells"), out)) {
        close_pair_window(p, out);
    }
}

#[cfg(test)]
mod tests {
    use egui::{Event, Key};
    use super::*;

    fn test_context() -> egui::Context {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        crate::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        crate::icons::install(&ctx);
        Theme::default().install(&ctx);
        ctx
    }

    #[test]
    fn opening_and_waiting_on_an_unpaired_player_never_requests_an_invite() {
        let ctx = egui::Context::default();
        let m = MeshView { enabled: true, running: true, code: Some("042917".into()), ..Default::default() };
        let mut mem = MeshUi::default();
        let mut out = Vec::new();
        open(&ctx, &m, &mut mem, None, AddTab::Connect, &mut out);
        let a = &mut mem.add;
        a.renewed_at = -100.0;
        sync_invite(&ctx, a, &m, &mut out);
        assert_eq!(out, [Command::MeshClearPairing]);
        out.clear();
        a.unpaired_mode = UnpairedMode::CreateNew;
        sync_invite(&ctx, a, &m, &mut out);
        sync_invite(&ctx, a, &m, &mut out);
        a.guest = true;
        sync_invite(&ctx, a, &m, &mut out);
        a.unpaired_mode = UnpairedMode::JoinExisting;
        sync_invite(&ctx, a, &m, &mut out);
        assert_eq!(out, [
            Command::MeshCreateInvite { scope: MeshScope::Owner },
            Command::MeshCreateInvite { scope: MeshScope::Guest },
            Command::MeshCancelInvite,
        ]);
        out.clear();
        a.view = SubView::Install;
        sync_invite(&ctx, a, &m, &mut out);
        transition(&ctx, &m, a, Action::Back, &mut out);
        assert_eq!(out, [Command::MeshCreateInvite { scope: MeshScope::Guest }, Command::MeshCancelInvite]);
    }

    #[test]
    fn only_a_running_owner_gets_a_qr_immediately() {
        for (running, holder, expected) in [(true, true, true), (true, false, false), (false, true, false)] {
            let ctx = egui::Context::default();
            let m = MeshView { enabled: true, running, paired: true, ring_holder: holder, ..Default::default() };
            let mut mem = MeshUi::default();
            let mut out = Vec::new();
            open(&ctx, &m, &mut mem, None, AddTab::Connect, &mut out);
            assert_eq!(out.contains(&Command::MeshCreateInvite { scope: MeshScope::Owner }), expected);
        }
    }

    #[test]
    fn nearby_and_tv_share_the_main_window_and_back_returns_to_it() {
        let ctx = egui::Context::default();
        let mut m = MeshView { enabled: true, running: true, ..Default::default() };
        m.nearby.push(MeshNearbyView { id: "phone".into(), name: "Phone".into(), ..Default::default() });
        let mut a = AddState { open: true, ..Default::default() };
        let mut out = Vec::new();
        transition(&ctx, &m, &mut a, Action::Nearby("phone".into()), &mut out);
        assert_eq!(a.view, SubView::NearbyCode);
        assert!(a.nearby.focus && a.open);
        transition(&ctx, &m, &mut a, Action::Back, &mut out);
        assert_eq!(a.view, SubView::Main);
        transition(&ctx, &m, &mut a, Action::Tv, &mut out);
        assert_eq!(a.view, SubView::Tv);
        assert!(a.tv.focus && a.open);
        transition(&ctx, &m, &mut a, Action::Back, &mut out);
        assert_eq!(a.view, SubView::Main);
        assert!(!out.iter().any(|c| matches!(c, Command::MeshCreateInvite { .. })));
    }

    #[test]
    fn tv_cancels_the_active_invite_and_back_renews_it() {
        let ctx = egui::Context::default();
        let m = MeshView { enabled: true, running: true, paired: true, ring_holder: true, ..Default::default() };
        let mut a = AddState { open: true, guest: true, requested: Some(MeshScope::Guest), ..Default::default() };
        let mut out = Vec::new();
        transition(&ctx, &m, &mut a, Action::Tv, &mut out);
        assert_eq!(out, [Command::MeshCancelInvite, Command::ClearTvPair]);
        assert!(a.requested.is_none());
        out.clear();
        transition(&ctx, &m, &mut a, Action::Back, &mut out);
        assert_eq!(out, [Command::ClearTvPair, Command::MeshCreateInvite { scope: MeshScope::Guest }]);
    }

    /// The Linux line downloads with the key, pins the very script the API
    /// serves for it and hands the script the ticket; no pipe into sh.
    #[test]
    fn the_lines_carry_the_address_the_key_and_the_ticket() {
        let builds = [LinuxBuild { arch: "aarch64", sha256: "ab".repeat(32) }];
        let host = "192.168.0.10:47210";
        let key = releases::download_key("nkm1abc");
        let line = install_line(host, "nkm1abc", &builds);
        let served = releases::install_script(host, &key, VERSION, &builds);
        let sum = releases::sha256_hex(served.as_bytes());
        assert_eq!(line, releases::install_command(host, &key, &sum, "nkm1abc"));
        assert!(line.contains(&format!("/install/nikgobd.sh?k={key}")), "{line}");
        assert!(line.contains(&sum) && line.ends_with(" 'nkm1abc'"), "{line}");
        assert!(!line.contains("| sh "), "{line}");
        assert_ne!(line, install_line(host, "nkm1abc", &[]), "another set of builds, another script");
        let url = windows_url(host, "nkm1abc");
        assert!(url.starts_with("http://192.168.0.10:47210/install/music.nikgob-"), "{url}");
        assert!(url.ends_with(&format!(".exe?k={key}")) && !url.contains("nkm1abc"), "{url}");
        assert_eq!(mesh_ui_pair_line("nkm1abc"), "~/.local/bin/nikgobd pair nkm1abc");
    }

    #[test]
    fn desktop_downloads_require_the_matching_build_and_a_reachable_api() {
        let host = "192.168.0.10:47210";
        let ticket = "nkm1abc";
        let mut api = ApiView {
            enabled: true, access: ApiAccess::Network, port: 47210,
            listening: Some("0.0.0.0:47210".into()), ..Default::default()
        };
        let mut builds = Builds {
            linux: vec![LinuxBuild { arch: "x86_64", sha256: "ab".repeat(32) }],
            ..Default::default()
        };
        let url = |platform, builds: &Builds, api: &ApiView| desktop_lan_url(platform, builds, api, Some(host), ticket);
        assert_eq!(url(Platform::Linux, &builds, &api), None, "nikgobd is headless");
        builds.linux.clear();
        builds.linux_desktop = true;
        let name = releases::linux_desktop_tarball(VERSION);
        let key = releases::download_key(ticket);
        assert_eq!(url(Platform::Linux, &builds, &api), Some(format!("http://{host}/install/{name}?k={key}")));
        assert_eq!(url(Platform::Windows, &builds, &api), None);
        builds.windows = true;
        assert_eq!(url(Platform::Windows, &builds, &api), Some(windows_url(host, ticket)));
        assert_eq!(desktop_lan_url(Platform::Windows, &builds, &api, None, ticket), None);
        for stale in [None, Some("127.0.0.1:47210"), Some("0.0.0.0:47211"), Some("192.168.0.11:47210")] {
            api.listening = stale.map(str::to_owned);
            assert_eq!(url(Platform::Windows, &builds, &api), None);
        }
        api.listening = Some(host.into());
        assert_eq!(url(Platform::Windows, &builds, &api), Some(windows_url(host, ticket)));
        api.error = Some("Address in use".into());
        assert_eq!(url(Platform::Windows, &builds, &api), None);
        api.error = None;
        api.enabled = false;
        assert_eq!(url(Platform::Linux, &builds, &api), None);
        api.enabled = true;
        api.access = ApiAccess::Local;
        assert_eq!(url(Platform::Linux, &builds, &api), None);
    }

    #[test]
    fn install_buttons_copy_full_commands_and_pairing_links_without_showing_the_ticket() {
        let ctx = test_context();
        let ticket = "nkm1abcdefghijklmn234567";
        let mut state = ViewState::default();
        state.prefs.language = i18n::LangPref::En;
        state.mesh.invite = Some(nikgob_view::MeshInvite {
            ticket: ticket.into(), expires_ms: wall_ms() + 600_000, scope: MeshScope::Owner,
        });
        let t = i18n::mesh_in(i18n::Locale::En);
        let builds = Builds {
            linux: vec![LinuxBuild { arch: "aarch64", sha256: "ab".repeat(32) }],
            ..Default::default()
        };
        let mut a = AddState {
            builds: Some(Arc::new(Mutex::new(Some(builds.clone())))),
            ..Default::default()
        };
        let mut out = Vec::new();
        let click = |state: &ViewState, a: &mut AddState, out: &mut Vec<Command>, label: &str| {
            let mut frame = |events, out: &mut Vec<Command>| {
                let mut done = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
                    ui.set_width(MAX_W - WINDOW_INSETS - 2.0 * CARD_PAD);
                    install(ui, state, a, anim::now(&ctx), out);
                });
                done.textures_delta.clear();
                done
            };
            let shown = frame(vec![], out);
            let mut at = None;
            for shape in &shown.shapes {
                if let egui::Shape::Text(text) = &shape.shape {
                    assert!(!text.galley.text().contains(ticket));
                    if label == t.download_github || label == t.copy_network_link {
                        assert_ne!(text.galley.text(), t.enable_lan_api);
                        assert_ne!(text.galley.text(), t.copy_lan_link);
                    }
                    if text.galley.text() == label {
                        at = Some(text.pos + text.galley.size() * 0.5);
                    }
                }
            }
            let pos = at.unwrap_or_else(|| panic!("missing install action {label}"));
            let press = |pressed| Event::PointerButton {
                pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
            };
            frame(vec![Event::PointerMoved(pos), press(true), press(false)], out).platform_output.commands
        };
        use egui::OutputCommand::{CopyText, OpenUrl};
        assert_eq!(click(&state, &mut a, &mut out, t.copy_command), [CopyText(releases::github_install_command(VERSION, ticket))]);

        // Having a LAN address is not enough while the API is disabled or local-only:
        // Pi install must fall back to the public installer until LAN API is actually ready.
        a.copied_at = None;
        a.lan = Some("192.168.0.10".into());
        assert_eq!(click(&state, &mut a, &mut out, t.copy_command), [CopyText(releases::github_install_command(VERSION, ticket))]);
        assert!(click(&state, &mut a, &mut out, t.enable_lan_api).is_empty());
        assert_eq!(out, [Command::SetApiAccess(ApiAccess::Network), Command::SetApiEnabled(true)]);

        // Once LAN API is enabled, listening on a LAN address, and error-free,
        // LAN install is selected ONLY when an aarch64 daemon build exists.
        state.api.enabled = true;
        state.api.access = ApiAccess::Network;
        state.api.listening = Some(format!("0.0.0.0:{}", state.api.port));
        let host = format!("192.168.0.10:{}", state.api.port);
        a.copied_at = None;
        assert_eq!(click(&state, &mut a, &mut out, t.copy_command), [CopyText(install_line(&host, ticket, &builds.linux))]);

        // Without an aarch64 build (x86_64 only), fall back to the public installer.
        let x86_only = Builds {
            linux: vec![LinuxBuild { arch: "x86_64", sha256: "cd".repeat(32) }],
            ..Default::default()
        };
        a.builds = Some(Arc::new(Mutex::new(Some(x86_only))));
        a.copied_at = None;
        assert_eq!(click(&state, &mut a, &mut out, t.copy_command), [CopyText(releases::github_install_command(VERSION, ticket))]);

        // Restore aarch64 build and verify degraded API states fall back to public install.
        a.builds = Some(Arc::new(Mutex::new(Some(builds.clone()))));
        for (listening, error, access) in [
            (None, None, ApiAccess::Network),
            (Some(format!("127.0.0.1:{}", state.api.port)), None, ApiAccess::Network),
            (Some(format!("0.0.0.0:{}", state.api.port)), Some("port busy".into()), ApiAccess::Network),
            (Some(format!("0.0.0.0:{}", state.api.port)), None, ApiAccess::Local),
        ] {
            state.api.listening = listening;
            state.api.error = error;
            state.api.access = access;
            a.copied_at = None;
            assert_eq!(click(&state, &mut a, &mut out, t.copy_command), [CopyText(releases::github_install_command(VERSION, ticket))]);
        }

        a.platform = Platform::Linux;
        assert_eq!(click(&state, &mut a, &mut out, t.copy_network_link), [CopyText(qr::pair_url(ticket))]);
        a.platform = Platform::Windows;
        let latest = egui::OpenUrl::new_tab("https://github.com/NikGob/music.nikgob/releases/latest");
        assert_eq!(click(&state, &mut a, &mut out, t.download_github), [OpenUrl(latest)]);
    }

    /// An open window asks for an invite when none is held (spent, gone),
    /// when the one held is of the other scope, and before it ends.
    #[test]
    fn the_window_keeps_an_invite_of_its_scope() {
        let mut m = MeshView::default();
        assert!(needs_invite(&m, MeshScope::Owner, 0), "none held");
        m.invite = Some(nikgob_view::MeshInvite { ticket: "nkm1abc".into(), expires_ms: wall_ms() + 600_000, scope: MeshScope::Owner });
        assert!(!needs_invite(&m, MeshScope::Owner, 0));
        assert!(shown_invite(&m, MeshScope::Owner).is_some());
        assert!(needs_invite(&m, MeshScope::Guest, 0), "«Гость» wants a guest's invite");
        assert!(shown_invite(&m, MeshScope::Guest).is_none(), "the owner's QR is not shown for a guest");
        assert!(needs_invite(&m, MeshScope::Owner, wall_ms() + 600_000 - RENEW_BEFORE_MS + 1), "ending soon");
        m.invite.as_mut().unwrap().ticket.clear();
        assert!(needs_invite(&m, MeshScope::Owner, wall_ms()));
        assert!(shown_invite(&m, MeshScope::Owner).is_none());
    }

    /// An invite already signs the correct scope.
    #[test]
    fn a_guest_invite_is_not_made_a_guest_again() {
        let mut a = AddState { open: true, guest: true, ..AddState::default() };
        let m = MeshView { pairing: MeshPairing::Done { node_id: "pi".into() }, ..MeshView::default() };
        let mut out = Vec::new();
        follow_pairing(&mut a, &m, 1.0, &mut out);
        assert!(a.open && a.done_at == Some(1.0));
        assert!(!out.iter().any(|c| matches!(c, Command::MeshSetScope { .. })), "{out:?}");
    }

    #[test]
    fn the_api_is_reached_at_the_home_address() {
        let mut api = ApiView::default();
        assert_eq!(api_host(&api, Some("192.168.0.10")).as_deref(), Some("192.168.0.10"));
        assert!(api_blocker(&api).is_some(), "off");
        api.enabled = true;
        let (text, fix) = api_blocker(&api).expect("this computer only");
        assert_eq!(text, "Доступ открыт только на этом компьютере");
        assert_eq!(fix.map(|f| f.1), Some(Command::SetApiAccess(ApiAccess::Network)));
        api.access = ApiAccess::Network;
        assert!(api_blocker(&api).is_none());
        assert_eq!(api_host(&api, None), None, "no home address");
        api.address = "192.168.0.157".into();
        assert_eq!(api_host(&api, None).as_deref(), Some("192.168.0.157"));
    }

    #[test]
    fn who_cannot_add_a_device_is_told_why() {
        let mut m = MeshView { enabled: true, running: true, ..MeshView::default() };
        assert_eq!(cannot_pair(&m), None);
        m.paired = true;
        assert!(cannot_pair(&m).is_some(), "a member that does not hold the ring");
        m.ring_holder = true;
        assert_eq!(cannot_pair(&m), None);
        m.running = false;
        assert_eq!(cannot_pair(&m).as_deref(), Some("Mesh-сеть не запущена"));
    }

    /// A pairing that ended before the window opened does not close it.
    #[test]
    fn an_old_pairing_does_not_close_a_new_window() {
        let mut a = AddState { open: true, stale: Some(MeshPairing::Done { node_id: "x".into() }), ..AddState::default() };
        let m = MeshView { pairing: MeshPairing::Done { node_id: "x".into() }, ..MeshView::default() };
        let mut out = Vec::new();
        follow_pairing(&mut a, &m, 1.0, &mut out);
        assert!(a.open);
        follow_pairing(&mut a, &MeshView::default(), 2.0, &mut out);
        assert!(a.stale.is_none(), "cleared once the runtime has");
    }

    /// The code window: six digits go once; a wrong code empties the cells
    /// and shakes them without a word; another failure is said; a pairing
    /// closes it.
    #[test]
    fn the_pairing_drives_the_code_window() {
        let mut p = PairState { open: true, nearby: "tv".into(), code: "123 456".into(), ..PairState::default() };
        let mut m = MeshView { enabled: true, running: true, ..MeshView::default() };
        let mut out = Vec::new();
        follow_pair(&mut p, &m, &mut out);
        send_code(&mut p, &m, &mut out);
        assert_eq!(out, vec![Command::MeshPairNearby { nearby_id: "tv".into(), code: "123456".into() }]);
        out.clear();
        follow_pair(&mut p, &m, &mut out);
        send_code(&mut p, &m, &mut out);
        assert!(out.is_empty(), "sent once");
        m.pairing = MeshPairing::FailedWrongCode;
        follow_pair(&mut p, &m, &mut out);
        send_code(&mut p, &m, &mut out);
        assert!(p.code.is_empty() && !p.sent && p.wrong && p.focus);
        assert!(p.error.is_none(), "a shake, no caption");
        m.pairing = MeshPairing::Failed(MeshPairingError::NoLink);
        follow_pair(&mut p, &m, &mut out);
        send_code(&mut p, &m, &mut out);
        assert_eq!(p.error, Some(MeshPairingError::NoLink));
        assert_eq!(p.error.as_ref().map(|e| e.text_in(nikgob_core::i18n::Locale::Ru)).as_deref(), Some("Нет связи с устройством"));
        out.clear();
        p.code = "654321".into();
        m.pairing = MeshPairing::Idle;
        follow_pair(&mut p, &m, &mut out);
        send_code(&mut p, &m, &mut out);
        assert!(p.sent && p.error.is_none(), "the new code went");
        m.pairing = MeshPairing::Done { node_id: "tv".into() };
        follow_pair(&mut p, &m, &mut out);
        send_code(&mut p, &m, &mut out);
        assert!(!p.open);
        assert!(!out.iter().any(|c| matches!(c, Command::MeshSetScope { .. })), "an owner's device: «Гость» is the list's");
    }

    /// From a nearby row the code window opens for that device alone, and
    /// «Добавить устройство» gives way to it.
    #[test]
    fn a_nearby_device_opens_its_own_code_window() {
        let ctx = egui::Context::default();
        let mut m = MeshView { enabled: true, running: true, ..MeshView::default() };
        m.nearby = vec![nikgob_view::MeshNearbyView { id: "pi".into(), name: "raspberrypi".into(), kind: MeshKind::Pi, ..Default::default() }];
        let mut mem = MeshUi::default();
        mem.add.open = true;
        mem.add.requested = Some(MeshScope::Owner);
        let mut out = Vec::new();
        open_pair(&ctx, &m, &mut mem, None, "pi", &mut out);
        assert!(mem.pair.open && !mem.add.open);
        assert_eq!((mem.pair.name.as_str(), mem.pair.kind), ("raspberrypi", MeshKind::Pi));
        assert!(mem.pair.focus, "the cells have the keys at once");
        assert!(out.contains(&Command::MeshCancelInvite));
        open_pair(&ctx, &m, &mut mem, None, "gone", &mut out);
        assert_eq!(mem.pair.nearby, "pi", "no such device: nothing changes");
    }

    #[test]
    fn tv_deep_link_replaces_an_install_invite_without_clearing_the_code() {
        let ctx = test_context();
        let mut mem = MeshUi::default();
        mem.add.open = true;
        mem.add.view = SubView::Install;
        mem.add.requested = Some(MeshScope::Owner);
        let mut state = ViewState::default();
        state.tv_pair.pending_seq = 1;
        state.pending_tv_pair_code = Some("012345".into());
        tv_pair_dialog::request_open(&ctx);
        let mut out = Vec::new();
        let mut done = ctx.run_ui(egui::RawInput::default(), |ui| window(ui, &state, &mut mem, &mut out));
        done.textures_delta.clear();
        assert_eq!(mem.add.view, SubView::Tv);
        assert_eq!(mem.add.tv.code, "012 345");
        assert_eq!(out, [Command::MeshCancelInvite]);
        assert!(mem.add.requested.is_none());
    }

    #[test]
    fn tv_pair_pending_deep_link_auto_opens_unified_add_device_on_tv_view() {
        let ctx = test_context();
        let mut mem = MeshUi::default();
        let mut state = ViewState::default();
        state.tv_pair.pending_seq = 1;
        state.pending_tv_pair_code = Some("482917".into());
        let mut out = Vec::new();
        let step = |t: f64, events: Vec<egui::Event>, mem: &mut MeshUi, out: &mut Vec<Command>| {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 760.0))),
                time: Some(t),
                events,
                ..Default::default()
            };
            let mut done = ctx.run_ui(input, |ui| window(ui, &state, mem, out));
            done.textures_delta.clear();
        };

        step(0.1, vec![], &mut mem, &mut out);
        assert!(mem.add.open);
        assert_eq!(mem.add.view, SubView::Tv);
        assert_eq!(mem.add.tv.code, "482 917");
        assert!(out.is_empty(), "auto-open from deep link sends no premature commands: {out:?}");

        // Escape dismisses cleanly and clears TV pair state.
        step(
            1.0,
            vec![Event::Key {
                key: Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            &mut mem,
            &mut out,
        );
        assert!(!mem.add.open);
        assert!(out.contains(&Command::ClearTvPair), "closing the TV view emits ClearTvPair: {out:?}");
    }

    fn text_center(shapes: &[egui::epaint::ClippedShape], label: &str) -> Option<egui::Pos2> {
        shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.text() == label => Some(text.pos + text.galley.size() * 0.5),
            _ => None,
        })
    }

    #[test]
    fn unpaired_join_existing_defaults_to_join_me_qr_without_creating_invite() {
        let ctx = test_context();
        let mut state = ViewState::default();
        state.prefs.language = i18n::LangPref::En;
        state.mesh.enabled = true;
        state.mesh.running = true;
        state.mesh.code = Some("042917".into());
        state.mesh.join_ticket = Some("nkj1abcdefghijklmn234567".into());
        state.mesh.join_qr_url = Some("https://music.nikgob.com/pair#nkj1abcdefghijklmn234567".into());
        state.mesh.join_deep_link = Some("nikgob://pair?t=nkj1abcdefghijklmn234567".into());
        let t = i18n::mesh_in(i18n::Locale::En);
        let mut mem = MeshUi::default();
        let mut out = Vec::new();
        open(&ctx, &state.mesh, &mut mem, None, AddTab::Connect, &mut out);
        assert!(!out.iter().any(|c| matches!(c, Command::MeshCreateInvite { .. })), "{out:?}");
        out.clear();

        let mut now = 0.0;
        let mut step = |events: Vec<Event>, mem: &mut MeshUi, out: &mut Vec<Command>| {
            now += 0.2;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 760.0))),
                time: Some(now),
                events,
                ..Default::default()
            };
            let mut done = ctx.run_ui(input, |ui| window(ui, &state, mem, out));
            done.textures_delta.clear();
            done.shapes
        };
        for _ in 0..6 {
            step(vec![], &mut mem, &mut out);
        }
        let shapes = step(vec![], &mut mem, &mut out);
        assert!(text_center(&shapes, "042 917").is_some());
        assert!(text_center(&shapes, t.qr_join_copy_link).is_some());
        assert!(text_center(&shapes, t.copy_offline_link).is_none());
        assert!(!out.iter().any(|c| matches!(c, Command::MeshCreateInvite { .. })), "{out:?}");

        let create = text_center(&shapes, t.qr_create_new_network).expect("create new network segment");
        let press = |pressed| Event::PointerButton {
            pos: create,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE,
        };
        step(vec![Event::PointerMoved(create), press(true), press(false)], &mut mem, &mut out);
        assert_eq!(mem.add.unpaired_mode, UnpairedMode::CreateNew);
        assert!(out.contains(&Command::MeshCreateInvite { scope: MeshScope::Owner }), "{out:?}");
    }

    #[test]
    fn awaiting_ring_key_and_guest_states_show_clear_actions_without_invite() {
        let ctx = test_context();
        let mut state = ViewState::default();
        state.prefs.language = i18n::LangPref::En;
        state.mesh.enabled = true;
        state.mesh.running = true;
        state.mesh.paired = true;
        state.mesh.awaiting_ring_key = true;
        state.mesh.online_holders = vec!["Studio PC".into()];
        let t = i18n::mesh_in(i18n::Locale::En);
        let mut a = AddState { open: true, ..Default::default() };
        let mut out = Vec::new();
        let run = |a: &mut AddState, state: &ViewState, events: Vec<Event>, out: &mut Vec<Command>| {
            let mut done = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
                ui.set_width(MAX_W - WINDOW_INSETS - 2.0 * CARD_PAD);
                main_view(ui, state, a, out);
            });
            done.textures_delta.clear();
            done.shapes
        };
        let shapes = run(&mut a, &state, vec![], &mut out);
        assert!(text_center(&shapes, t.awaiting_ring_key_title).is_some());
        let sync = text_center(&shapes, t.sync_ring_key_btn).expect("sync ring key button");
        let press = |pressed| Event::PointerButton {
            pos: sync,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE,
        };
        run(&mut a, &state, vec![Event::PointerMoved(sync), press(true), press(false)], &mut out);
        assert_eq!(out, [Command::MeshSyncRingKey]);

        out.clear();
        state.mesh.online_holders.clear();
        state.mesh.outdated_holders.push("Studio PC".into());
        let shapes = run(&mut a, &state, vec![], &mut out);
        let update = i18n::mesh::fmt_ring_key_holder_outdated_in(i18n::Locale::En, "Studio PC");
        assert!(text_center(&shapes, &update).is_some());
        state.mesh.ring_key_sync_busy = true;
        let shapes = run(&mut a, &state, vec![], &mut out);
        assert!(text_center(&shapes, t.ring_key_sync_requested).is_some());
        let pos = text_center(&shapes, t.sync_ring_key_btn).unwrap();
        let click = |pressed| Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        run(&mut a, &state, vec![Event::PointerMoved(pos), click(true), click(false)], &mut out);
        assert!(out.is_empty());
        state.mesh.ring_key_sync_busy = false;
        state.mesh.awaiting_ring_key = false;
        state.mesh.my_scope = MeshScope::Guest;
        let shapes = run(&mut a, &state, vec![], &mut out);
        assert!(text_center(&shapes, t.guest_cannot_add).is_some());
        assert!(out.is_empty());
    }

    #[test]
    fn completion_cancels_the_invite_and_stays_visible_until_timeout() {
        for (language, connected) in [(i18n::LangPref::Ru, "Подключено"), (i18n::LangPref::En, "Connected")] {
            let ctx = test_context();
            let mut state = ViewState::default();
            state.prefs.language = language;
            state.mesh.enabled = true;
            state.mesh.running = true;
            state.mesh.paired = true;
            state.mesh.ring_holder = true;
            let mut mem = MeshUi::default();
            let mut out = Vec::new();
            open(&ctx, &state.mesh, &mut mem, None, AddTab::Connect, &mut out);
            assert_eq!(mem.add.requested, Some(MeshScope::Owner));
            mem.add.join_text = "pasted".into();
            mem.add.pending_leave_join = Some("old".into());
            out.clear();
            let frame = |time, state: &ViewState, mem: &mut MeshUi, out: &mut Vec<Command>| {
                let input = egui::RawInput {
                    time: Some(time),
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1000.0, 760.0))),
                    ..Default::default()
                };
                ctx.run_ui(input, |ui| window(ui, state, mem, out)).shapes
            };
            state.mesh.pairing = MeshPairing::Done { node_id: "Kitchen".into() };
            frame(1.0, &state, &mut mem, &mut out);
            assert_eq!(out, [Command::MeshCancelInvite, Command::MeshClearPairing]);
            assert_eq!(mem.add.done_at, Some(1.0));
            assert!(mem.add.join_text.is_empty() && mem.add.pending_leave_join.is_none());
            out.clear();
            state.mesh.pairing = MeshPairing::Idle;
            let shapes = frame(1.0 + DONE_SHOW_S - 0.1, &state, &mut mem, &mut out);
            assert!(mem.add.open);
            assert!(text_center(&shapes, connected).is_some());
            assert!(text_center(&shapes, i18n::common_in(state.prefs.resolved_locale()).done).is_some());
            frame(1.0 + DONE_SHOW_S + 0.1, &state, &mut mem, &mut out);
            assert!(!mem.add.open);
            assert!(out.is_empty());
        }
    }

    #[test]
    fn paired_paste_of_join_ticket_dispatches_admit_join_ticket() {
        let ctx = test_context();
        let ticket = nikgob_core::mesh_ticket::RawJoinTicket {
            node_id: [7; 32],
            code: *b"042917",
            expires_ms: wall_ms() + 600_000,
            addrs: vec!["192.168.0.10:47220".parse().unwrap()],
            name: Some("Kitchen".into()),
        }.encode();
        let mut state = ViewState::default();
        state.prefs.language = i18n::LangPref::En;
        state.mesh.enabled = true;
        state.mesh.running = true;
        state.mesh.paired = true;
        state.mesh.ring_holder = true;
        let t = i18n::mesh_in(i18n::Locale::En);
        let mut a = AddState {
            open: true,
            guest: true,
            paste_open: true,
            join_text: qr::pair_url(&ticket),
            requested: Some(MeshScope::Guest),
            ..Default::default()
        };
        let mut out = Vec::new();
        let step = |events: Vec<Event>, a: &mut AddState, out: &mut Vec<Command>| {
            let mut done = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
                ui.set_width(MAX_W - WINDOW_INSETS - 2.0 * CARD_PAD);
                join_row(ui, &state.mesh, a, i18n::Locale::En, out);
            });
            done.textures_delta.clear();
            done.shapes
        };
        let shapes = step(vec![], &mut a, &mut out);
        let submit = text_center(&shapes, t.connect).expect("admit submit button");
        let press = |pressed| Event::PointerButton {
            pos: submit,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE,
        };
        step(vec![Event::PointerMoved(submit), press(true), press(false)], &mut a, &mut out);
        assert_eq!(out, [Command::MeshAdmitJoinTicket { ticket, scope: MeshScope::Guest }]);
        assert_eq!(a.requested, Some(MeshScope::Guest));

        state.mesh.pairing = MeshPairing::Working;
        state.mesh.invite = Some(nikgob_view::MeshInvite {
            ticket: nikgob_core::mesh_ticket::RawInviteTicket {
                holder: [1; 32], invite: [2; 8], secret: [3; 16],
                expires_ms: wall_ms() + 600_000, addrs: vec![],
            }.encode(),
            expires_ms: wall_ms() + 600_000,
            scope: MeshScope::Guest,
        });
        out.clear();
        let shapes = ctx.run_ui(Default::default(), |ui| {
            ui.set_width(MAX_W - WINDOW_INSETS - 2.0 * CARD_PAD);
            main_view(ui, &state, &mut a, &mut out);
        }).shapes;
        assert!(text_center(&shapes, t.connect_by_code_or_link).is_some());
        assert!(text_center(&shapes, t.qr_join_copy_link).is_some());
        let progress = text_center(&shapes, t.tv_pair_connecting).unwrap();
        assert!(progress.y > text_center(&shapes, t.connect).unwrap().y);
        assert!(out.is_empty());
    }

    #[test]
    fn paste_disclosure_keeps_tv_icon_horizontally_locked_and_height_monotonic() {
        let ctx = test_context();
        let mut state = ViewState::default();
        state.prefs.language = i18n::LangPref::Ru;
        state.mesh.enabled = true;
        state.mesh.running = true;
        state.mesh.paired = true;
        state.mesh.ring_holder = true;
        state.mesh.invite = Some(nikgob_view::MeshInvite {
            ticket: nikgob_core::mesh_ticket::RawInviteTicket {
                holder: [1; 32], invite: [2; 8], secret: [3; 16],
                expires_ms: wall_ms() + 600_000, addrs: vec![],
            }.encode(),
            expires_ms: wall_ms() + 600_000,
            scope: MeshScope::Owner,
        });
        let t = i18n::mesh_in(i18n::Locale::Ru);
        let mut mem = MeshUi::default();
        let mut out = Vec::new();
        open(&ctx, &state.mesh, &mut mem, None, AddTab::Connect, &mut out);

        let mut now = 0.0;
        let mut step = |dt: f64, events: Vec<Event>, mem: &mut MeshUi| {
            now += dt;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1200.0, 820.0))),
                time: Some(now),
                events,
                ..Default::default()
            };
            let mut done = ctx.run_ui(input, |ui| window(ui, &state, mem, &mut out));
            done.textures_delta.clear();
            done.shapes
        };

        // Let the modal finish its opening transition.
        for _ in 0..45 {
            step(1.0 / 60.0, vec![], &mut mem);
        }
        let tv_id = egui::Id::new("mesh-add-tv");
        let tv_rect = || {
            ctx.read_response(window_id().with("dialog").with("modal-window-body").with(("mesh-add-card", SubView::Main)).with(("mesh-add-scroll", SubView::Main, false)).with(tv_id))
                .map(|r| r.rect)
        };
        let shapes = step(1.0 / 60.0, vec![], &mut mem);
        let toggle = text_center(&shapes, t.connect_by_code_or_link).expect("paste disclosure button");
        let install_center_before = text_center(&shapes, t.install_other_devices).expect("install button");

        // Open disclosure via click.
        let click = |pos| vec![
            Event::PointerMoved(pos),
            Event::PointerButton { pos, pressed: true, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE },
            Event::PointerButton { pos, pressed: false, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE },
        ];
        step(1.0 / 60.0, click(toggle), &mut mem);
        assert!(mem.add.paste_open);

        let mut prev_install_y = install_center_before.y;
        let base_install_x = install_center_before.x;
        let mut tv_xs = Vec::new();
        for _ in 0..40 {
            let s = step(1.0 / 60.0, vec![], &mut mem);
            if let Some(p) = text_center(&s, t.install_other_devices) {
                assert!((p.x - base_install_x).abs() < 0.5, "install button shifted horizontally: {} vs {}", p.x, base_install_x);
                assert!(p.y >= prev_install_y - 0.5, "install row bounced upward while opening: {} -> {}", prev_install_y, p.y);
                prev_install_y = p.y;
            }
            if let Some(r) = tv_rect() {
                tv_xs.push(r.center().x);
            }
        }
        if let Some(&first_x) = tv_xs.first() {
            for &x in &tv_xs {
                assert!((x - first_x).abs() < 0.5, "TV icon jerked horizontally: {x} vs {first_x}");
            }
        }
        let open_y = prev_install_y;
        assert!(open_y > install_center_before.y + 16.0, "disclosure expanded the row smoothly");

        // Close disclosure and verify monotonic shrink with zero horizontal shift.
        let shapes = step(1.0 / 60.0, vec![], &mut mem);
        let toggle = text_center(&shapes, t.connect_by_code_or_link).expect("paste disclosure button");
        step(1.0 / 60.0, click(toggle), &mut mem);
        assert!(!mem.add.paste_open);
        for _ in 0..40 {
            let s = step(1.0 / 60.0, vec![], &mut mem);
            if let Some(p) = text_center(&s, t.install_other_devices) {
                assert!((p.x - base_install_x).abs() < 0.5, "install button shifted horizontally on close: {} vs {}", p.x, base_install_x);
                assert!(p.y <= prev_install_y + 0.5, "install row bounced downward while closing: {} -> {}", prev_install_y, p.y);
                prev_install_y = p.y;
            }
        }
        assert!((prev_install_y - install_center_before.y).abs() < 1.5, "returned smoothly to collapsed height");
    }

    #[test]
    fn paste_input_keeps_focus_when_fold_animation_settles() {
        let ctx = test_context();
        let mut state = ViewState::default();
        state.prefs.language = i18n::LangPref::En;
        state.mesh.enabled = true;
        state.mesh.running = true;
        state.mesh.paired = true;
        state.mesh.ring_holder = true;
        state.mesh.invite = Some(nikgob_view::MeshInvite {
            ticket: nikgob_core::mesh_ticket::RawInviteTicket {
                holder: [1; 32],
                invite: [2; 8],
                secret: [3; 16],
                expires_ms: wall_ms() + 600_000,
                addrs: vec![],
            }
            .encode(),
            expires_ms: wall_ms() + 600_000,
            scope: MeshScope::Owner,
        });
        let t = i18n::mesh_in(i18n::Locale::En);
        let mut mem = MeshUi::default();
        let mut out = Vec::new();
        open(&ctx, &state.mesh, &mut mem, None, AddTab::Connect, &mut out);

        let mut now = 0.0;
        let mut step = |dt: f64, events: Vec<Event>, mem: &mut MeshUi| {
            now += dt;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1200.0, 820.0))),
                time: Some(now),
                events,
                ..Default::default()
            };
            let mut done = ctx.run_ui(input, |ui| window(ui, &state, mem, &mut out));
            done.textures_delta.clear();
            done.shapes
        };

        for _ in 0..45 {
            step(1.0 / 60.0, vec![], &mut mem);
        }
        let shapes = step(1.0 / 60.0, vec![], &mut mem);
        let toggle = text_center(&shapes, t.connect_by_code_or_link).expect("paste disclosure");
        step(
            1.0 / 60.0,
            vec![
                Event::PointerMoved(toggle),
                Event::PointerButton {
                    pos: toggle,
                    pressed: true,
                    button: egui::PointerButton::Primary,
                    modifiers: egui::Modifiers::NONE,
                },
                Event::PointerButton {
                    pos: toggle,
                    pressed: false,
                    button: egui::PointerButton::Primary,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            &mut mem,
        );
        assert!(mem.add.paste_open);

        let edit_id = window_id().with("mesh-join-capsule").with("edit");
        // Early animation frames (fold still expanding): input receives focus.
        for _ in 0..3 {
            step(1.0 / 60.0, vec![], &mut mem);
        }
        let mid_k = anim::peek_f32(&ctx, window_id().with("paste-fold")).unwrap_or(0.0);
        assert!(
            mid_k > 0.001 && mid_k < 0.999,
            "expected mid-animation paste_k, got {mid_k}"
        );
        assert!(
            ctx.memory(|m| m.has_focus(edit_id)),
            "paste TextEdit should acquire focus during fold animation"
        );

        // Settle past paste_k >= 0.999 into the settled layout branch: focus must persist.
        for _ in 0..90 {
            step(1.0 / 60.0, vec![], &mut mem);
        }
        let settled_k = anim::peek_f32(&ctx, window_id().with("paste-fold")).unwrap_or(0.0);
        assert!(
            settled_k >= 0.999,
            "expected settled paste_k >= 0.999, got {settled_k}"
        );
        assert!(
            ctx.memory(|m| m.has_focus(edit_id)),
            "paste TextEdit must keep focus after fold animation settles"
        );
        step(1.0 / 60.0, vec![Event::Text("nkm1test".into())], &mut mem);
        assert_eq!(mem.add.join_text, "nkm1test");
    }

    #[test]
    fn unavailable_invite_uses_compact_status_without_scan_hint_or_copy_button() {
        let ctx = test_context();
        let mut state = ViewState::default();
        state.prefs.language = i18n::LangPref::En;
        state.mesh.enabled = true;
        state.mesh.running = true;
        state.mesh.paired = true;
        state.mesh.ring_holder = true;
        let t = i18n::mesh_in(i18n::Locale::En);
        let retry_label = i18n::common_in(i18n::Locale::En).retry;

        let run = |state: &ViewState, a: &mut AddState, events: Vec<Event>, out: &mut Vec<Command>| {
            let mut done = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
                ui.set_width(MAX_W - WINDOW_INSETS - 2.0 * CARD_PAD);
                main_view(ui, state, a, out);
            });
            done.textures_delta.clear();
            done.shapes
        };

        // Busy state without invite: compact progress, no scan hint or copy button.
        state.mesh.pairing = MeshPairing::Working;
        let mut a = AddState { open: true, ..Default::default() };
        let mut out = Vec::new();
        let shapes = run(&state, &mut a, vec![], &mut out);
        assert!(text_center(&shapes, t.tv_pair_connecting).is_some());
        assert!(text_center(&shapes, t.qr_scan_hint).is_none());
        assert!(text_center(&shapes, t.qr_join_copy_link).is_none());
        assert!(
            !shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r) if (r.rect.height() - QR).abs() < 2.0)),
            "busy state must not paint a 216 dp QR box"
        );

        // Error state without invite: single compact error card + Retry, no duplicate error line.
        state.mesh.pairing = MeshPairing::Idle;
        a.error = Some(MeshPairingError::NoLocalAddress);
        let shapes = run(&state, &mut a, vec![], &mut out);
        assert!(text_center(&shapes, t.qr_scan_hint).is_none());
        assert!(text_center(&shapes, t.qr_join_copy_link).is_none());
        let err_count = shapes
            .iter()
            .filter(|s| matches!(&s.shape, egui::Shape::Text(txt) if txt.galley.text() == t.no_local_address))
            .count();
        assert_eq!(err_count, 1, "error message must not be duplicated");
        let retry_pos = text_center(&shapes, retry_label).expect("Retry button");
        let press = |pressed| Event::PointerButton {
            pos: retry_pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE,
        };
        out.clear();
        run(&state, &mut a, vec![Event::PointerMoved(retry_pos), press(true), press(false)], &mut out);
        assert!(a.error.is_none());
        assert_eq!(out, [Command::MeshCreateInvite { scope: MeshScope::Owner }]);
    }
}
