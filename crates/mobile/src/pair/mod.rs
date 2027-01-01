//! Mobile Add Device sheet and confirmation for incoming Mesh invitations.
//! Clipboard values travel through FrameOut so Android can use its native bridge.

mod add_sheet;
mod join_confirm;
mod scan;
mod tv;

use std::time::Duration;

use egui::{Context, Id, Rect, Sense, Stroke, Ui, pos2, vec2};
use nikgob_core::i18n::mesh::{fmt_awaiting_ring_key_from_in, fmt_ring_key_holder_outdated_in};
use nikgob_core::i18n::{Locale, common_in, mesh_in, settings_tabs_in};
use nikgob_md3e::components::{
    BottomSheet, Button, IconButton, LoadingIndicator, Radii, Size, Style, anim, paint, qr,
};
use nikgob_md3e::screens::tv_pair_dialog::{
    format_six_digits, take_open_add_device_request, take_open_request,
};
use nikgob_md3e::{Icon, Theme, TypeRole};
use nikgob_view::{
    ApiAccess, ApiView, Command, MeshNearbyView, MeshPairing, MeshScope, MeshServiceError,
    MeshView, TvPairStatus, ViewState,
};

use crate::{parts, text};

const ADD_SHEET: &str = "phone-tv-pair-sheet";
const JOIN_SHEET: &str = "phone-mesh-join-sheet";
const NEARBY_REQUEST: &str = "phone-nearby-pair-request";
const BOTTOM_PAD: f32 = 16.0;
// Handle, top gap and bottom padding. BottomSheet adds the gesture inset itself.
const SHEET_CHROME: f32 = 28.0 + 8.0 + BOTTOM_PAD;
const RENEW_BEFORE_MS: i64 = 60_000;
const RENEW_EVERY_S: f64 = 10.0;
const JOIN_STARTUP_TIMEOUT_S: f64 = 30.0;

fn wall_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

/// True when the local HTTP API is enabled and configured to listen on a
/// non-loopback interface (matching `nikgob-runtime`'s `api_exposes_lan`).
pub(crate) fn lan_api_exposed(api: &ApiView) -> bool {
    if !api.enabled {
        return false;
    }
    let addr = api.address.trim();
    if addr.is_empty() {
        api.access == ApiAccess::Network
    } else {
        !addr.eq_ignore_ascii_case("localhost")
            && addr != "127.0.0.1"
            && addr != "::1"
            && addr
                .trim_start_matches('[')
                .trim_end_matches(']')
                .parse::<std::net::IpAddr>()
                .ok()
                .is_none_or(|ip| !ip.to_canonical().is_loopback())
    }
}

/// Returns `true` when `version` (optionally prefixed with `v` and suffixed
/// with `-prerelease` / `+build`) is older than `min` or unparseable.
pub(super) fn peer_version_older_than(version: &str, min: (u32, u32, u32)) -> bool {
    let raw = version.trim().trim_start_matches('v');
    let core = raw.split(['-', '+']).next().unwrap_or("");
    let mut parts = core.split('.');
    let parsed = (|| -> Option<(u32, u32, u32)> {
        let major = parts.next()?.parse::<u32>().ok()?;
        let minor = parts.next()?.parse::<u32>().ok()?;
        let patch = parts.next()?.parse::<u32>().ok()?;
        if parts.next().is_some() {
            return None;
        }
        Some((major, minor, patch))
    })();
    match parsed {
        Some(v) => v < min,
        None => true,
    }
}

pub(crate) fn request_open_nearby(ctx: &Context, nearby_id: &str) {
    ctx.data_mut(|d| d.insert_temp(Id::new(NEARBY_REQUEST), nearby_id.to_owned()));
    ctx.request_repaint();
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SheetView {
    #[default]
    Main,
    Nearby,
    Tv,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CopyTarget {
    Link,
    JoinMe(JoinMeCopy),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum JoinMeCopy {
    Link,
    Code,
}

pub(crate) struct JoinMePlateOpts<'a> {
    pub(crate) id_salt: &'a str,
    pub(crate) show_qr: bool,
    pub(crate) qr_size: f32,
    pub(crate) inset_x: f32,
    pub(crate) show_code_hint: bool,
    pub(crate) show_scan: bool,
    pub(crate) copied: Option<JoinMeCopy>,
}

impl<'a> JoinMePlateOpts<'a> {
    pub(crate) fn new(id_salt: &'a str, copied: Option<JoinMeCopy>) -> Self {
        Self {
            id_salt,
            show_qr: true,
            qr_size: 176.0,
            inset_x: 0.0,
            show_code_hint: false,
            show_scan: true,
            copied,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum JoinAction {
    Join,
    Admit(MeshScope),
    LeaveAndJoin,
    Merge,
}

#[derive(Default)]
enum JoinStartup {
    #[default]
    Idle,
    Waiting {
        action: JoinAction,
        since: f64,
        saw_enabled: bool,
    },
    Failed(MeshServiceError),
    Disabled,
    TimedOut,
}

#[derive(Default)]
pub struct TvPairSheet {
    open: bool,
    view: SheetView,
    body_h: f32,
    guest: bool,
    expanded: bool,
    paste_expanded: bool,
    confirm_leave: bool,
    requested_at: Option<f64>,
    has_invite: bool,
    switching_network: bool,
    copied: Option<(CopyTarget, f64)>,
    ticket: String,
    pairing_active: bool,
    last_pairing: MeshPairing,
    nearby: MeshNearbyView,
    nearby_code: String,
    nearby_error: bool,
    focus: bool,
    code: String,
    tv_used: bool,
    seen_tv_seq: Option<u64>,
    join_open: bool,
    join_h: f32,
    seen_join_seq: Option<u64>,
    join_confirm_leave: bool,
    join_startup: JoinStartup,
    join_pairing_active: bool,
    join_last_pairing: MeshPairing,
}

impl TvPairSheet {
    pub fn is_open(&self) -> bool {
        self.open || self.join_open
    }

    pub fn close(&mut self, out: &mut Vec<Command>) {
        if self.join_open {
            if let Some(seq) = self.seen_join_seq {
                out.push(Command::ClearPendingMeshJoin { seq });
            }
            if self.join_pairing_active {
                out.push(Command::MeshClearPairing);
            }
        }
        self.reset_join();
        if self.open {
            self.open = false;
            self.confirm_leave = false;
            self.paste_expanded = false;
            self.cancel_invite(out);
            if self.pairing_active {
                out.push(Command::MeshClearPairing);
            }
            if self.tv_used || self.view == SheetView::Tv {
                out.push(Command::ClearTvPair);
            }
        }
    }

    /// Unwinds nested confirmation steps and subviews back to the sheet root
    /// before closing the sheet itself.
    pub fn back(&mut self, state: &ViewState, out: &mut Vec<Command>) -> bool {
        if self.join_open {
            if self.join_confirm_leave {
                self.join_confirm_leave = false;
                self.join_startup = JoinStartup::Idle;
                if self.join_pairing_active {
                    self.join_pairing_active = false;
                    self.join_last_pairing.clone_from(&state.mesh.pairing);
                    out.push(Command::MeshClearPairing);
                }
                return true;
            }
            self.close(out);
            return true;
        }
        if !self.open {
            return false;
        }
        match self.view {
            SheetView::Main if self.confirm_leave => {
                self.confirm_leave = false;
            }
            SheetView::Nearby => {
                self.view = SheetView::Main;
                self.nearby_code.clear();
                self.nearby_error = false;
                self.focus = false;
                self.pairing_active = false;
                self.last_pairing.clone_from(&state.mesh.pairing);
                out.push(Command::MeshClearPairing);
            }
            SheetView::Tv if !matches!(state.tv_pair.status, TvPairStatus::Working) => {
                self.view = SheetView::Main;
                out.push(Command::ClearTvPair);
            }
            SheetView::Main | SheetView::Tv => {
                self.close(out);
            }
        }
        true
    }

    fn requests(&mut self, ctx: &Context, state: &ViewState, out: &mut Vec<Command>) {
        if let Some(join) = &state.pending_mesh_join {
            if self.seen_join_seq != Some(join.seq) {
                // Discard the old answer and any drag in progress.
                if self.join_open {
                    BottomSheet::rewind(ctx, Id::new(JOIN_SHEET));
                }
                self.join_open = false;
                self.close(out);
                self.seen_join_seq = Some(join.seq);
                self.join_last_pairing.clone_from(&state.mesh.pairing);
                self.join_open = true;
            }
        } else {
            self.reset_join();
            self.seen_join_seq = None;
        }
        if self.join_open {
            return;
        }

        let main = take_open_add_device_request(ctx);
        let nearby = ctx.data_mut(|d| d.remove_temp::<String>(Id::new(NEARBY_REQUEST)));
        let tv = take_open_request(ctx);
        let seq = state.tv_pair.pending_seq;
        let pending = state
            .pending_tv_pair_code
            .as_deref()
            .filter(|_| self.seen_tv_seq != Some(seq));
        if main || nearby.is_some() || tv || pending.is_some() {
            self.open_add(&state.mesh, out);
            if tv || pending.is_some() {
                if pending.is_some() {
                    self.seen_tv_seq = Some(seq);
                }
                self.open_tv(pending, out);
            } else if let Some(id) = nearby
                && let Some(device) = state.mesh.nearby.iter().find(|d| d.id == id)
            {
                self.open_nearby(device);
            }
        }
    }

    /// The host copies the returned value once, on the frame of the tap.
    pub fn show(
        &mut self,
        ctx: &Context,
        state: &ViewState,
        out: &mut Vec<Command>,
    ) -> Option<String> {
        let displayed_join = self.seen_join_seq;
        self.requests(ctx, state, out);
        if self.open {
            self.follow_pairing(&state.mesh, out);
        }
        if self.join_open {
            self.follow_join_pairing(&state.mesh, out);
        }

        let mut copy = None;
        let (height, dismissed) = bottom_sheet(ctx, ADD_SHEET, self.open, self.body_h, |ui| {
            match self.view {
                SheetView::Main => copy = self.main_view(ui, state, out),
                SheetView::Nearby => self.nearby_view(ui, state, out),
                SheetView::Tv => self.tv_view(ui, state, out),
            }
        });
        self.body_h = height;
        if dismissed {
            self.close(out);
        } else if self.open && self.view == SheetView::Main {
            self.renew_invite(ctx, &state.mesh, out);
        }

        let (height, dismissed) =
            bottom_sheet(ctx, JOIN_SHEET, self.join_open, self.join_h, |ui| {
                if let Some(join) = &state.pending_mesh_join {
                    // A touch started on the previous invitation belongs to it.
                    ui.push_id(join.seq, |ui| self.confirm_join(ui, state, join, out));
                }
            });
        self.join_h = height;
        if dismissed && self.seen_join_seq == displayed_join {
            self.close(out);
        } else if self.join_open {
            // Cancel takes precedence if Mesh also started on this frame.
            self.follow_queued_join(ctx, state, out);
        }
        copy
    }

    fn copied(&self, ctx: &Context) -> Option<CopyTarget> {
        recent_copy(ctx, self.copied)
    }
}

pub(crate) fn recent_copy<T: Copy>(ctx: &Context, copied: Option<(T, f64)>) -> Option<T> {
    let (kind, at) = copied?;
    let left = 2.5 - (anim::now(ctx) - at);
    if left <= 0.0 {
        return None;
    }
    ctx.request_repaint_after(Duration::from_secs_f64(left));
    Some(kind)
}

// Measure wrapped text on the first spring frame. The sheet provides scrolling
// on small screens and caps the available room above the keyboard.
fn bottom_sheet(
    ctx: &Context,
    id: &str,
    open: bool,
    height: f32,
    content: impl FnOnce(&mut Ui),
) -> (f32, bool) {
    let mut visible = open;
    let mut measured = height;
    let h = if height > 0.0 {
        height + SHEET_CHROME
    } else {
        ctx.content_rect().height()
    };
    let result = BottomSheet::new(id)
        .height(h)
        .max_width(520.0)
        .header_height(48.0)
        .padding(20.0, BOTTOM_PAD)
        .show(ctx, &mut visible, |ui| {
            if !open {
                ui.disable();
            }
            ui.spacing_mut().item_spacing.y = 0.0;
            content(ui);
            // The final Size::S hit target extends 4 dp below its visual.
            if open {
                measured = (ui.min_rect().height() + 4.0).ceil();
                if (height - measured).abs() >= 1.0 {
                    ctx.request_discard("Fit phone pairing sheet to its content");
                }
            }
        });
    (measured, result.dismissed)
}

pub(crate) fn awaiting_key_block(
    ui: &mut Ui,
    mesh: &MeshView,
    loc: Locale,
    out: &mut Vec<Command>,
    sync_id: &str,
) {
    let m = mesh_in(loc);
    let holder = mesh.online_holder_name();
    if let Some(name) = holder {
        banner(ui, Icon::Sync, &fmt_awaiting_ring_key_from_in(loc, name));
    } else {
        ui.label(TypeRole::TitleMedium.emphasized().rich_para(
            m.awaiting_ring_key_title,
            Theme::get(ui.ctx()).scheme.on_surface,
        ));
    }
    if let Some(name) = mesh.outdated_holder_name() {
        ui.add_space(8.0);
        banner(ui, Icon::Info, &fmt_ring_key_holder_outdated_in(loc, name));
    } else if holder.is_none() {
        ui.add_space(8.0);
        banner(ui, Icon::Info, m.awaiting_ring_key_offline);
    }
    if mesh.ring_key_sync_busy {
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            ui.add(LoadingIndicator::new().size(20.0));
            let ink = Theme::get(ui.ctx()).scheme.on_surface_variant;
            let status = TypeRole::BodyMedium
                .style()
                .rich_para(m.ring_key_sync_requested, ink);
            ui.add(egui::Label::new(status).wrap());
        });
        ui.ctx().request_repaint();
    }
    ui.add_space(16.0);
    let sync = Button::new(m.sync_ring_key_btn)
        .icon(Icon::Sync)
        .style(Style::Tonal)
        .size(Size::M)
        .min_width(ui.available_width())
        .enabled(mesh.running && !mesh.ring_key_sync_busy)
        .id_salt(sync_id);
    if ui.add(sync).clicked() && mesh.running && !mesh.ring_key_sync_busy {
        out.push(Command::MeshSyncRingKey);
    }
}

fn heading(ui: &mut Ui, title: &str) {
    let s = Theme::get(ui.ctx()).scheme;
    ui.label(
        TypeRole::HeadlineSmall
            .emphasized()
            .rich_para(title, s.on_surface),
    );
    ui.add_space(16.0);
}

fn paragraph(ui: &mut Ui, body: &str) {
    let s = Theme::get(ui.ctx()).scheme;
    ui.label(
        TypeRole::BodyMedium
            .style()
            .rich_para(body, s.on_surface_variant),
    );
}

fn caption(ui: &mut Ui, body: &str) {
    let ink = Theme::get(ui.ctx()).scheme.on_surface_variant;
    let g = text::centred(
        ui,
        body,
        TypeRole::BodyMedium.style(),
        ink,
        ui.available_width(),
        usize::MAX,
    );
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), g.size().y), Sense::hover());
    ui.painter().galley(row.center_top(), g, ink);
}

fn primary(ui: &Ui, label: &str) -> Button {
    Button::new(label)
        .size(Size::M)
        .min_width(ui.available_width())
        .emphasized(true)
}

fn action(ui: &mut Ui, label: &str, style: Style) -> bool {
    let button = if style == Style::Filled {
        primary(ui, label)
    } else {
        let size = if matches!(style, Style::Outlined | Style::Tonal) {
            Size::M
        } else {
            Size::S
        };
        Button::new(label)
            .size(size)
            .min_width(ui.available_width())
            .style(style)
    };
    ui.add(button.id_salt(label)).clicked()
}

fn spinner(ui: &mut Ui, rect: Rect) {
    parts::put(
        ui,
        Rect::from_center_size(rect.center(), vec2(32.0, 32.0)),
        LoadingIndicator::new().size(32.0),
    );
}

fn pairing_feedback(ui: &mut Ui, mesh: &MeshView, loc: Locale) {
    match &mesh.pairing {
        MeshPairing::Working => {
            ui.add_space(12.0);
            let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 48.0), Sense::hover());
            spinner(ui, row);
        }
        MeshPairing::Failed(why) => {
            ui.add_space(12.0);
            banner(ui, Icon::Error, &why.text_in(loc));
        }
        _ => {}
    }
}

fn banner(ui: &mut Ui, icon: Icon, body: &str) {
    let s = Theme::get(ui.ctx()).scheme;
    let (fill, ink) = if icon == Icon::Error {
        (s.error_container, s.on_error_container)
    } else {
        (s.surface_container_high, s.on_surface_variant)
    };
    egui::Frame::NONE
        .fill(fill)
        .corner_radius(16)
        .inner_margin(egui::Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.x = 10.0;
            ui.horizontal(|ui| {
                ui.add(icon.widget(true, ink, 22.0));
                ui.add(egui::Label::new(TypeRole::BodyMedium.style().rich_para(body, ink)).wrap());
            });
        });
}

fn pill(ui: &mut Ui, label: &str, icon: Option<Icon>) {
    let s = Theme::get(ui.ctx()).scheme;
    let width = ui.available_width();
    let pad = if icon.is_some() { 48.0 } else { 24.0 };
    let g = text::line(
        ui,
        label,
        TypeRole::LabelMedium.emphasized(),
        s.on_surface,
        width - pad,
    );
    let (row, _) = ui.allocate_exact_size(vec2(width, 34.0), Sense::hover());
    let pill = Rect::from_center_size(row.center(), vec2(g.size().x + pad, row.height()));
    paint::container(
        ui.painter(),
        pill,
        Radii::all(17.0),
        s.surface_container_high,
        Stroke::NONE,
    );
    if let Some(icon) = icon {
        let center = pos2(pill.left() + 21.0, pill.center().y);
        icon.widget(false, s.primary, 18.0)
            .paint_at(ui, Rect::from_center_size(center, vec2(18.0, 18.0)));
    }
    let at = pos2(
        pill.right() - 12.0 - g.size().x,
        pill.center().y - g.size().y * 0.5,
    );
    ui.painter().galley(at, g, s.on_surface);
}

fn back_row(ui: &mut Ui, loc: Locale, title: &str, enabled: bool) -> bool {
    let s = Theme::get(ui.ctx()).scheme;
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 48.0), Sense::hover());
    let side = Size::S.height();
    let square =
        Rect::from_center_size(row.left_center() + vec2(side * 0.5, 0.0), vec2(side, side));
    let back = IconButton::new(Icon::ArrowBack)
        .size(Size::S)
        .enabled(enabled)
        .tooltip(common_in(loc).back)
        .id_salt("phone-pair-back");
    let clicked = parts::put(ui, square, back).clicked();
    if !title.is_empty() {
        let g = text::line(
            ui,
            title,
            TypeRole::TitleLarge.style(),
            s.on_surface,
            row.width() - 52.0,
        );
        ui.painter().galley(
            pos2(row.left() + 52.0, row.center().y - g.size().y * 0.5),
            g,
            s.on_surface,
        );
    }
    ui.add_space(8.0);
    clicked && enabled
}

/// The QR, offline link and local pairing code all identify this device.
/// Only the tapped value goes to the host clipboard.
pub(crate) fn join_me_plate(
    ui: &mut Ui,
    mesh: &MeshView,
    loc: Locale,
    opts: JoinMePlateOpts<'_>,
) -> Option<(JoinMeCopy, String)> {
    let m = mesh_in(loc);
    let mut copy = None;
    ui.push_id(opts.id_salt, |ui| {
        egui::Frame::NONE
            .inner_margin(egui::Margin::symmetric(opts.inset_x as i8, 0))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if opts.show_qr
                    && let Some(url) = &mesh.join_qr_url
                {
                    let size = opts.qr_size.min(ui.available_width());
                    let (row, _) =
                        ui.allocate_exact_size(vec2(ui.available_width(), size), Sense::hover());
                    let rect = Rect::from_center_size(row.center(), vec2(size, size));
                    let qr_id = ui.id().with("qr");
                    qr::paint_qr(ui, rect, url, qr_id, None);
                    ui.add_space(10.0);
                    caption(ui, m.join_me_qr_hint);
                    ui.add_space(10.0);
                    let (label, icon) = if opts.copied == Some(JoinMeCopy::Link) {
                        (settings_tabs_in(loc).copied, Icon::Check)
                    } else {
                        (m.qr_join_copy_link, Icon::ContentCopy)
                    };
                    let button = Button::new(label)
                        .icon(icon)
                        .style(Style::Tonal)
                        .size(Size::S)
                        .min_width(ui.available_width())
                        .id_salt("link");
                    if ui.add(button).clicked() {
                        copy = Some((JoinMeCopy::Link, url.clone()));
                    }
                    if mesh.code.is_some() {
                        ui.add_space(14.0);
                    }
                }
                if let Some(raw) = &mesh.code {
                    let (digits, display) = format_six_digits(raw);
                    if code_plate(ui, loc, &display, opts.copied == Some(JoinMeCopy::Code)) {
                        copy = Some((JoinMeCopy::Code, digits));
                    }
                    if opts.show_code_hint {
                        ui.add_space(8.0);
                        caption(ui, m.this_device_code_hint);
                    }
                }
                if opts.show_scan && scan::available(ui.ctx()) {
                    if mesh.code.is_some() || (opts.show_qr && mesh.join_qr_url.is_some()) {
                        ui.add_space(12.0);
                    }
                    scan::button(ui, loc, mesh.pairing != MeshPairing::Working, "scan");
                }
            });
    });
    if copy.is_some() {
        ui.ctx().request_repaint();
    }
    copy
}

fn code_plate(ui: &mut Ui, loc: Locale, display: &str, copied: bool) -> bool {
    let s = Theme::get(ui.ctx()).scheme;
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(vec2(width, 88.0), Sense::click());
    let label = if copied {
        settings_tabs_in(loc).copied
    } else {
        mesh_in(loc).this_device_code
    };
    let title = text::centred(
        ui,
        label,
        TypeRole::LabelLarge.style(),
        s.on_surface_variant,
        width - 24.0,
        1,
    );
    let code = text::centred(
        ui,
        display,
        TypeRole::DisplaySmall.style(),
        s.primary,
        width - 72.0,
        1,
    );
    let radii = Radii::all(20.0);
    paint::container(
        ui.painter(),
        rect,
        radii,
        s.surface_container_high,
        Stroke::NONE,
    );
    if response.is_pointer_button_down_on() {
        paint::state_layer(ui.painter(), rect, radii, s.primary, 0.1);
    }
    ui.painter().galley(
        rect.center_top() + vec2(0.0, 10.0),
        title,
        s.on_surface_variant,
    );
    ui.painter()
        .galley(rect.center_top() + vec2(0.0, 32.0), code, s.primary);
    let icon = if copied {
        Icon::Check
    } else {
        Icon::ContentCopy
    };
    let at = rect.right_center() - vec2(24.0, 0.0);
    icon.widget(false, s.primary, 20.0)
        .paint_at(ui, Rect::from_center_size(at, vec2(20.0, 20.0)));
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, true, format!("{label} {display}"))
    });
    response.clicked()
}

// Keep the full label readable on narrow phones, including the longer Russian text.
fn disclosure(ui: &mut Ui, label: &str, expanded: bool) -> bool {
    let s = Theme::get(ui.ctx()).scheme;
    let width = ui.available_width();
    let g = text::centred(
        ui,
        label,
        TypeRole::LabelLarge.emphasized(),
        s.primary,
        width - 56.0,
        2,
    );
    let (row, response) =
        ui.allocate_exact_size(vec2(width, (g.size().y + 16.0).max(48.0)), Sense::click());
    if response.is_pointer_button_down_on() {
        paint::state_layer(ui.painter(), row, Radii::all(24.0), s.primary, 0.1);
    }
    let center = row.center() - vec2(14.0, 0.0);
    ui.painter()
        .galley(center - vec2(0.0, g.size().y * 0.5), g, s.primary);
    let icon = if expanded {
        Icon::ExpandLess
    } else {
        Icon::ExpandMore
    };
    icon.widget(false, s.primary, 20.0).paint_at(
        ui,
        Rect::from_center_size(row.right_center() - vec2(18.0, 0.0), vec2(20.0, 20.0)),
    );
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Button, true, expanded, label)
    });
    response.clicked()
}

#[cfg(test)]
pub(crate) mod fixtures {
    use nikgob_core::mesh_ticket::{RawInviteTicket, RawJoinTicket};

    pub(crate) fn invite_ticket() -> String {
        RawInviteTicket {
            holder: [7; 32],
            invite: [3; 8],
            secret: [9; 16],
            expires_ms: i64::MAX,
            addrs: vec!["192.168.1.42:47220".parse().unwrap()],
        }
        .encode()
    }

    pub(crate) fn join_ticket() -> String {
        RawJoinTicket {
            node_id: [5; 32],
            code: *b"042917",
            expires_ms: i64::MAX,
            addrs: vec!["192.168.1.55:47220".parse().unwrap()],
            name: Some("Phone".into()),
        }
        .encode()
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::{invite_ticket, join_ticket};
    use super::*;
    use egui::{Event, Key, Modifiers, PointerButton, Pos2, Shape};
    use nikgob_core::i18n::{mesh::fmt_admit_device_title_in, mobile_in};
    use nikgob_core::mesh_ticket::{pair_deep_link, pair_url};
    use nikgob_md3e::components::sheet;
    use nikgob_md3e::screens::tv_pair_dialog::request_open_add_device;
    use nikgob_view::{LangPref, MeshInvite, MeshNodeView, MeshPairingError, MeshPendingKind, PendingMeshJoin};

    struct Phone {
        ctx: Context,
        sheet: TvPairSheet,
        state: ViewState,
        time: f64,
        out: Vec<Command>,
        shapes: Vec<egui::epaint::ClippedShape>,
        copy: Option<String>,
    }

    impl Phone {
        fn new() -> Self {
            let ctx = Context::default();
            let mut fonts = egui::FontDefinitions::default();
            nikgob_md3e::typography::install_fonts(&mut fonts);
            ctx.set_fonts(fonts);
            nikgob_md3e::icons::install(&ctx);
            Theme::default().install(&ctx);
            nikgob_md3e::set_phone(&ctx, true);
            sheet::set_bottom_inset(&ctx, 32.0);
            let mut state = ViewState::default();
            state.prefs.language = LangPref::En;
            state.mesh.enabled = true;
            state.mesh.running = true;
            Self {
                ctx,
                sheet: TvPairSheet::default(),
                state,
                time: 0.0,
                out: Vec::new(),
                shapes: Vec::new(),
                copy: None,
            }
        }

        fn step(&mut self, events: Vec<Event>) {
            self.time += 0.1;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(360.0, 844.0))),
                time: Some(self.time),
                events,
                ..Default::default()
            };
            let mut done = self.ctx.run_ui(input, |ui| {
                if let Some(value) = self.sheet.show(ui.ctx(), &self.state, &mut self.out) {
                    self.copy = Some(value);
                }
            });
            assert!(
                !done
                    .platform_output
                    .commands
                    .iter()
                    .any(|c| matches!(c, egui::OutputCommand::CopyText(_)))
            );
            done.textures_delta.clear();
            self.shapes = done.shapes;
        }

        fn settle(&mut self) {
            for _ in 0..8 {
                self.step(vec![]);
            }
        }

        fn open(&mut self) {
            request_open_add_device(&self.ctx);
            self.settle();
            assert!(self.sheet.is_open());
            assert_eq!(self.sheet.view, SheetView::Main);
        }

        fn invite(&mut self, scope: MeshScope) {
            self.state.mesh.invite = Some(MeshInvite {
                ticket: invite_ticket(),
                scope,
                expires_ms: i64::MAX,
            });
        }

        fn pending(&mut self, seq: u64) {
            self.state.pending_mesh_join = Some(PendingMeshJoin {
                ticket: invite_ticket(),
                kind: MeshPendingKind::Invite,
                host_hint: Some("192.168.1.42".into()),
                device_name: None,
                seq,
            });
            self.settle();
        }

        fn pending_admit(&mut self, seq: u64, device_name: Option<&str>) {
            self.state.pending_mesh_join = Some(PendingMeshJoin {
                ticket: join_ticket(),
                kind: MeshPendingKind::AdmitDevice,
                host_hint: Some("192.168.1.55".into()),
                device_name: device_name.map(str::to_owned),
                seq,
            });
            self.settle();
        }

        fn count_text(&self, label: &str) -> usize {
            self.shapes
                .iter()
                .filter(|s| matches!(&s.shape, Shape::Text(t) if t.galley.text() == label))
                .count()
        }

        fn text_rect(&self, label: &str) -> Option<Rect> {
            // The TV title and button have the same label. The button is last.
            self.shapes.iter().rev().find_map(|s| match &s.shape {
                Shape::Text(t) if t.galley.text() == label => {
                    Some(t.galley.rect.translate(t.pos.to_vec2()))
                }
                _ => None,
            })
        }

        fn has(&self, label: &str) -> bool {
            self.text_rect(label).is_some()
        }

        fn tap(&mut self, label: &str) {
            let rect = self
                .text_rect(label)
                .unwrap_or_else(|| panic!("missing {label}"));
            self.tap_at(rect.center());
        }

        fn tap_at(&mut self, pos: Pos2) {
            self.step(vec![Event::PointerMoved(pos)]);
            self.step(vec![pointer(pos, true)]);
            self.step(vec![pointer(pos, false)]);
            self.step(vec![]);
            self.step(vec![]);
        }

        fn back_arrow(&mut self) {
            let strip = self
                .ctx
                .read_response(Id::new(ADD_SHEET).with("grab"))
                .unwrap()
                .rect;
            self.tap_at(strip.left_bottom() + vec2(40.0, 8.0 + 24.0));
        }

        fn expect(&mut self, commands: &[Command]) {
            assert_eq!(self.out.as_slice(), commands);
            self.out.clear();
        }
    }

    fn pointer(pos: Pos2, pressed: bool) -> Event {
        Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        }
    }

    fn key(key: Key) -> Event {
        Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }
    }

    #[test]
    fn owner_shares_only_the_selected_scope_and_cancels_on_close() {
        let mut p = Phone::new();
        let m = mesh_in(Locale::En);
        let copied = settings_tabs_in(Locale::En).copied;
        p.state.mesh.paired = true;
        p.state.mesh.ring_holder = true;
        p.open();
        p.expect(&[Command::MeshCreateInvite {
            scope: MeshScope::Owner,
        }]);
        assert!(p.has(m.add_device) && p.has(m.qr_scan_hint) && p.has(m.tv_connect_by_code));
        assert!(!p.has(m.add_tab_device) && !p.has(m.kind_tv));
        p.tap(m.qr_join_copy_link);
        assert!(p.copy.is_none());
        p.invite(MeshScope::Owner);
        p.settle();
        assert!(!p.has(&invite_ticket()));
        assert!(p.shapes.iter().any(|s| matches!(&s.shape, Shape::Rect(r)
            if r.rect.size() == vec2(196.0, 196.0) && r.rect.center().x == 180.0)));
        p.tap(m.qr_join_copy_link);
        assert_eq!(p.copy.take(), Some(pair_url(&invite_ticket())));
        assert!(p.has(copied));
        assert!(!p.has(m.copy_offline_link));
        p.tap(m.guest);
        p.expect(&[Command::MeshCreateInvite {
            scope: MeshScope::Guest,
        }]);
        assert!(p.has(m.qr_guest_hint));
        assert!(!p.has(copied) && p.count_text(m.qr_guest_badge) == 1);
        p.tap(m.qr_join_copy_link);
        assert!(p.copy.is_none());
        p.invite(MeshScope::Guest);
        p.settle();
        assert_eq!(p.count_text(m.qr_guest_badge), 2);
        p.tap(m.qr_join_copy_link);
        assert_eq!(p.copy.take(), Some(pair_url(&invite_ticket())));
        p.time += 2.5;
        p.step(vec![]);
        assert!(p.has(m.qr_join_copy_link) && !p.has(copied));
        p.sheet.close(&mut p.out);
        p.sheet.close(&mut p.out);
        p.expect(&[Command::MeshCancelInvite]);
    }

    #[test]
    fn scanner_is_offered_only_when_the_host_has_a_camera() {
        fn take_request(p: &Phone) -> Option<Locale> {
            let key = Id::new(scan::REQUEST_KEY);
            p.ctx.data_mut(|d| {
                let loc = d.get_temp::<Locale>(key);
                if loc.is_some() {
                    d.remove::<Locale>(key);
                }
                loc
            })
        }

        let mut p = Phone::new();
        let m = mesh_in(Locale::En);
        p.open();
        assert!(!p.has(m.qr_scan_button));
        p.sheet.close(&mut p.out);
        p.settle();
        p.out.clear();

        p.ctx
            .data_mut(|d| d.insert_temp(Id::new(scan::AVAILABLE_KEY), true));
        // Mesh off: user can still scan a desktop QR (join_confirm turns Mesh on).
        p.state.mesh.enabled = false;
        p.open();
        assert_eq!(p.count_text(m.qr_scan_button), 1);
        p.out.clear();
        p.tap(m.qr_scan_button);
        assert_eq!(take_request(&p), Some(Locale::En));
        assert!(p.out.is_empty());
        p.sheet.close(&mut p.out);
        p.settle();
        p.state.mesh.enabled = true;

        // Unpaired with Join-Me QR and code shown: still only one scan button.
        p.state.mesh.join_qr_url = Some(pair_url(&join_ticket()));
        p.state.mesh.code = Some("123456".into());
        p.open();
        assert_eq!(p.count_text(m.qr_scan_button), 1);
        p.sheet.close(&mut p.out);
        p.settle();
        p.state.mesh.join_qr_url = None;
        p.state.mesh.code = None;

        // Unpaired: tapping Scan QR code requests the host scanner without closing.
        p.open();
        assert_eq!(p.count_text(m.qr_scan_button), 1);
        p.out.clear();
        p.tap(m.qr_scan_button);
        assert_eq!(take_request(&p), Some(Locale::En));
        assert!(p.out.is_empty() && p.sheet.is_open());

        // TV code entry: the TV's QR code carries the code.
        p.tap(m.tv_connect_by_code);
        assert_eq!(p.sheet.view, SheetView::Tv);
        p.out.clear();
        p.tap(m.qr_scan_button);
        assert_eq!(take_request(&p), Some(Locale::En));
        assert!(p.out.is_empty());
        p.sheet.close(&mut p.out);
        p.settle();
        p.out.clear();

        // Owner: admit a new device by scanning its Join-Me QR.
        p.state.prefs.language = LangPref::Ru;
        p.state.mesh.paired = true;
        p.state.mesh.ring_holder = true;
        p.open();
        let ru = mesh_in(Locale::Ru);
        assert!(p.has(ru.qr_scan_button));
        p.out.clear();
        p.tap(ru.qr_scan_button);
        assert_eq!(take_request(&p), Some(Locale::Ru));
        assert!(p.out.is_empty());

        // Pairing in progress: the scanner cannot start another attempt.
        p.state.mesh.pairing = MeshPairing::Working;
        p.settle();
        p.tap(ru.qr_scan_button);
        assert_eq!(take_request(&p), None);
    }

    #[test]
    fn expired_and_empty_invites_cannot_be_shown_or_copied() {
        let mut p = Phone::new();
        let m = mesh_in(Locale::En);
        p.state.mesh.paired = true;
        p.state.mesh.ring_holder = true;
        p.open();
        p.tap(m.guest);
        p.invite(MeshScope::Guest);
        p.state.mesh.invite.as_mut().unwrap().expires_ms = wall_ms();
        p.settle();
        assert_eq!(p.count_text(m.qr_guest_badge), 1);
        p.tap(m.qr_join_copy_link);
        assert!(p.copy.is_none());

        p.invite(MeshScope::Guest);
        p.state.mesh.invite.as_mut().unwrap().ticket.clear();
        p.out.clear();
        p.time += RENEW_EVERY_S;
        p.settle();
        p.expect(&[Command::MeshCreateInvite {
            scope: MeshScope::Guest,
        }]);
        assert_eq!(p.count_text(m.qr_guest_badge), 1);
        p.tap(m.qr_join_copy_link);
        assert!(p.copy.is_none());
    }

    #[test]
    fn refresh_is_throttled_and_stops_after_dismissal() {
        let mut p = Phone::new();
        p.state.mesh.paired = true;
        p.state.mesh.ring_holder = true;
        p.invite(MeshScope::Owner);
        let create = Command::MeshCreateInvite {
            scope: MeshScope::Owner,
        };
        p.open();
        p.expect(std::slice::from_ref(&create));
        p.time += 15.0;
        p.step(vec![]);
        p.expect(&[]);
        p.state.mesh.invite.as_mut().unwrap().expires_ms = wall_ms() + 55_000;
        p.step(vec![]);
        p.expect(std::slice::from_ref(&create));
        p.state.mesh.invite = None;
        p.time += 9.0;
        p.step(vec![]);
        p.expect(&[]);
        p.time += 1.0;
        p.step(vec![]);
        p.expect(&[create]);
        p.step(vec![key(Key::Escape)]);
        p.time += 12.0;
        p.settle();
        p.expect(&[Command::MeshCancelInvite]);
        assert!(!p.sheet.is_open());
    }

    #[test]
    fn unpaired_keeps_its_code_and_only_requests_a_qr_while_expanded() {
        let mut p = Phone::new();
        let m = mesh_in(Locale::En);
        let copied = settings_tabs_in(Locale::En).copied;
        p.state.mesh.code = Some("042917".into());
        p.open();
        assert!(
            p.has(m.this_device_code)
                && p.has(m.qr_create_new_network)
                && !p.has(m.qr_join_copy_link)
        );
        p.tap("042 917");
        assert_eq!(p.copy.take().as_deref(), Some("042917"));
        assert!(p.has(copied));
        p.expect(&[]);
        p.tap(m.qr_create_new_network);
        p.expect(&[Command::MeshCreateInvite {
            scope: MeshScope::Owner,
        }]);
        p.invite(MeshScope::Owner);
        p.settle();
        assert!(p.has("042 917") && !p.has(m.qr_create_new_hint));
        assert!(!p.has(m.guest));
        p.tap(m.qr_join_copy_link);
        assert_eq!(p.copy.take(), Some(pair_url(&invite_ticket())));
        p.tap(m.qr_create_new_network);
        p.expect(&[Command::MeshCancelInvite]);
        p.state.mesh.invite = None;
        p.time += 20.0;
        p.settle();
        assert!(!p.has(m.qr_join_copy_link));
        p.expect(&[]);
    }

    #[test]
    fn unpaired_validates_pasted_links_reports_failure_and_closes_on_success() {
        let mut p = Phone::new();
        let m = mesh_in(Locale::En);
        let connect = mobile_in(Locale::En).connect;
        p.open();
        p.tap(connect);
        p.expect(&[]);
        p.tap(m.qr_join_have_invite);
        p.step(vec![Event::Paste(pair_url(&invite_ticket()))]);
        assert_eq!(p.sheet.ticket, pair_url(&invite_ticket()));
        p.tap(connect);
        p.expect(&[Command::MeshJoin {
            ticket: invite_ticket(),
        }]);
        p.state.mesh.pairing = MeshPairing::Working;
        p.settle();
        p.tap(connect);
        p.expect(&[]);
        p.state.mesh.pairing = MeshPairing::Failed(MeshPairingError::NoLink);
        p.settle();
        assert!(p.has(m.no_link));
        p.tap(m.qr_join_have_invite);
        p.step(vec![Event::Paste(invite_ticket())]);
        p.step(vec![key(Key::Enter)]);
        p.expect(&[Command::MeshJoin {
            ticket: invite_ticket(),
        }]);
        p.state.mesh.pairing = MeshPairing::Done {
            node_id: "pc".into(),
        };
        p.settle();
        assert!(!p.sheet.is_open());
        p.expect(&[Command::MeshClearPairing]);
    }

    #[test]
    fn disabled_guest_and_awaiting_key_actions_do_not_offer_an_invite() {
        let mut p = Phone::new();
        let m = mesh_in(Locale::Ru);
        p.state.prefs.language = LangPref::Ru;
        p.state.mesh.enabled = false;
        p.open();
        assert!(p.has(m.mesh_off));
        p.tap(m.turn_on);
        p.expect(&[Command::MeshSetEnabled(true)]);

        // Owner awaiting ring.key sees holder name and Request key button.
        p.state.mesh.enabled = true;
        p.state.mesh.paired = true;
        p.state.mesh.awaiting_ring_key = true;
        p.state.mesh.online_holders = vec!["ПК".into()];
        p.settle();
        assert!(
            p.has(&fmt_awaiting_ring_key_from_in(Locale::Ru, "ПК")) && !p.has(m.qr_join_copy_link)
        );
        p.tap(m.sync_ring_key_btn);
        p.expect(&[Command::MeshSyncRingKey]);

        // Offline holder falls back to offline instruction.
        p.state.mesh.online_holders.clear();
        p.settle();
        assert!(p.has(m.awaiting_ring_key_offline));

        // Guest sees guest_cannot_add and Leave network confirmation.
        p.state.mesh.awaiting_ring_key = false;
        p.state.mesh.my_scope = MeshScope::Guest;
        p.settle();
        assert!(p.has(m.guest_cannot_add) && !p.has(m.sync_ring_key_btn));
        p.tap(m.leave_network);
        assert!(p.has(m.leave_network_body));
        p.tap(common_in(Locale::Ru).cancel);
        assert!(!p.has(m.leave_network_body));
        p.expect(&[]);
        p.tap(m.leave_network);
        p.tap(m.leave_network_confirm);
        p.expect(&[Command::MeshLeave]);
        assert!(!p.sheet.is_open());
    }

    #[test]
    fn awaiting_key_shows_outdated_holders_and_disables_repeat_requests_while_busy() {
        let mut p = Phone::new();
        let loc = Locale::En;
        let m = mesh_in(loc);
        p.state.mesh.paired = true;
        p.state.mesh.awaiting_ring_key = true;
        p.state.mesh.online_holders = vec!["Desktop".into()];
        p.state.mesh.outdated_holders = vec!["Laptop".into()];
        p.state.mesh.ring_key_sync_busy = true;
        p.open();
        let outdated = fmt_ring_key_holder_outdated_in(loc, "Laptop");
        assert!(p.has(&fmt_awaiting_ring_key_from_in(loc, "Desktop")));
        assert!(p.has(&outdated) && !p.has(m.awaiting_ring_key_offline));
        let status = p.text_rect(m.ring_key_sync_requested).expect("sync status");
        assert!(
            p.shapes.iter().any(|s| {
                matches!(&s.shape, Shape::Mesh(_))
                    && s.shape
                        .visual_bounding_rect()
                        .intersects(Rect::from_min_max(
                            status.left_top() - vec2(36.0, 0.0),
                            status.left_bottom(),
                        ))
            }),
            "loading indicator beside the request status"
        );
        p.tap(m.sync_ring_key_btn);
        p.expect(&[]);

        p.state.mesh.online_holders.clear();
        p.state.mesh.ring_key_sync_busy = false;
        p.state.mesh.running = false;
        p.settle();
        assert!(p.has(m.awaiting_ring_key_title) && p.has(&outdated));
        assert!(!p.has(m.awaiting_ring_key_offline) && !p.has(m.ring_key_sync_requested));
        p.tap(m.sync_ring_key_btn);
        p.expect(&[]);
        p.state.mesh.running = true;
        p.settle();
        p.tap(m.sync_ring_key_btn);
        p.expect(&[Command::MeshSyncRingKey]);
    }

    #[test]
    fn footer_opens_one_tv_editor_and_back_is_disabled_while_working() {
        let mut p = Phone::new();
        let m = mesh_in(Locale::En);
        p.state.mesh.this.name = "Pixel".into();
        p.open();
        p.tap(m.tv_connect_by_code);
        p.expect(&[Command::ClearTvPair]);
        assert_eq!(p.sheet.view, SheetView::Tv);
        assert!(p.has("This phone · Pixel") && p.has(m.tv_pair_guest_note));
        assert!(!p.has(m.tv_pair_code_label) && !p.has(m.add_tab_device));
        p.step(vec![Event::Paste("482-917".into())]);
        assert_eq!(p.sheet.code, "482 917");
        p.expect(&[]);
        p.tap(m.connect_tv);
        p.expect(&[Command::ApproveTvPair {
            code: "482917".into(),
            remote: false,
            target_host: None,
        }]);
        p.state.tv_pair.status = TvPairStatus::Working;
        p.settle();
        assert!(p.has(m.tv_pair_connecting));
        p.back_arrow();
        p.expect(&[]);
        assert_eq!(p.sheet.view, SheetView::Tv);
        p.state.tv_pair.status = TvPairStatus::Error(m.tv_pair_err_guest_only.into());
        p.settle();
        assert!(p.has(m.tv_pair_err_guest_only));
        p.back_arrow();
        p.expect(&[Command::ClearTvPair]);
        assert_eq!(p.sheet.view, SheetView::Main);
        p.sheet.close(&mut p.out);
        p.expect(&[Command::ClearTvPair]);
    }

    #[test]
    fn tv_deep_link_prefills_once_and_done_allows_another_code() {
        let mut p = Phone::new();
        p.state.prefs.language = LangPref::Ru;
        let m = mesh_in(Locale::Ru);
        p.state.pending_tv_pair_code = Some("042917".into());
        p.state.tv_pair.pending_seq = 1;
        p.settle();
        assert_eq!(p.sheet.view, SheetView::Tv);
        assert_eq!(p.sheet.code, "042 917");
        assert!(!p.has("042 917"));
        let digits: String = p
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                Shape::Text(t) if t.galley.text().len() == 1 => {
                    t.galley.text().chars().next().filter(char::is_ascii_digit)
                }
                _ => None,
            })
            .collect();
        assert_eq!(digits, "042917");
        p.expect(&[]);
        p.state.tv_pair.status = TvPairStatus::Done {
            device: "LG OLED".into(),
        };
        p.settle();
        assert!(p.has("LG OLED") && p.has(m.tv_pair_done));
        p.tap(m.tv_pair_other_code);
        p.state.tv_pair.status = TvPairStatus::Idle;
        p.settle();
        assert!(p.sheet.code.is_empty());
        p.tap(common_in(Locale::Ru).cancel);
        p.expect(&[Command::ClearTvPair, Command::ClearTvPair]);
        assert!(!p.sheet.is_open());
        p.state.tv_pair.pending_seq += 1;
        p.state.tv_pair.status = TvPairStatus::Done {
            device: "LG OLED".into(),
        };
        p.settle();
        p.tap(m.tv_pair_done);
        p.expect(&[Command::ClearTvPair]);
        assert!(!p.sheet.is_open());
    }

    #[test]
    fn tv_link_cancels_existing_invite_and_ignores_late_mesh_completion() {
        let mut p = Phone::new();
        p.invite(MeshScope::Owner);
        p.state.pending_tv_pair_code = Some("042917".into());
        p.state.tv_pair.pending_seq = 1;
        p.settle();
        p.expect(&[Command::MeshCancelInvite]);
        p.state.mesh.invite = None;
        p.state.mesh.pairing = MeshPairing::Done {
            node_id: "pc".into(),
        };
        p.settle();
        assert!(p.sheet.is_open() && p.sheet.view == SheetView::Tv);
        assert_eq!(p.sheet.code, "042 917");
        p.expect(&[]);
        p.back_arrow();
        assert!(p.sheet.is_open() && p.sheet.view == SheetView::Main);
        p.expect(&[Command::ClearTvPair]);
    }

    #[test]
    fn nearby_row_and_direct_request_use_the_same_code_flow() {
        let mut p = Phone::new();
        let m = mesh_in(Locale::En);
        p.state.mesh.paired = true;
        p.state.mesh.ring_holder = true;
        p.open();
        p.expect(&[Command::MeshCreateInvite {
            scope: MeshScope::Owner,
        }]);
        p.state.mesh.nearby.push(MeshNearbyView {
            id: "pi".into(),
            name: "Kitchen".into(),
            ..Default::default()
        });
        p.settle();
        assert!(p.has(m.nearby_devices) && p.has("Kitchen"));
        p.tap(m.connect);
        assert_eq!(p.sheet.view, SheetView::Nearby);
        p.back_arrow();
        assert_eq!(p.sheet.view, SheetView::Main);
        p.expect(&[Command::MeshClearPairing]);
        p.sheet.close(&mut p.out);
        p.expect(&[Command::MeshCancelInvite]);
        p.settle();
        request_open_nearby(&p.ctx, "pi");
        p.settle();
        assert_eq!(p.sheet.view, SheetView::Nearby);
        assert!(p.has("Kitchen") && !p.has(m.qr_join_copy_link));
        p.step(vec![Event::Text("04291".into())]);
        p.expect(&[]);
        p.step(vec![Event::Text("7".into())]);
        p.settle();
        p.expect(&[Command::MeshPairNearby {
            nearby_id: "pi".into(),
            code: "042917".into(),
        }]);
        p.state.mesh.pairing = MeshPairing::FailedWrongCode;
        p.settle();
        assert!(p.sheet.nearby_error && p.sheet.nearby_code.is_empty());
        p.expect(&[Command::MeshClearPairing]);
        p.state.mesh.pairing = MeshPairing::Idle;
        p.step(vec![Event::Paste("123 456".into())]);
        assert!(!p.sheet.nearby_error);
        p.expect(&[Command::MeshPairNearby {
            nearby_id: "pi".into(),
            code: "123456".into(),
        }]);
        p.state.mesh.pairing = MeshPairing::Failed(MeshPairingError::NoLink);
        p.settle();
        p.tap(m.connect);
        p.expect(&[Command::MeshPairNearby {
            nearby_id: "pi".into(),
            code: "123456".into(),
        }]);
        p.state.mesh.pairing = MeshPairing::Done {
            node_id: "pi".into(),
        };
        p.settle();
        assert!(!p.sheet.is_open());
        p.expect(&[Command::MeshClearPairing]);
    }

    #[test]
    fn both_back_actions_abort_a_working_nearby_pair_once() {
        for system_back in [false, true] {
            let mut p = Phone::new();
            p.state.mesh.nearby.push(MeshNearbyView {
                id: "pi".into(),
                name: "Kitchen".into(),
                ..Default::default()
            });
            request_open_nearby(&p.ctx, "pi");
            p.settle();
            p.step(vec![Event::Paste("123 456".into())]);
            p.expect(&[Command::MeshPairNearby {
                nearby_id: "pi".into(),
                code: "123456".into(),
            }]);
            p.state.mesh.pairing = MeshPairing::Working;
            p.settle();
            if system_back {
                assert!(p.sheet.back(&p.state, &mut p.out));
            } else {
                p.back_arrow();
            }
            p.settle();
            p.expect(&[Command::MeshClearPairing]);
            assert!(p.sheet.is_open() && p.sheet.view == SheetView::Main);
            assert!(!p.sheet.pairing_active && p.sheet.nearby_code.is_empty());
            assert!(p.sheet.back(&p.state, &mut p.out));
            p.expect(&[]);
        }
    }

    #[test]
    fn unpaired_qr_requires_confirmation_and_waits_until_mesh_is_running() {
        let m = mesh_in(Locale::En);
        // When Mesh is already enabled & running, confirmation joins immediately.
        let mut p = Phone::new();
        p.pending(1);
        assert!(p.has(m.qr_join_title) && p.has(m.qr_join_body));
        assert!(p.has("Local network · 192.168.1.42") && !p.has(&invite_ticket()));
        p.expect(&[]);
        p.tap(m.qr_join_confirm);
        let retry = common_in(Locale::En).retry;
        for error in [MeshPairingError::DifferentNetwork, MeshPairingError::NoLink] {
            p.expect(&[Command::MeshJoin {
                ticket: invite_ticket(),
            }]);
            assert!(p.sheet.is_open() && p.sheet.join_pairing_active);
            p.state.mesh.pairing = MeshPairing::Working;
            p.settle();
            assert!(p.sheet.is_open() && p.has(m.qr_join_cancel));
            assert!(!p.has(m.qr_join_confirm) && !p.has(retry));
            p.expect(&[]);
            let message = error.text_in(Locale::En);
            p.state.mesh.pairing = MeshPairing::Failed(error);
            p.settle();
            assert!(p.sheet.is_open() && p.has(&message) && p.has(retry));
            p.expect(&[]);
            p.tap(retry);
        }
        p.expect(&[Command::MeshJoin {
            ticket: invite_ticket(),
        }]);
        p.state.mesh.pairing = MeshPairing::Done {
            node_id: "pc".into(),
        };
        p.settle();
        assert!(!p.sheet.is_open());
        p.expect(&[
            Command::ClearPendingMeshJoin { seq: 1 },
            Command::MeshClearPairing,
        ]);
        p.state.mesh.pairing = MeshPairing::Idle;
        p.pending(2);
        p.tap(m.qr_join_cancel);
        p.expect(&[Command::ClearPendingMeshJoin { seq: 2 }]);
        assert!(!p.sheet.is_open());

        // When Mesh is disabled/not running, enable first and dispatch MeshJoin
        // only after state.mesh.running becomes true.
        let mut p = Phone::new();
        p.state.mesh.enabled = false;
        p.state.mesh.running = false;
        p.pending(1);
        p.tap(m.qr_join_confirm);
        p.expect(&[Command::MeshSetEnabled(true)]);
        assert!(p.sheet.is_open());
        p.state.mesh.enabled = true;
        p.settle();
        p.expect(&[]);
        assert!(p.sheet.is_open());
        p.state.mesh.running = true;
        p.settle();
        p.expect(&[Command::MeshJoin {
            ticket: invite_ticket(),
        }]);
        assert!(p.sheet.is_open());
        p.tap(m.qr_join_cancel);
        p.expect(&[
            Command::ClearPendingMeshJoin { seq: 1 },
            Command::MeshClearPairing,
        ]);
        assert!(!p.sheet.is_open());

        // Cancelling while waiting for Mesh startup must never emit MeshJoin later.
        let mut p = Phone::new();
        p.state.mesh.enabled = false;
        p.state.mesh.running = false;
        p.pending(1);
        p.tap(m.qr_join_confirm);
        p.expect(&[Command::MeshSetEnabled(true)]);
        p.tap(m.qr_join_cancel);
        p.expect(&[Command::ClearPendingMeshJoin { seq: 1 }]);
        assert!(!p.sheet.is_open());
        p.state.mesh.enabled = true;
        p.state.mesh.running = true;
        p.settle();
        p.expect(&[]);

        // Mesh startup error clears the queued join and surfaces the error.
        let mut p = Phone::new();
        p.state.mesh.enabled = false;
        p.state.mesh.running = false;
        p.pending(1);
        p.tap(m.qr_join_confirm);
        p.expect(&[Command::MeshSetEnabled(true)]);
        p.state.mesh.enabled = true;
        p.state.mesh.error = Some(MeshServiceError::Network("port busy".into()));
        p.settle();
        assert!(p.sheet.is_open() && p.has(retry) && p.has(m.qr_join_cancel));
        assert!(p.has("Could not open the network: port busy"));
        p.tap(retry);
        assert!(p.has(retry) && p.has(m.qr_join_cancel));
        p.state.mesh.error = None;
        p.state.mesh.running = true;
        p.settle();
        p.expect(&[]);
        p.tap(retry);
        p.expect(&[Command::MeshJoin {
            ticket: invite_ticket(),
        }]);
        assert!(p.sheet.is_open());
    }

    #[test]
    fn disabled_or_timed_out_startup_requires_a_fresh_confirmation() {
        let m = mesh_in(Locale::En);
        let retry = common_in(Locale::En).retry;
        let mut p = Phone::new();
        p.state.mesh.enabled = false;
        p.state.mesh.running = false;
        p.pending(5);
        p.tap(m.qr_join_confirm);
        p.expect(&[Command::MeshSetEnabled(true)]);
        p.state.mesh.enabled = true;
        p.settle();
        p.state.mesh.enabled = false;
        p.settle();
        assert!(p.has(m.mesh_off) && p.has(retry) && p.has(m.qr_join_cancel));
        p.tap(retry);
        p.expect(&[Command::MeshSetEnabled(true)]);
        p.state.mesh.enabled = true;
        p.time += JOIN_STARTUP_TIMEOUT_S;
        p.state.mesh.running = true;
        p.settle();
        assert!(p.has(m.mesh_no_answer) && p.has(retry) && p.has(m.qr_join_cancel));
        p.expect(&[]);
        p.tap(m.qr_join_cancel);
        p.expect(&[Command::ClearPendingMeshJoin { seq: 5 }]);
    }

    #[test]
    fn dismissal_wins_on_startup_and_never_targets_a_new_invitation() {
        let m = mesh_in(Locale::En);
        let mut p = Phone::new();
        p.state.mesh.running = false;
        p.pending(1);
        p.tap(m.qr_join_confirm);
        assert!(sheet::request_close_top_overlay(&p.ctx));
        p.state.mesh.running = true;
        p.settle();
        p.expect(&[Command::ClearPendingMeshJoin { seq: 1 }]);

        p.pending(2);
        assert!(sheet::request_close_top_overlay(&p.ctx));
        p.pending(3);
        assert!(p.sheet.is_open() && p.has(m.qr_join_confirm));
        p.expect(&[]);
    }

    #[test]
    fn releasing_join_on_a_replacement_invite_does_not_accept_it() {
        let m = mesh_in(Locale::En);
        let mut p = Phone::new();
        p.pending(1);
        let pos = p.text_rect(m.qr_join_confirm).unwrap().center();
        p.step(vec![Event::PointerMoved(pos), pointer(pos, true)]);
        p.state.pending_mesh_join.as_mut().unwrap().seq = 2;
        p.step(vec![pointer(pos, false)]);
        p.settle();
        assert!(p.sheet.is_open() && p.has(m.qr_join_confirm));
        p.expect(&[]);
        p.tap(m.qr_join_cancel);
        p.expect(&[Command::ClearPendingMeshJoin { seq: 2 }]);
    }

    #[test]
    fn replacing_or_withdrawing_a_queued_join_discards_its_confirmation() {
        let m = mesh_in(Locale::En);
        let mut p = Phone::new();
        p.state.mesh.running = false;
        p.pending(1);
        p.tap(m.qr_join_confirm);
        p.state.mesh.running = true;
        p.pending(2);
        assert!(p.has(m.qr_join_confirm));
        p.expect(&[]);
        p.state.mesh.running = false;
        p.tap(m.qr_join_confirm);
        p.state.pending_mesh_join = None;
        p.state.mesh.running = true;
        p.settle();
        assert!(!p.sheet.is_open());
        p.expect(&[]);

        // Back can arrive before the first frame showing a replacement link.
        p.pending(3);
        p.state.pending_mesh_join.as_mut().unwrap().seq = 4;
        assert!(p.sheet.back(&p.state, &mut p.out));
        p.expect(&[Command::ClearPendingMeshJoin { seq: 3 }]);
        p.settle();
        assert!(p.sheet.is_open() && p.has(m.qr_join_confirm));
        p.expect(&[]);
    }

    #[test]
    fn paired_qr_offers_atomic_network_switch_without_discarding_pending_join() {
        let mut p = Phone::new();
        let m = mesh_in(Locale::En);
        let c = common_in(Locale::En);
        p.state.mesh.paired = true;
        p.state.mesh.ring_holder = true;
        p.pending(1);
        assert!(p.has(m.qr_already_paired_title) && p.has(m.qr_already_paired_body));
        assert!(!p.has(m.qr_join_confirm) && !p.has("Local network · 192.168.1.42"));
        p.tap(c.close);
        p.expect(&[Command::ClearPendingMeshJoin { seq: 1 }]);
        p.pending(2);
        // First tap opens explicit confirmation showing atomic switch details.
        p.tap(m.leave_and_join);
        p.expect(&[]);
        assert!(
            p.sheet.is_open()
                && p.has(m.leave_and_join)
                && p.has(m.leave_and_join_body)
                && p.has("Local network · 192.168.1.42")
        );
        // Cancelling returns to the already-paired QR sheet.
        p.tap(c.cancel);
        p.expect(&[]);
        assert!(p.sheet.is_open() && p.has(m.qr_already_paired_title));
        // Confirming emits MeshLeaveAndJoin WITHOUT discarding pending_mesh_join.
        p.tap(m.leave_and_join);
        p.tap(m.qr_join_confirm);
        p.expect(&[Command::MeshLeaveAndJoin {
            ticket: invite_ticket(),
        }]);
        assert!(p.sheet.is_open());
        // Failure keeps the sheet open so the user can retry immediately.
        p.state.mesh.pairing = MeshPairing::Failed(MeshPairingError::DifferentNetwork);
        p.settle();
        assert!(p.sheet.is_open() && p.has(m.different_network) && p.has(c.retry));
        p.tap(c.retry);
        p.expect(&[Command::MeshLeaveAndJoin {
            ticket: invite_ticket(),
        }]);
        // Success closes the sheet and clears pending_mesh_join + pairing state.
        p.state.mesh.pairing = MeshPairing::Done {
            node_id: "new-ring".into(),
        };
        p.settle();
        assert!(!p.sheet.is_open());
        p.expect(&[
            Command::ClearPendingMeshJoin { seq: 2 },
            Command::MeshClearPairing,
        ]);

        p.state.mesh.pairing = MeshPairing::Idle;
        p.pending(3);
        p.tap(m.qr_open_add_device);
        p.settle();
        assert!(p.sheet.is_open() && p.has(m.qr_join_copy_link));
        p.expect(&[
            Command::ClearPendingMeshJoin { seq: 3 },
            Command::MeshCreateInvite {
                scope: MeshScope::Owner,
            },
        ]);
    }

    #[test]
    fn paired_holder_with_members_offers_merge_and_switch_only() {
        let m = mesh_in(Locale::En);
        let mut p = Phone::new();
        p.state.mesh.paired = true;
        p.state.mesh.ring_holder = true;
        p.state.mesh.solo_empty = false;
        p.state.mesh.nodes.push(MeshNodeView { version: Some("0.2.5".into()), ..Default::default() });
        p.pending(1);
        assert!(p.has(m.merge_networks) && p.has(m.switch_device_only) && p.has(m.merge_old_version_warning));
        p.tap(m.merge_networks);
        p.expect(&[Command::MeshMergeInto { ticket: invite_ticket() }]);

        let mut p = Phone::new();
        p.state.mesh.paired = true;
        p.state.mesh.ring_holder = true;
        p.state.mesh.solo_empty = false;
        p.state.mesh.nodes.push(MeshNodeView::default());
        p.pending(2);
        p.tap(m.switch_device_only);
        p.tap(m.qr_join_confirm);
        p.expect(&[Command::MeshLeaveAndJoin { ticket: invite_ticket() }]);
    }

    #[test]
    fn reverse_qr_admits_device_with_scope_and_handles_guest_or_awaiting_key() {
        let mut p = Phone::new();
        let m = mesh_in(Locale::En);
        let c = common_in(Locale::En);
        p.state.mesh.paired = true;
        p.state.mesh.ring_holder = true;
        p.pending_admit(1, Some("MacBook"));
        assert!(p.has(&fmt_admit_device_title_in(Locale::En, "MacBook")));
        assert!(p.has(m.admit_device_body) && !p.has(m.qr_already_paired_title));
        p.tap(m.admit_as_owner);
        p.expect(&[Command::MeshAdmitJoinTicket {
            ticket: join_ticket(),
            scope: MeshScope::Owner,
        }]);
        assert!(p.sheet.is_open());
        p.state.mesh.pairing = MeshPairing::Failed(MeshPairingError::NoLink);
        p.settle();
        assert!(p.sheet.is_open() && p.has(m.no_link));
        p.tap(m.admit_as_guest);
        p.expect(&[Command::MeshAdmitJoinTicket {
            ticket: join_ticket(),
            scope: MeshScope::Guest,
        }]);
        p.state.mesh.pairing = MeshPairing::Done {
            node_id: "mac".into(),
        };
        p.settle();
        assert!(!p.sheet.is_open());
        p.expect(&[
            Command::ClearPendingMeshJoin { seq: 1 },
            Command::MeshClearPairing,
        ]);

        // Guest cannot admit devices.
        p.state.mesh.pairing = MeshPairing::Idle;
        p.state.mesh.ring_holder = false;
        p.state.mesh.my_scope = MeshScope::Guest;
        p.pending_admit(2, Some("MacBook"));
        assert!(p.has(m.guest_cannot_add) && !p.has(m.admit_as_owner));
        p.tap(c.close);
        p.expect(&[Command::ClearPendingMeshJoin { seq: 2 }]);

        // Owner awaiting ring.key sees Request key action instead of dead-end.
        p.state.mesh.my_scope = MeshScope::Owner;
        p.state.mesh.awaiting_ring_key = true;
        p.state.mesh.online_holders = vec!["Studio PC".into()];
        p.pending_admit(3, Some("MacBook"));
        assert!(p.has(&fmt_awaiting_ring_key_from_in(Locale::En, "Studio PC")));
        p.tap(m.sync_ring_key_btn);
        p.expect(&[Command::MeshSyncRingKey]);
        p.tap(c.close);
        p.expect(&[Command::ClearPendingMeshJoin { seq: 3 }]);
    }

    #[test]
    fn unpaired_join_me_qr_copies_links_validates_paste_and_swaps_to_create_network() {
        let mut p = Phone::new();
        let m = mesh_in(Locale::En);
        p.state.mesh.join_qr_url = Some(pair_url(&join_ticket()));
        p.state.mesh.join_deep_link = Some(pair_deep_link(&join_ticket()));
        p.state.mesh.join_ticket = Some(join_ticket());
        p.open();
        assert!(p.has(m.join_me_qr_hint));
        p.tap(m.qr_join_copy_link);
        assert_eq!(p.copy.take(), Some(pair_url(&join_ticket())));
        assert!(!p.has(m.copy_offline_link) && !p.has(m.copy_ticket));

        // Invalid pasted text shows inline not_a_ticket error.
        p.tap(m.qr_join_have_invite);
        p.step(vec![Event::Paste("not-a-valid-ticket".into())]);
        p.settle();
        assert!(p.has(m.not_a_ticket));

        // Expanding Create new network swaps out Join-Me QR so two QRs never stack.
        p.tap(m.qr_create_new_network);
        p.settle();
        assert!(!p.has(m.join_me_qr_hint));
        p.expect(&[Command::MeshCreateInvite {
            scope: MeshScope::Owner,
        }]);
    }

    #[test]
    fn paired_owner_paste_admits_join_ticket_and_switches_on_invite() {
        let mut p = Phone::new();
        let m = mesh_in(Locale::En);
        p.state.mesh.paired = true;
        p.state.mesh.ring_holder = true;
        p.open();
        p.expect(&[Command::MeshCreateInvite {
            scope: MeshScope::Owner,
        }]);
        p.invite(MeshScope::Owner);
        p.settle();
        p.tap(m.connect_by_code_or_link);
        p.settle();
        p.sheet.ticket = join_ticket();
        p.settle();
        p.tap(m.admit_as_owner);
        p.expect(&[Command::MeshAdmitJoinTicket {
            ticket: join_ticket(),
            scope: MeshScope::Owner,
        }]);

        p.sheet.ticket = invite_ticket();
        p.settle();
        assert!(p.has(m.leave_and_join_body));
        p.tap(m.leave_and_join);
        p.expect(&[
            Command::MeshCancelInvite,
            Command::MeshLeaveAndJoin {
                ticket: invite_ticket(),
            },
        ]);
    }

    #[test]
    fn back_unwinds_nested_views_and_confirmations_before_closing_sheet() {
        let mut p = Phone::new();
        let m = mesh_in(Locale::En);
        p.state.mesh.paired = true;
        p.state.mesh.ring_holder = true;
        p.state.mesh.nearby.push(MeshNearbyView {
            id: "pi".into(),
            name: "Kitchen".into(),
            ..Default::default()
        });
        p.open();
        p.expect(&[Command::MeshCreateInvite {
            scope: MeshScope::Owner,
        }]);

        // Main -> Nearby -> Back unwinds to Main; next Back closes the sheet.
        p.tap(m.connect);
        assert_eq!(p.sheet.view, SheetView::Nearby);
        assert!(p.sheet.back(&p.state, &mut p.out));
        assert!(p.sheet.is_open() && p.sheet.view == SheetView::Main);
        p.expect(&[Command::MeshClearPairing]);
        p.settle();

        // Main -> TV -> Back unwinds to Main; next Back closes the sheet.
        p.tap(m.tv_connect_by_code);
        p.expect(&[Command::MeshCancelInvite, Command::ClearTvPair]);
        assert_eq!(p.sheet.view, SheetView::Tv);
        assert!(p.sheet.back(&p.state, &mut p.out));
        assert!(p.sheet.is_open() && p.sheet.view == SheetView::Main);
        p.expect(&[Command::ClearTvPair]);
        assert!(p.sheet.back(&p.state, &mut p.out));
        assert!(!p.sheet.is_open());
        p.expect(&[Command::ClearTvPair]);
        p.settle();

        // Guest inline leave confirmation unwinds before closing.
        p.state.mesh.ring_holder = false;
        p.state.mesh.my_scope = MeshScope::Guest;
        p.open();
        p.tap(m.leave_network);
        assert!(p.sheet.confirm_leave);
        assert!(p.sheet.back(&p.state, &mut p.out));
        assert!(p.sheet.is_open() && !p.sheet.confirm_leave);
        p.expect(&[]);
        assert!(p.sheet.back(&p.state, &mut p.out));
        assert!(!p.sheet.is_open());

        // Already-paired QR leave confirmation unwinds before dismissing join sheet.
        p.pending(1);
        p.tap(m.leave_and_join);
        assert!(p.sheet.join_confirm_leave);
        assert!(p.sheet.back(&p.state, &mut p.out));
        assert!(p.sheet.is_open() && !p.sheet.join_confirm_leave);
        p.expect(&[]);
        assert!(p.sheet.back(&p.state, &mut p.out));
        assert!(!p.sheet.is_open());
        p.expect(&[Command::ClearPendingMeshJoin { seq: 1 }]);
    }

    #[test]
    fn qr_dismissal_clears_once_and_runtime_withdrawal_is_silent() {
        let mut p = Phone::new();
        p.pending(1);
        p.tap_at(pos2(40.0, 80.0));
        p.expect(&[Command::ClearPendingMeshJoin { seq: 1 }]);
        assert!(!p.sheet.is_open());
        p.pending(2);
        assert!(sheet::request_close_top_overlay(&p.ctx));
        p.settle();
        p.expect(&[Command::ClearPendingMeshJoin { seq: 2 }]);
        p.pending(3);
        let strip = p
            .ctx
            .read_response(Id::new(JOIN_SHEET).with("grab"))
            .unwrap()
            .rect;
        let start = strip.center();
        let end = pos2(start.x, 830.0);
        p.step(vec![Event::PointerMoved(start), pointer(start, true)]);
        p.step(vec![Event::PointerMoved(end)]);
        p.step(vec![pointer(end, false)]);
        p.expect(&[Command::ClearPendingMeshJoin { seq: 3 }]);
        p.pending(4);
        assert!(p.sheet.is_open());
        p.state.pending_mesh_join = None;
        p.settle();
        assert!(!p.sheet.is_open());
        p.expect(&[]);
    }

    #[test]
    fn failed_invite_shows_compact_error_and_retry_without_spinner_or_copy() {
        let mut p = Phone::new();
        let m = mesh_in(Locale::En);
        let retry = common_in(Locale::En).retry;
        p.state.mesh.paired = true;
        p.state.mesh.ring_holder = true;
        p.open();
        p.expect(&[Command::MeshCreateInvite {
            scope: MeshScope::Owner,
        }]);

        // Invite creation fails (no invite returned): compact error + Retry replaces
        // the 196 dp spinner box, scan hint, and disabled copy button.
        p.state.mesh.pairing = MeshPairing::Failed(MeshPairingError::NoLocalAddress);
        p.settle();
        assert!(p.has(m.no_local_address));
        assert_eq!(
            p.count_text(m.no_local_address),
            1,
            "error banner must not be duplicated by pairing_feedback"
        );
        assert!(p.has(retry));
        assert!(!p.has(m.qr_scan_hint));
        assert!(!p.has(m.qr_join_copy_link));
        assert!(
            !p.shapes.iter().any(|s| matches!(
                &s.shape,
                Shape::Rect(r) if (r.rect.size() - vec2(196.0, 196.0)).length() < 1.0
            )),
            "196 dp placeholder box must not render when invite generation fails"
        );

        // Waiting past RENEW_EVERY_S does not silently spam MeshCreateInvite while failed.
        p.time += RENEW_EVERY_S + 1.0;
        p.step(vec![]);
        p.expect(&[]);

        // Tapping Retry clears pairing error and requests a fresh invite.
        p.tap(retry);
        p.expect(&[
            Command::MeshClearPairing,
            Command::MeshCreateInvite {
                scope: MeshScope::Owner,
            },
        ]);

        // Once the runtime clears the failure and provides an invite, QR & Copy link return.
        p.state.mesh.pairing = MeshPairing::Idle;
        p.invite(MeshScope::Owner);
        p.settle();
        assert!(!p.has(retry));
        assert!(p.has(m.qr_scan_hint) && p.has(m.qr_join_copy_link));
    }

    #[test]
    fn tv_pair_fresh_install_offers_lan_api_opt_in_and_emits_enable_commands() {
        let mut p = Phone::new();
        let m = mesh_in(Locale::En);
        // Fresh mobile install: API configurable, disabled, loopback-only.
        p.state.api = ApiView {
            enabled: false,
            access: ApiAccess::Local,
            configurable: true,
            ..Default::default()
        };
        assert!(!lan_api_exposed(&p.state.api));
        p.open();
        p.tap(m.tv_connect_by_code);
        p.expect(&[Command::ClearTvPair]);
        assert_eq!(p.sheet.view, SheetView::Tv);
        p.step(vec![Event::Paste("482-917".into())]);
        assert_eq!(p.sheet.code, "482 917");

        // Submitting before LAN API opt-in is blocked; opt-in CTA is shown.
        assert!(p.has("Enable Local API on Wi‑Fi"));
        p.tap(m.connect_tv);
        p.expect(&[]);

        // Tapping the explicit opt-in enables Network access and turns API on.
        p.tap("Enable Local API on Wi‑Fi");
        p.expect(&[
            Command::SetApiAccess(ApiAccess::Network),
            Command::SetApiEnabled(true),
        ]);

        // Once runtime applies LAN API settings, opt-in banner clears and approval works.
        p.state.api.access = ApiAccess::Network;
        p.state.api.enabled = true;
        assert!(lan_api_exposed(&p.state.api));
        p.settle();
        assert!(!p.has("Enable Local API on Wi‑Fi"));
        p.tap(m.connect_tv);
        p.expect(&[Command::ApproveTvPair {
            code: "482917".into(),
            remote: false,
            target_host: None,
        }]);
    }

    #[test]
    fn incoming_qr_merge_shows_spinner_hides_buttons_and_surfaces_errors() {
        let m = mesh_in(Locale::En);
        let c = common_in(Locale::En);
        let mut p = Phone::new();
        p.state.mesh.paired = true;
        p.state.mesh.ring_holder = true;
        p.state.mesh.solo_empty = false;
        p.state.mesh.nodes.push(MeshNodeView::default());
        p.pending(1);
        assert!(p.has(m.merge_networks) && p.has(m.switch_device_only));

        p.tap(m.merge_networks);
        p.expect(&[Command::MeshMergeInto {
            ticket: invite_ticket(),
        }]);
        p.state.mesh.pairing = MeshPairing::Working;
        p.settle();
        // Working merge hides action buttons (leaving only Close) so it cannot double-submit.
        assert!(!p.has(m.merge_networks) && !p.has(m.switch_device_only) && p.has(c.close));

        // Failure surfaces the error banner and restores actions for retry.
        p.state.mesh.pairing = MeshPairing::Failed(MeshPairingError::DifferentNetwork);
        p.settle();
        assert!(p.has(m.different_network) && p.has(m.merge_networks) && p.has(m.switch_device_only));

        // Startup timeout while Mesh is off shows the timeout error instead of stalling.
        p.state.mesh.pairing = MeshPairing::Idle;
        p.state.mesh.enabled = false;
        p.state.mesh.running = false;
        p.pending(2);
        p.tap(m.merge_networks);
        p.expect(&[Command::MeshSetEnabled(true)]);
        assert!(!p.has(m.merge_networks) && !p.has(m.switch_device_only));
        p.time += JOIN_STARTUP_TIMEOUT_S;
        p.settle();
        assert!(p.has(m.mesh_no_answer) && p.has(m.merge_networks));
    }

    #[test]
    fn add_device_merge_sets_switching_network_and_suppresses_invite_renewal() {
        let m = mesh_in(Locale::En);
        let mut p = Phone::new();
        p.state.mesh.paired = true;
        p.state.mesh.ring_holder = true;
        p.state.mesh.solo_empty = false;
        p.state.mesh.nodes.push(MeshNodeView {
            version: Some("0.2.9-rc.1".into()),
            ..Default::default()
        });
        p.open();
        p.expect(&[Command::MeshCreateInvite {
            scope: MeshScope::Owner,
        }]);
        p.invite(MeshScope::Owner);
        p.settle();
        p.tap(m.connect_by_code_or_link);
        p.settle();
        p.sheet.ticket = invite_ticket();
        p.settle();
        assert!(p.has(m.merge_networks) && !p.has(m.merge_old_version_warning));

        p.tap(m.merge_networks);
        p.expect(&[
            Command::MeshCancelInvite,
            Command::MeshMergeInto {
                ticket: invite_ticket(),
            },
        ]);
        assert!(p.sheet.switching_network);

        // Renewal must stay suppressed while switching/merging networks.
        p.state.mesh.invite = None;
        p.time += RENEW_EVERY_S + 1.0;
        p.step(vec![]);
        p.expect(&[]);
    }

    #[test]
    fn peer_version_older_than_handles_prerelease_and_build_tags() {
        let min = (0, 2, 6);
        assert!(!peer_version_older_than("0.2.9-rc.1", min));
        assert!(!peer_version_older_than("0.2.6+git", min));
        assert!(!peer_version_older_than("v0.2.6+abc123", min));
        assert!(peer_version_older_than("0.2.5", min));
        assert!(peer_version_older_than("0.2.5-beta.1", min));
        assert!(!peer_version_older_than("1.0.0-alpha.1", min));
        assert!(peer_version_older_than("invalid", min));
    }
}
