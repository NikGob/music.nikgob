//! Device invitations, pasted links and pairing with nearby devices.

use egui::{Align, Context, Id, Layout, Rect, Sense, Stroke, Ui, UiBuilder, pos2, vec2};
use nikgob_core::i18n::{Locale, common_in, mesh_in, mobile_in, settings_tabs_in};
use nikgob_core::mesh_ticket::{extract_ticket, is_join_ticket};
use nikgob_md3e::components::{
    Button, Divider, FilterChip, Radii, Size, Style, TextField, anim, paint, qr,
};
use nikgob_md3e::screens::{
    phone,
    tv_pair_dialog::{format_six_digits, pair_entry_with_id},
};
use nikgob_md3e::{Icon, Theme, TypeRole};
use nikgob_view::{Command, MeshNearbyView, MeshPairing, MeshScope, MeshView, ViewState};
use std::time::Duration;

use super::{
    CopyTarget, JoinMePlateOpts, RENEW_BEFORE_MS, RENEW_EVERY_S, SheetView, TvPairSheet, action,
    awaiting_key_block, back_row, banner, caption, disclosure, heading, join_me_plate,
    pairing_feedback, paragraph, primary, scan, spinner, wall_ms,
};
use crate::text;

impl TvPairSheet {
    pub(super) fn cancel_invite(&mut self, out: &mut Vec<Command>) {
        if self.requested_at.take().is_some() || self.has_invite {
            out.push(Command::MeshCancelInvite);
            self.has_invite = false;
        }
    }

    pub(super) fn open_add(&mut self, mesh: &MeshView, out: &mut Vec<Command>) {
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

    pub(super) fn open_nearby(&mut self, device: &MeshNearbyView) {
        self.view = SheetView::Nearby;
        self.nearby = device.clone();
        self.nearby_code.clear();
        self.nearby_error = false;
        self.focus = true;
    }

    pub(super) fn follow_pairing(&mut self, mesh: &MeshView, out: &mut Vec<Command>) {
        if self.view == SheetView::Tv {
            // Ignore late QR results while editing the TV code and on return.
            self.last_pairing.clone_from(&mesh.pairing);
            return;
        }
        self.has_invite = !self.switching_network && mesh.invite.is_some();
        if self.last_pairing == mesh.pairing {
            return;
        }
        self.last_pairing = mesh.pairing.clone();
        if !matches!(mesh.pairing, MeshPairing::Working) {
            self.switching_network = false;
        }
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

    pub(super) fn renew_invite(&mut self, ctx: &Context, mesh: &MeshView, out: &mut Vec<Command>) {
        // A cancelled invite must stay cancelled while the switch reaches the runtime.
        if self.switching_network
            || !mesh.enabled
            || !mesh.can_pair()
            || (!mesh.paired && !self.expanded)
            || mesh.pairing == MeshPairing::Working
            || matches!(mesh.pairing, MeshPairing::Failed(_))
            || mesh.error.is_some()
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

    pub(super) fn main_view(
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
            if scan::available(ui.ctx()) {
                ui.add_space(8.0);
                scan::button(ui, loc, true, "phone-off-scan-qr");
            }
        } else if mesh.is_guest() {
            banner(ui, Icon::Info, m.guest_cannot_add);
            ui.add_space(16.0);
            self.leave_confirm_block(ui, loc, out);
        } else if mesh.awaiting_ring_key || (mesh.paired && !mesh.ring_holder) {
            awaiting_key_block(ui, mesh, loc, out, "phone-sync-ring-key");
            ui.add_space(12.0);
            self.leave_confirm_block(ui, loc, out);
        } else {
            let invite_err_shown;
            if mesh.paired {
                let (copied, err_shown) = self.invite(ui, mesh, loc, out);
                copy = copied;
                invite_err_shown = err_shown;
                ui.add_space(16.0);
                let enabled = mesh.can_pair() && !working;
                let chip = FilterChip::new(m.guest, self.guest)
                    .enabled(enabled)
                    .id_salt("phone-add-guest");
                if ui.vertical_centered(|ui| ui.add(chip)).inner.clicked() && enabled {
                    self.guest = !self.guest;
                    self.copied = None;
                    if matches!(mesh.pairing, MeshPairing::Failed(_)) {
                        self.requested_at = Some(anim::now(ui.ctx()));
                        out.push(Command::MeshClearPairing);
                        out.push(Command::MeshCreateInvite {
                            scope: self.scope(),
                        });
                    } else {
                        self.requested_at = None;
                    }
                }
                ui.add_space(8.0);
                if self.guest {
                    caption(ui, m.qr_guest_hint);
                    ui.add_space(8.0);
                }
                if scan::available(ui.ctx()) {
                    // Admit a device by scanning the Join-Me QR it shows.
                    scan::button(ui, loc, enabled, "phone-owner-scan-qr");
                    ui.add_space(8.0);
                }
                if disclosure(ui, m.connect_by_code_or_link, self.paste_expanded) {
                    self.paste_expanded = !self.paste_expanded;
                }
                if self.paste_expanded {
                    ui.add_space(8.0);
                    let trimmed = self.ticket.trim();
                    let invalid = !trimmed.is_empty() && extract_ticket(trimmed).is_none();
                    let field = TextField::new(&mut self.ticket, m.connect_by_code_or_link)
                        .placeholder(m.qr_paste_placeholder)
                        .filled()
                        .leading_icon(Icon::Link)
                        .enabled(!working)
                        .error_opt(invalid.then(|| m.not_a_ticket.to_owned()))
                        .id_salt("phone-owner-paste-ticket")
                        .show(ui);
                    ui.add_space(12.0);
                    let ticket = extract_ticket(self.ticket.trim());
                    match ticket {
                        Some(t) if is_join_ticket(&t) => {
                            let label = if self.guest {
                                m.admit_as_guest
                            } else {
                                m.admit_as_owner
                            };
                            let btn = primary(ui, label)
                                .enabled(!working)
                                .id_salt("phone-owner-admit");
                            if (ui.add(btn).clicked() || field.submitted) && !working {
                                out.push(Command::MeshAdmitJoinTicket {
                                    ticket: t,
                                    scope: self.scope(),
                                });
                                self.ticket.clear();
                                self.pairing_active = true;
                            }
                        }
                        Some(t) => {
                            let can_merge = mesh.ring_holder && !mesh.solo_empty && !mesh.nodes.is_empty();
                            let body = if can_merge {
                                m.merge_networks_body.replace("{n}", &mesh.nodes.len().to_string())
                            } else if mesh.paired && !mesh.ring_holder {
                                m.merge_owner_required.to_owned()
                            } else {
                                m.leave_and_join_body.to_owned()
                            };
                            paragraph(ui, &body);
                            if can_merge
                                && mesh.nodes.iter().any(|node| {
                                    node.version.as_deref().is_some_and(|version| {
                                        let raw = version.trim().trim_start_matches('v');
                                        let mut parts = raw.split('.').filter_map(|part| part.parse::<u32>().ok());
                                        match (parts.next(), parts.next(), parts.next()) {
                                            (Some(0), Some(minor), Some(patch)) => (minor, patch) < (2, 6),
                                            (Some(major), ..) => major < 1,
                                            _ => true,
                                        }
                                    })
                                })
                            {
                                ui.add_space(8.0);
                                paragraph(ui, m.merge_old_version_warning);
                            }
                            ui.add_space(10.0);
                            if can_merge {
                                let btn = Button::new(m.merge_networks)
                                    .size(Size::M)
                                    .min_width(ui.available_width())
                                    .style(Style::Filled)
                                    .enabled(!working)
                                    .id_salt("phone-owner-merge");
                                if ui.add(btn).clicked() && !working {
                                    self.cancel_invite(out);
                                    out.push(Command::MeshMergeInto { ticket: t.clone() });
                                    self.ticket.clear();
                                    self.pairing_active = true;
                                }
                                ui.add_space(8.0);
                            }
                            let btn = Button::new(if can_merge { m.switch_device_only } else { m.leave_and_join })
                                .size(Size::M)
                                .min_width(ui.available_width())
                                .style(Style::Outlined)
                                .enabled(!working)
                                .id_salt("phone-owner-switch");
                            if ui.add(btn).clicked() && !working {
                                self.cancel_invite(out);
                                self.switching_network = true;
                                out.push(Command::MeshLeaveAndJoin { ticket: t });
                                self.ticket.clear();
                                self.pairing_active = true;
                            }
                        }
                        None => {
                            let btn = Button::new(mobile_in(loc).connect)
                                .size(Size::M)
                                .min_width(ui.available_width())
                                .style(Style::Tonal)
                                .enabled(false)
                                .id_salt("phone-owner-paste-disabled");
                            ui.add(btn);
                        }
                    }
                }
            } else {
                self.guest = false;
                let (copied, err_shown) = self.unpaired(ui, mesh, loc, out);
                copy = copied;
                invite_err_shown = err_shown;
            }
            if !invite_err_shown || working {
                pairing_feedback(ui, mesh, loc);
            }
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

    fn leave_confirm_block(&mut self, ui: &mut Ui, loc: Locale, out: &mut Vec<Command>) {
        let m = mesh_in(loc);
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
    }

    fn invite(
        &mut self,
        ui: &mut Ui,
        mesh: &MeshView,
        loc: Locale,
        out: &mut Vec<Command>,
    ) -> (Option<String>, bool) {
        let m = mesh_in(loc);
        let copied_label = settings_tabs_in(loc).copied;
        let s = Theme::get(ui.ctx()).scheme;
        let invite = mesh.invite.as_ref().filter(|inv| {
            !self.switching_network
                && inv.scope == self.scope()
                && inv.expires_ms > wall_ms()
                && !inv.ticket.is_empty()
        });
        if invite.is_none()
            && let Some(err) = invite_failure(mesh, loc)
        {
            banner(ui, Icon::Error, &err);
            ui.add_space(12.0);
            let can_retry = mesh.can_pair() && mesh.pairing != MeshPairing::Working;
            let retry = Button::new(common_in(loc).retry)
                .icon(Icon::Refresh)
                .style(Style::Tonal)
                .size(Size::M)
                .min_width(ui.available_width())
                .enabled(can_retry)
                .id_salt("phone-add-retry-invite");
            if ui.add(retry).clicked() && can_retry {
                self.copied = None;
                self.requested_at = Some(anim::now(ui.ctx()));
                if matches!(mesh.pairing, MeshPairing::Failed(_)) {
                    out.push(Command::MeshClearPairing);
                }
                out.push(Command::MeshCreateInvite {
                    scope: self.scope(),
                });
            }
            return (None, true);
        }
        let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 196.0), Sense::hover());
        let rect = Rect::from_center_size(row.center(), vec2(196.0, 196.0));
        if let Some(inv) = invite {
            let badge = self.guest.then_some(m.qr_guest_badge);
            qr::paint_qr(ui, rect, &inv.qr_url(), Id::new("phone-add-qr"), badge);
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
        let (label, icon) = if invite.is_some() && self.copied(ui.ctx()) == Some(CopyTarget::Link) {
            (copied_label, Icon::Check)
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
            return (Some(inv.qr_url()), false);
        }
        (None, false)
    }

    fn unpaired(
        &mut self,
        ui: &mut Ui,
        mesh: &MeshView,
        loc: Locale,
        out: &mut Vec<Command>,
    ) -> (Option<String>, bool) {
        let m = mesh_in(loc);
        let mob = mobile_in(loc);
        let copied = match self.copied(ui.ctx()) {
            Some(CopyTarget::JoinMe(kind)) => Some(kind),
            _ => None,
        };
        let opts = JoinMePlateOpts {
            show_qr: !self.expanded,
            show_code_hint: true,
            show_scan: false,
            ..JoinMePlateOpts::new("phone-join-me", copied)
        };
        let mut copy = join_me_plate(ui, mesh, loc, opts).map(|(kind, value)| {
            self.copied = Some((CopyTarget::JoinMe(kind), anim::now(ui.ctx())));
            value
        });
        if mesh.code.is_some() || (!self.expanded && mesh.join_qr_url.is_some()) {
            ui.add_space(16.0);
        }
        let working = mesh.pairing == MeshPairing::Working;
        let trimmed = self.ticket.trim();
        let invalid = !trimmed.is_empty() && extract_ticket(trimmed).is_none();
        let field = TextField::new(&mut self.ticket, m.qr_join_have_invite)
            .placeholder(m.qr_paste_placeholder)
            .filled()
            .leading_icon(Icon::Link)
            .enabled(!working)
            .error_opt(invalid.then(|| m.not_a_ticket.to_owned()))
            .id_salt("phone-add-ticket")
            .show(ui);
        ui.add_space(12.0);
        let ticket = extract_ticket(self.ticket.trim());
        let join = primary(ui, mob.connect)
            .enabled(ticket.is_some() && !working)
            .id_salt("phone-add-join");
        if (ui.add(join).clicked() || field.submitted)
            && !working
            && let Some(ticket) = ticket
        {
            if is_join_ticket(&ticket) {
                out.push(Command::MeshAdmitJoinTicket {
                    ticket,
                    scope: MeshScope::Owner,
                });
            } else {
                out.push(Command::MeshJoin { ticket });
            }
            self.ticket.clear();
            self.pairing_active = true;
        }
        if scan::available(ui.ctx()) {
            ui.add_space(8.0);
            scan::button(ui, loc, !working, "phone-add-scan-qr");
        }

        ui.add_space(8.0);
        if disclosure(ui, m.qr_create_new_network, self.expanded) {
            self.expanded = !self.expanded;
            self.copied = None;
            if !self.expanded {
                self.cancel_invite(out);
            }
        }
        let mut err_shown = false;
        if self.expanded {
            ui.add_space(8.0);
            let (inv_copy, inv_err) = self.invite(ui, mesh, loc, out);
            copy = inv_copy.or(copy);
            err_shown = inv_err;
        }
        (copy, err_shown)
    }

    pub(super) fn nearby_view(&mut self, ui: &mut Ui, state: &ViewState, out: &mut Vec<Command>) {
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
        caption(ui, m.code_six_digits);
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
}

fn invite_failure(mesh: &MeshView, loc: Locale) -> Option<String> {
    if let MeshPairing::Failed(why) = &mesh.pairing {
        Some(why.text_in(loc))
    } else {
        mesh.error.as_ref().map(|err| err.text_in(loc))
    }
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
