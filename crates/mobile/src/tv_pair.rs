//! Mobile Add Device sheet and confirmation for incoming Mesh invitations.
//! Clipboard values travel through FrameOut so Android can use its native bridge.

use std::time::Duration;

use egui::{Align, Context, Id, Layout, Rect, Sense, Stroke, Ui, UiBuilder, pos2, vec2};
use nikgob_core::i18n::{Locale, common_in, mesh_in, mobile_in};
use nikgob_md3e::components::{
    BottomSheet, Button, Divider, FilterChip, IconButton, LoadingIndicator, Radii, Size, Style,
    TextField, anim, paint, qr,
};
use nikgob_md3e::screens::{
    phone,
    tv_pair_dialog::{
        format_six_digits, pair_entry, pair_entry_with_id, pair_feedback, pair_header,
        request_open_add_device, take_open_add_device_request, take_open_request,
    },
};
use nikgob_md3e::{Icon, Theme, TypeRole};
use nikgob_view::{
    Command, MeshNearbyView, MeshPairing, MeshScope, MeshServiceError, MeshView, PendingMeshJoin,
    TvPairStatus, ViewState,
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
    Code,
    Link,
}

#[derive(Default)]
enum JoinStartup {
    #[default]
    Idle,
    Waiting {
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
    confirm_leave: bool,
    requested_at: Option<f64>,
    has_invite: bool,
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
}

impl TvPairSheet {
    pub fn is_open(&self) -> bool {
        self.open || self.join_open
    }

    fn reset_join(&mut self) {
        self.join_open = false;
        self.join_confirm_leave = false;
        self.join_startup = JoinStartup::Idle;
    }

    pub fn close(&mut self, out: &mut Vec<Command>) {
        if self.join_open
            && let Some(seq) = self.seen_join_seq
        {
            out.push(Command::ClearPendingMeshJoin { seq });
        }
        self.reset_join();
        if self.open {
            self.open = false;
            self.confirm_leave = false;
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

    fn cancel_invite(&mut self, out: &mut Vec<Command>) {
        if self.requested_at.take().is_some() || self.has_invite {
            out.push(Command::MeshCancelInvite);
            self.has_invite = false;
        }
    }

    fn open_add(&mut self, mesh: &MeshView, out: &mut Vec<Command>) {
        if !self.open {
            // A still-pending deep link must not reopen a dismissed sheet.
            *self = Self {
                open: true,
                seen_tv_seq: self.seen_tv_seq,
                seen_join_seq: self.seen_join_seq,
                join_h: self.join_h,
                ..Self::default()
            };
            if matches!(
                mesh.pairing,
                MeshPairing::Done { .. } | MeshPairing::FailedWrongCode
            ) {
                // Ignore the previous session's result until the runtime clears it.
                self.last_pairing = mesh.pairing.clone();
                out.push(Command::MeshClearPairing);
            }
        }
        self.view = SheetView::Main;
        self.has_invite = mesh.invite.is_some();
        self.focus = false;
    }

    fn open_nearby(&mut self, device: &MeshNearbyView) {
        self.view = SheetView::Nearby;
        self.nearby = device.clone();
        self.nearby_code.clear();
        self.nearby_error = false;
        self.focus = true;
    }

    fn open_tv(&mut self, pending: Option<&str>, out: &mut Vec<Command>) {
        self.cancel_invite(out);
        self.view = SheetView::Tv;
        self.tv_used = true;
        self.focus = pending.is_none();
        if let Some(raw) = pending {
            self.code = format_six_digits(raw).1;
        } else {
            self.code.clear();
            out.push(Command::ClearTvPair);
        }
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

    fn follow_pairing(&mut self, mesh: &MeshView, out: &mut Vec<Command>) {
        if self.view == SheetView::Tv {
            // Ignore late QR results while editing the TV code and on return.
            self.last_pairing.clone_from(&mesh.pairing);
            return;
        }
        self.has_invite = mesh.invite.is_some();
        if self.last_pairing == mesh.pairing {
            return;
        }
        self.last_pairing = mesh.pairing.clone();
        match mesh.pairing {
            MeshPairing::Done { .. } => {
                self.pairing_active = true;
                self.close(out);
            }
            MeshPairing::FailedWrongCode if self.view == SheetView::Nearby => {
                self.nearby_code.clear();
                self.nearby_error = true;
                self.focus = true;
                self.pairing_active = false;
                out.push(Command::MeshClearPairing);
            }
            MeshPairing::Working | MeshPairing::WaitingCode { .. } | MeshPairing::Failed(_) => {
                self.pairing_active = true;
            }
            MeshPairing::Idle | MeshPairing::FailedWrongCode => self.pairing_active = false,
        }
    }

    fn scope(&self) -> MeshScope {
        if self.guest {
            MeshScope::Guest
        } else {
            MeshScope::Owner
        }
    }

    fn renew_invite(&mut self, ctx: &Context, mesh: &MeshView, out: &mut Vec<Command>) {
        if !mesh.enabled
            || !mesh.can_pair()
            || (!mesh.paired && !self.expanded)
            || mesh.pairing == MeshPairing::Working
        {
            return;
        }
        let now = anim::now(ctx);
        let scope = self.scope();
        let due = mesh.invite.as_ref().is_none_or(|inv| {
            inv.scope != scope
                || inv.ticket.is_empty()
                || inv.expires_ms.saturating_sub(wall_ms()) <= RENEW_BEFORE_MS
        });
        if self
            .requested_at
            .is_none_or(|at| due && now - at >= RENEW_EVERY_S)
        {
            self.requested_at = Some(now);
            out.push(Command::MeshCreateInvite { scope });
        }
        ctx.request_repaint_after(Duration::from_secs_f64(RENEW_EVERY_S));
    }

    fn follow_queued_join(&mut self, ctx: &Context, state: &ViewState, out: &mut Vec<Command>) {
        let JoinStartup::Waiting { since, saw_enabled } = &mut self.join_startup else {
            return;
        };
        let mesh = &state.mesh;
        if mesh.paired {
            self.join_startup = JoinStartup::Idle;
        } else if let Some(err) = &mesh.error {
            self.join_startup = JoinStartup::Failed(err.clone());
        } else if *saw_enabled && !mesh.enabled {
            self.join_startup = JoinStartup::Disabled;
        } else if anim::now(ctx) - *since >= JOIN_STARTUP_TIMEOUT_S {
            self.join_startup = JoinStartup::TimedOut;
        } else if mesh.enabled && mesh.running {
            if let Some(join) = &state.pending_mesh_join
                && self.seen_join_seq == Some(join.seq)
            {
                out.push(Command::MeshJoin {
                    ticket: join.ticket.clone(),
                });
                self.close(out);
            }
        } else {
            // Allow time for MeshSetEnabled to reach the runtime.
            *saw_enabled |= mesh.enabled;
            return;
        }
        ctx.request_repaint();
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

    fn main_view(
        &mut self,
        ui: &mut Ui,
        state: &ViewState,
        out: &mut Vec<Command>,
    ) -> Option<String> {
        let loc = state.prefs.resolved_locale();
        let m = mesh_in(loc);
        let mesh = &state.mesh;
        let working = mesh.pairing == MeshPairing::Working;
        let mut copy = None;
        heading(ui, m.add_device);
        if !mesh.enabled {
            banner(ui, Icon::Sync, m.mesh_off);
            ui.add_space(16.0);
            if action(ui, m.turn_on, Style::Filled) {
                out.push(Command::MeshSetEnabled(true));
            }
        } else if mesh.paired && !mesh.ring_holder {
            banner(ui, Icon::Info, m.only_holder_adds);
            ui.add_space(16.0);
            if self.confirm_leave {
                paragraph(ui, m.leave_network_body);
                ui.add_space(12.0);
                if action(ui, m.leave_network_confirm, Style::Filled) {
                    out.push(Command::MeshLeave);
                    self.close(out);
                }
                ui.add_space(8.0);
                if action(ui, common_in(loc).cancel, Style::Text) {
                    self.confirm_leave = false;
                }
            } else if action(ui, m.leave_network, Style::Outlined) {
                self.confirm_leave = true;
            }
        } else {
            if mesh.paired {
                copy = self.invite(ui, mesh, loc);
                ui.add_space(16.0);
                let enabled = mesh.can_pair() && !working;
                let chip = FilterChip::new(m.guest, self.guest)
                    .enabled(enabled)
                    .id_salt("phone-add-guest");
                if ui.vertical_centered(|ui| ui.add(chip)).inner.clicked() && enabled {
                    self.guest = !self.guest;
                    self.copied = None;
                    self.requested_at = None;
                }
                ui.add_space(8.0);
                if self.guest {
                    caption(
                        ui,
                        words(
                            loc,
                            "Только прослушивание, без ключа сети",
                            "Listening only, no network key",
                        ),
                    );
                }
            } else {
                self.guest = false;
                copy = self.unpaired(ui, mesh, loc, out);
            }
            pairing_feedback(ui, mesh, loc);
            if !mesh.nearby.is_empty() {
                ui.add_space(16.0);
                ui.label(
                    TypeRole::TitleMedium
                        .emphasized()
                        .rich_para(m.nearby_devices, Theme::get(ui.ctx()).scheme.on_surface),
                );
                ui.add_space(4.0);
                for device in &mesh.nearby {
                    if nearby_row(ui, device, m.connect, mesh.can_pair() && !working) {
                        self.open_nearby(device);
                    }
                }
            }
        }

        ui.add_space(8.0);
        ui.add(Divider::new());
        let tv = Button::new(m.tv_connect_by_code)
            .icon(Icon::Tv)
            .style(Style::Text)
            .enabled(!working)
            .min_width(ui.available_width())
            .id_salt("phone-add-tv");
        if ui.add(tv).clicked() && !working {
            self.open_tv(None, out);
        }
        copy
    }

    fn copied(&self, ctx: &Context, target: CopyTarget) -> bool {
        if let Some((kind, at)) = self.copied
            && kind == target
        {
            let left = 2.5 - (anim::now(ctx) - at);
            if left > 0.0 {
                ctx.request_repaint_after(Duration::from_secs_f64(left));
                return true;
            }
        }
        false
    }

    fn invite(&mut self, ui: &mut Ui, mesh: &MeshView, loc: Locale) -> Option<String> {
        let m = mesh_in(loc);
        let s = Theme::get(ui.ctx()).scheme;
        let invite = mesh.invite.as_ref().filter(|inv| {
            inv.scope == self.scope() && inv.expires_ms > wall_ms() && !inv.ticket.is_empty()
        });
        let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 196.0), Sense::hover());
        let rect = Rect::from_center_size(row.center(), vec2(196.0, 196.0));
        if let Some(inv) = invite {
            let badge = self.guest.then_some(words(loc, "Гостевой QR", "Guest QR"));
            qr::paint_qr(
                ui,
                rect,
                &qr::pair_url(&inv.ticket),
                Id::new("phone-add-qr"),
                badge,
            );
        } else {
            paint::container(
                ui.painter(),
                rect,
                Radii::all(20.0),
                s.surface_container_high,
                Stroke::NONE,
            );
            spinner(ui, rect);
        }
        ui.add_space(10.0);
        caption(ui, m.qr_scan_hint);
        ui.add_space(12.0);
        let (label, icon) = if invite.is_some() && self.copied(ui.ctx(), CopyTarget::Link) {
            (words(loc, "Скопировано", "Copied"), Icon::Check)
        } else {
            (m.qr_join_copy_link, Icon::ContentCopy)
        };
        let button = primary(ui, label)
            .icon(icon)
            .enabled(invite.is_some())
            .id_salt("phone-add-copy-invite");
        if ui.add(button).clicked()
            && let Some(inv) = invite
        {
            self.copied = Some((CopyTarget::Link, anim::now(ui.ctx())));
            return Some(qr::pair_url(&inv.ticket));
        }
        None
    }

    fn unpaired(
        &mut self,
        ui: &mut Ui,
        mesh: &MeshView,
        loc: Locale,
        out: &mut Vec<Command>,
    ) -> Option<String> {
        let m = mesh_in(loc);
        let mob = mobile_in(loc);
        let mut copy = None;
        if let Some(raw) = &mesh.code {
            let (digits, display) = format_six_digits(raw);
            let copied = self.copied(ui.ctx(), CopyTarget::Code);
            if code_plate(ui, loc, &display, copied) {
                self.copied = Some((CopyTarget::Code, anim::now(ui.ctx())));
                copy = Some(digits);
            }
            ui.add_space(8.0);
            caption(
                ui,
                words(
                    loc,
                    "Введите на другом устройстве в разделе «Рядом»",
                    "Enter on another device under Nearby",
                ),
            );
            ui.add_space(16.0);
        }
        let working = mesh.pairing == MeshPairing::Working;
        let field = TextField::new(&mut self.ticket, m.qr_join_have_invite)
            .placeholder(m.qr_paste_placeholder)
            .filled()
            .leading_icon(Icon::Link)
            .enabled(!working)
            .id_salt("phone-add-ticket")
            .show(ui);
        ui.add_space(12.0);
        let ticket = qr::extract_ticket(&self.ticket);
        let join = primary(ui, mob.connect)
            .enabled(ticket.is_some() && !working)
            .id_salt("phone-add-join");
        if (ui.add(join).clicked() || field.submitted)
            && !working
            && let Some(ticket) = ticket
        {
            out.push(Command::MeshJoin { ticket });
            self.ticket.clear();
            self.pairing_active = true;
        }

        ui.add_space(8.0);
        let label = words(
            loc,
            "Показать QR для создания новой сети",
            "Show QR to create a new network",
        );
        if disclosure(ui, label, self.expanded) {
            self.expanded = !self.expanded;
            self.copied = None;
            if !self.expanded {
                self.cancel_invite(out);
            }
        }
        if self.expanded {
            ui.add_space(8.0);
            copy = self.invite(ui, mesh, loc).or(copy);
            ui.add_space(8.0);
            caption(
                ui,
                words(
                    loc,
                    "Сеть создастся, когда подключится второе устройство",
                    "The network is created once a second device joins",
                ),
            );
        }
        copy
    }

    fn nearby_view(&mut self, ui: &mut Ui, state: &ViewState, out: &mut Vec<Command>) {
        let loc = state.prefs.resolved_locale();
        let m = mesh_in(loc);
        let mesh = &state.mesh;
        let mesh_working = mesh.pairing == MeshPairing::Working;
        let device = &self.nearby;
        if back_row(ui, loc, &device.name, true) {
            self.back(state, out);
            return;
        }
        let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 48.0), Sense::hover());
        phone::device_avatar(ui, row.center(), 48.0, &device.id, device.kind, true, false);
        ui.add_space(12.0);
        caption(
            ui,
            words(
                loc,
                "Введите код с этого устройства",
                "Enter the code shown on that device",
            ),
        );
        ui.add_space(16.0);
        let before = self.nearby_code.clone();
        let focus = ui.is_enabled() && std::mem::take(&mut self.focus);
        let (ready, enter) = pair_entry_with_id(
            ui,
            Id::new("phone-nearby-pair-code"),
            &mut self.nearby_code,
            m.this_device_code,
            focus,
            mesh_working,
            self.nearby_error,
        );
        let edited = before != self.nearby_code;
        if edited {
            self.nearby_error = false;
        }
        pairing_feedback(ui, mesh, loc);
        if !mesh_working {
            ui.add_space(16.0);
            let clicked = ui
                .add(
                    primary(ui, m.connect)
                        .enabled(ready)
                        .id_salt("phone-nearby-submit"),
                )
                .clicked();
            if ready && (edited || enter || clicked) {
                let (digits, _) = format_six_digits(&self.nearby_code);
                out.push(Command::MeshPairNearby {
                    nearby_id: device.id.clone(),
                    code: digits,
                });
                self.pairing_active = true;
            }
        }
    }

    fn tv_view(&mut self, ui: &mut Ui, state: &ViewState, out: &mut Vec<Command>) {
        let loc = state.prefs.resolved_locale();
        let m = mesh_in(loc);
        let mob = mobile_in(loc);
        let c = common_in(loc);
        let status = &state.tv_pair.status;
        let working = matches!(status, TvPairStatus::Working);
        let done = matches!(status, TvPairStatus::Done { .. });
        if back_row(ui, loc, "", !working) {
            self.view = SheetView::Main;
            out.push(Command::ClearTvPair);
            return;
        }
        pair_header(ui, m, done);
        let mut ready = false;
        let mut submit = false;
        if !done {
            let focus = ui.is_enabled() && std::mem::take(&mut self.focus);
            (ready, submit) = pair_entry(
                ui,
                &mut self.code,
                m.tv_pair_code_label,
                focus,
                working,
                matches!(status, TvPairStatus::Error(_)),
            );
            ui.add_space(12.0);
            server_badge(ui, mob.this_phone, &state.mesh.this.name);
        }
        pair_feedback(ui, m, status);
        if !working {
            ui.add_space(16.0);
            let label = if done { m.tv_pair_done } else { m.connect_tv };
            let clicked = ui
                .add(
                    primary(ui, label)
                        .enabled(ready || done)
                        .id_salt("phone-tv-submit"),
                )
                .clicked();
            if done && clicked {
                self.close(out);
            } else if ready && (submit || clicked) {
                let (code, _) = format_six_digits(&self.code);
                out.push(Command::ApproveTvPair {
                    code,
                    remote: false,
                    target_host: None,
                });
            }
        }
        ui.add_space(8.0);
        if action(
            ui,
            if done { m.tv_pair_other_code } else { c.cancel },
            Style::Text,
        ) {
            if done {
                self.open_tv(None, out);
            } else {
                self.close(out);
            }
        }
    }

    fn confirm_join(
        &mut self,
        ui: &mut Ui,
        state: &ViewState,
        join: &PendingMeshJoin,
        out: &mut Vec<Command>,
    ) {
        let loc = state.prefs.resolved_locale();
        let m = mesh_in(loc);
        let c = common_in(loc);
        if state.mesh.paired {
            if self.join_confirm_leave {
                heading(ui, m.leave_network_title);
                paragraph(ui, m.leave_network_body);
                ui.add_space(20.0);
                if action(ui, m.leave_network_confirm, Style::Filled) {
                    out.push(Command::MeshLeave);
                    self.close(out);
                }
                ui.add_space(8.0);
                if action(ui, c.cancel, Style::Text) {
                    self.join_confirm_leave = false;
                }
            } else {
                heading(ui, m.qr_already_paired_title);
                paragraph(ui, m.qr_already_paired_body);
                ui.add_space(20.0);
                if action(ui, m.qr_open_add_device, Style::Filled) {
                    self.close(out);
                    request_open_add_device(ui.ctx());
                    ui.ctx().request_repaint();
                }
                ui.add_space(8.0);
                if action(ui, m.leave_current_network, Style::Outlined) {
                    self.join_confirm_leave = true;
                }
                ui.add_space(8.0);
                if action(ui, c.close, Style::Text) {
                    self.close(out);
                }
            }
        } else {
            self.join_confirm_leave = false;
            heading(ui, m.qr_join_title);
            if let Some(host) = join
                .host_hint
                .as_deref()
                .map(str::trim)
                .filter(|h| !h.is_empty())
            {
                pill(ui, &format!("{} · {host}", m.lan_network_label), None);
                ui.add_space(12.0);
            }
            paragraph(ui, m.qr_join_body);
            if matches!(self.join_startup, JoinStartup::Waiting { .. }) {
                ui.add_space(16.0);
                let (row, _) =
                    ui.allocate_exact_size(vec2(ui.available_width(), 48.0), Sense::hover());
                spinner(ui, row);
                ui.ctx().request_repaint_after(Duration::from_millis(100));
            } else {
                let error = match &self.join_startup {
                    JoinStartup::Failed(err) => Some(err.text_in(loc)),
                    JoinStartup::Disabled => Some(m.mesh_off.to_owned()),
                    JoinStartup::TimedOut => Some(m.mesh_no_answer.to_owned()),
                    _ => state.mesh.error.as_ref().map(|err| err.text_in(loc)),
                };
                let label = if let Some(error) = error {
                    ui.add_space(12.0);
                    banner(ui, Icon::Error, &error);
                    c.retry
                } else {
                    m.qr_join_confirm
                };
                ui.add_space(20.0);
                if action(ui, label, Style::Filled) {
                    if !state.mesh.enabled {
                        out.push(Command::MeshSetEnabled(true));
                    }
                    self.join_startup = JoinStartup::Waiting {
                        since: anim::now(ui.ctx()),
                        saw_enabled: state.mesh.enabled,
                    };
                    ui.ctx().request_repaint();
                }
            }
            ui.add_space(8.0);
            if action(ui, m.qr_join_cancel, Style::Text) {
                self.close(out);
            }
        }
    }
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

fn words(loc: Locale, ru: &'static str, en: &'static str) -> &'static str {
    match loc {
        Locale::Ru => ru,
        Locale::En => en,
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
        3,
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
        let size = if style == Style::Outlined {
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

fn server_badge(ui: &mut Ui, phone: &str, name: &str) {
    let name = name.trim();
    let label = if name.is_empty() {
        phone.to_owned()
    } else {
        format!("{phone} · {name}")
    };
    pill(ui, &label, Some(Icon::Smartphone));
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

fn nearby_row(ui: &mut Ui, device: &MeshNearbyView, connect: &str, enabled: bool) -> bool {
    let s = Theme::get(ui.ctx()).scheme;
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 52.0), Sense::hover());
    let mut right = ui.new_child(
        UiBuilder::new()
            .max_rect(row)
            .layout(Layout::right_to_left(Align::Center)),
    );
    let button = right.add(
        Button::new(connect)
            .style(Style::Tonal)
            .enabled(enabled)
            .id_salt(("phone-add-nearby", &device.id)),
    );
    phone::device_avatar(
        ui,
        row.left_center() + vec2(16.0, 0.0),
        32.0,
        &device.id,
        device.kind,
        true,
        false,
    );
    let x = row.left() + 44.0;
    let g = text::line(
        ui,
        &device.name,
        TypeRole::BodyLarge.style(),
        s.on_surface,
        button.rect.left() - x - 8.0,
    );
    ui.painter()
        .galley(pos2(x, row.center().y - g.size().y * 0.5), g, s.on_surface);
    button.clicked() && enabled
}

fn code_plate(ui: &mut Ui, loc: Locale, display: &str, copied: bool) -> bool {
    let s = Theme::get(ui.ctx()).scheme;
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(vec2(width, 88.0), Sense::click());
    let label = if copied {
        words(loc, "Скопировано", "Copied")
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
mod tests {
    use super::*;
    use egui::{Event, Key, Modifiers, PointerButton, Pos2, Shape};
    use nikgob_md3e::components::sheet;
    use nikgob_view::{LangPref, MeshInvite, MeshPairingError};

    const TICKET: &str = "nkm1abcdefg234567hijklmnopqrstuvwxyz234567";
    const EXPAND: &str = "Show QR to create a new network";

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
                ticket: TICKET.into(),
                scope,
                expires_ms: i64::MAX,
            });
        }

        fn pending(&mut self, seq: u64) {
            self.state.pending_mesh_join = Some(PendingMeshJoin {
                ticket: TICKET.into(),
                host_hint: Some("192.168.1.42".into()),
                seq,
            });
            self.settle();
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
        assert!(!p.has(TICKET));
        assert!(p.shapes.iter().any(|s| matches!(&s.shape, Shape::Rect(r)
            if r.rect.size() == vec2(196.0, 196.0) && r.rect.center().x == 180.0)));
        p.tap(m.qr_join_copy_link);
        assert_eq!(
            p.copy.take(),
            Some(format!("https://music.nikgob.com/pair#{TICKET}"))
        );
        assert!(p.has("Copied"));
        p.tap(m.guest);
        p.expect(&[Command::MeshCreateInvite {
            scope: MeshScope::Guest,
        }]);
        assert!(p.has("Listening only, no network key"));
        assert!(!p.has("Copied") && !p.has("Guest QR"));
        p.tap(m.qr_join_copy_link);
        assert!(p.copy.is_none());
        p.invite(MeshScope::Guest);
        p.settle();
        assert!(p.has("Guest QR"));
        p.tap(m.qr_join_copy_link);
        assert_eq!(p.copy.take(), Some(qr::pair_url(TICKET)));
        p.time += 2.5;
        p.step(vec![]);
        assert!(p.has(m.qr_join_copy_link) && !p.has("Copied"));
        p.sheet.close(&mut p.out);
        p.sheet.close(&mut p.out);
        p.expect(&[Command::MeshCancelInvite]);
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
        assert!(!p.has("Guest QR"));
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
        assert!(!p.has("Guest QR"));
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
        p.state.mesh.code = Some("042917".into());
        p.open();
        assert!(p.has(m.this_device_code) && p.has(EXPAND) && !p.has(m.qr_join_copy_link));
        p.tap("042 917");
        assert_eq!(p.copy.take().as_deref(), Some("042917"));
        assert!(p.has("Copied"));
        p.expect(&[]);
        p.tap(EXPAND);
        p.expect(&[Command::MeshCreateInvite {
            scope: MeshScope::Owner,
        }]);
        p.invite(MeshScope::Owner);
        p.settle();
        assert!(p.has("042 917") && p.has("The network is created once a second device joins"));
        assert!(!p.has(m.guest));
        p.tap(m.qr_join_copy_link);
        assert_eq!(p.copy.take(), Some(qr::pair_url(TICKET)));
        p.tap(EXPAND);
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
        p.step(vec![Event::Paste(qr::pair_url(TICKET))]);
        assert_eq!(p.sheet.ticket, qr::pair_url(TICKET));
        p.tap(connect);
        p.expect(&[Command::MeshJoin {
            ticket: TICKET.into(),
        }]);
        p.state.mesh.pairing = MeshPairing::Working;
        p.settle();
        p.tap(connect);
        p.expect(&[]);
        p.state.mesh.pairing = MeshPairing::Failed(MeshPairingError::NoLink);
        p.settle();
        assert!(p.has(m.no_link));
        p.tap(m.qr_join_have_invite);
        p.step(vec![Event::Paste(TICKET.into())]);
        p.step(vec![key(Key::Enter)]);
        p.expect(&[Command::MeshJoin {
            ticket: TICKET.into(),
        }]);
        p.state.mesh.pairing = MeshPairing::Done {
            node_id: "pc".into(),
        };
        p.settle();
        assert!(!p.sheet.is_open());
        p.expect(&[Command::MeshClearPairing]);
    }

    #[test]
    fn disabled_and_guest_actions_do_not_offer_an_invite() {
        let mut p = Phone::new();
        let m = mesh_in(Locale::Ru);
        p.state.prefs.language = LangPref::Ru;
        p.state.mesh.enabled = false;
        p.open();
        assert!(p.has(m.mesh_off));
        p.tap(m.turn_on);
        p.expect(&[Command::MeshSetEnabled(true)]);
        p.state.mesh.enabled = true;
        p.state.mesh.paired = true;
        p.settle();
        assert!(p.has(m.only_holder_adds) && !p.has(m.qr_join_copy_link));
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
        assert!(p.has("Local network · 192.168.1.42") && !p.has(TICKET));
        p.expect(&[]);
        p.tap(m.qr_join_confirm);
        p.expect(&[
            Command::MeshJoin {
                ticket: TICKET.into(),
            },
            Command::ClearPendingMeshJoin { seq: 1 },
        ]);
        assert!(!p.sheet.is_open());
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
        p.expect(&[
            Command::MeshJoin {
                ticket: TICKET.into(),
            },
            Command::ClearPendingMeshJoin { seq: 1 },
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
        let retry = common_in(Locale::En).retry;
        assert!(p.sheet.is_open() && p.has(retry) && p.has(m.qr_join_cancel));
        assert!(p.has("Could not open the network: port busy"));
        p.tap(retry);
        assert!(p.has(retry) && p.has(m.qr_join_cancel));
        p.state.mesh.error = None;
        p.state.mesh.running = true;
        p.settle();
        p.expect(&[]);
        p.tap(retry);
        p.expect(&[
            Command::MeshJoin {
                ticket: TICKET.into(),
            },
            Command::ClearPendingMeshJoin { seq: 1 },
        ]);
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
    fn paired_qr_requires_leave_confirmation_and_never_joins() {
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
        // First tap opens explicit confirmation without leaving immediately.
        p.tap(m.leave_current_network);
        p.expect(&[]);
        assert!(p.sheet.is_open() && p.has(m.leave_network_title) && p.has(m.leave_network_body));
        // Cancelling returns to the already-paired QR sheet.
        p.tap(c.cancel);
        p.expect(&[]);
        assert!(p.sheet.is_open() && p.has(m.qr_already_paired_title));
        // Confirming leaves the network and clears the pending join.
        p.tap(m.leave_current_network);
        p.tap(m.leave_network_confirm);
        p.expect(&[Command::MeshLeave, Command::ClearPendingMeshJoin { seq: 2 }]);
        assert!(!p.sheet.is_open());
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
        p.tap(m.leave_current_network);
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
}
