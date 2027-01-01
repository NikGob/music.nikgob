//! Confirmation and Mesh startup for incoming pairing links.

use std::time::Duration;

use egui::{Context, Sense, Ui, vec2};
use nikgob_core::i18n::{Locale, common_in, mesh::fmt_admit_device_title_in, mesh_in};
use nikgob_md3e::Icon;
use nikgob_md3e::components::{Style, anim};
use nikgob_md3e::screens::tv_pair_dialog::request_open_add_device;
use nikgob_view::{
    Command, MeshPairing, MeshPendingKind, MeshScope, MeshView, PendingMeshJoin, ViewState,
};

use super::{
    JOIN_STARTUP_TIMEOUT_S, JoinAction, JoinStartup, TvPairSheet, action, awaiting_key_block,
    banner, heading, paragraph, peer_version_older_than, pill, spinner,
};

impl TvPairSheet {
    pub(super) fn reset_join(&mut self) {
        self.join_open = false;
        self.join_confirm_leave = false;
        self.join_startup = JoinStartup::Idle;
        self.join_pairing_active = false;
    }

    pub(super) fn follow_join_pairing(&mut self, mesh: &MeshView, out: &mut Vec<Command>) {
        if !self.join_pairing_active || self.join_last_pairing == mesh.pairing {
            return;
        }
        self.join_last_pairing.clone_from(&mesh.pairing);
        if matches!(mesh.pairing, MeshPairing::Done { .. }) {
            self.close(out);
        }
    }

    fn start_join_action(
        &mut self,
        ctx: &Context,
        state: &ViewState,
        action: JoinAction,
        out: &mut Vec<Command>,
    ) {
        if !state.mesh.enabled {
            out.push(Command::MeshSetEnabled(true));
        }
        self.join_startup = JoinStartup::Waiting {
            action,
            since: anim::now(ctx),
            saw_enabled: state.mesh.enabled,
        };
        ctx.request_repaint();
    }

    fn join_error(&self, state: &ViewState, loc: Locale) -> Option<String> {
        let m = mesh_in(loc);
        match &self.join_startup {
            JoinStartup::Failed(err) => Some(err.text_in(loc)),
            JoinStartup::Disabled => Some(m.mesh_off.to_owned()),
            JoinStartup::TimedOut => Some(m.mesh_no_answer.to_owned()),
            _ => {
                if self.join_pairing_active
                    && let MeshPairing::Failed(err) = &state.mesh.pairing
                {
                    Some(err.text_in(loc))
                } else {
                    state.mesh.error.as_ref().map(|err| err.text_in(loc))
                }
            }
        }
    }

    pub(super) fn follow_queued_join(
        &mut self,
        ctx: &Context,
        state: &ViewState,
        out: &mut Vec<Command>,
    ) {
        let JoinStartup::Waiting {
            action,
            since,
            saw_enabled,
        } = &mut self.join_startup
        else {
            return;
        };
        let action = *action;
        let mesh = &state.mesh;
        if action == JoinAction::Join && mesh.paired {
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
                self.join_startup = JoinStartup::Idle;
                self.join_pairing_active = true;
                self.join_last_pairing.clone_from(&mesh.pairing);
                let ticket = join.ticket.clone();
                out.push(match action {
                    JoinAction::Join => Command::MeshJoin { ticket },
                    JoinAction::Admit(scope) => Command::MeshAdmitJoinTicket { ticket, scope },
                    JoinAction::LeaveAndJoin => Command::MeshLeaveAndJoin { ticket },
                    JoinAction::Merge => Command::MeshMergeInto { ticket },
                });
            }
        } else {
            // Allow time for MeshSetEnabled to reach the runtime.
            *saw_enabled |= mesh.enabled;
            return;
        }
        ctx.request_repaint();
    }

    pub(super) fn confirm_join(
        &mut self,
        ui: &mut Ui,
        state: &ViewState,
        join: &PendingMeshJoin,
        out: &mut Vec<Command>,
    ) {
        let loc = state.prefs.resolved_locale();
        let m = mesh_in(loc);
        let c = common_in(loc);
        let working = matches!(self.join_startup, JoinStartup::Waiting { .. })
            || (self.join_pairing_active && state.mesh.pairing == MeshPairing::Working);
        if join.kind == MeshPendingKind::AdmitDevice {
            self.join_confirm_leave = false;
            let title = fmt_admit_device_title_in(loc, join.device_name.as_deref().unwrap_or(""));
            heading(ui, &title);
            if let Some(host) = join
                .host_hint
                .as_deref()
                .map(str::trim)
                .filter(|h| !h.is_empty())
            {
                pill(ui, &format!("{} · {host}", m.lan_network_label), None);
                ui.add_space(12.0);
            }
            if state.mesh.is_guest() {
                banner(ui, Icon::Info, m.guest_cannot_add);
                ui.add_space(20.0);
                if action(ui, c.close, Style::Text) {
                    self.close(out);
                }
                return;
            }
            if state.mesh.awaiting_ring_key || (state.mesh.paired && !state.mesh.ring_holder) {
                awaiting_key_block(ui, &state.mesh, loc, out, "phone-join-sync-ring-key");
                ui.add_space(8.0);
                if action(ui, c.close, Style::Text) {
                    self.close(out);
                }
                return;
            }
            paragraph(ui, m.admit_device_body);
            if working {
                ui.add_space(16.0);
                let (row, _) =
                    ui.allocate_exact_size(vec2(ui.available_width(), 48.0), Sense::hover());
                spinner(ui, row);
                ui.ctx().request_repaint_after(Duration::from_millis(100));
            } else {
                if let Some(error) = self.join_error(state, loc) {
                    ui.add_space(12.0);
                    banner(ui, Icon::Error, &error);
                }
                ui.add_space(20.0);
                if action(ui, m.admit_as_owner, Style::Filled) {
                    self.start_join_action(
                        ui.ctx(),
                        state,
                        JoinAction::Admit(MeshScope::Owner),
                        out,
                    );
                }
                ui.add_space(8.0);
                if action(ui, m.admit_as_guest, Style::Tonal) {
                    self.start_join_action(
                        ui.ctx(),
                        state,
                        JoinAction::Admit(MeshScope::Guest),
                        out,
                    );
                }
            }
            ui.add_space(8.0);
            if action(ui, c.cancel, Style::Text) {
                self.close(out);
            }
            return;
        }
        if state.mesh.paired {
            let can_merge = state.mesh.ring_holder && !state.mesh.solo_empty && !state.mesh.nodes.is_empty();
            if can_merge && !self.join_confirm_leave {
                heading(ui, m.qr_already_paired_title);
                paragraph(ui, &m.merge_networks_body.replace("{n}", &state.mesh.nodes.len().to_string()));
                let old_peer = state.mesh.nodes.iter().any(|n| {
                    n.version
                        .as_deref()
                        .is_some_and(|v| peer_version_older_than(v, (0, 2, 6)))
                });
                if old_peer {
                    ui.add_space(8.0);
                    paragraph(ui, m.merge_old_version_warning);
                }
                if working {
                    ui.add_space(16.0);
                    let (row, _) =
                        ui.allocate_exact_size(vec2(ui.available_width(), 48.0), Sense::hover());
                    spinner(ui, row);
                    ui.ctx().request_repaint_after(Duration::from_millis(100));
                } else {
                    if let Some(error) = self.join_error(state, loc) {
                        ui.add_space(12.0);
                        banner(ui, Icon::Error, &error);
                    }
                    ui.add_space(16.0);
                    if action(ui, m.merge_networks, Style::Filled) {
                        self.start_join_action(ui.ctx(), state, JoinAction::Merge, out);
                    }
                    ui.add_space(8.0);
                    if action(ui, m.switch_device_only, Style::Tonal) {
                        self.join_confirm_leave = true;
                        self.join_startup = JoinStartup::Idle;
                        if self.join_pairing_active {
                            self.join_pairing_active = false;
                            self.join_last_pairing.clone_from(&state.mesh.pairing);
                            out.push(Command::MeshClearPairing);
                        }
                    }
                }
                ui.add_space(8.0);
                if action(ui, c.close, Style::Text) {
                    self.close(out);
                }
                return;
            }
            if self.join_confirm_leave {
                heading(ui, m.leave_and_join);
                if let Some(host) = join
                    .host_hint
                    .as_deref()
                    .map(str::trim)
                    .filter(|h| !h.is_empty())
                {
                    pill(ui, &format!("{} · {host}", m.lan_network_label), None);
                    ui.add_space(12.0);
                }
                paragraph(ui, m.leave_and_join_body);
                if working {
                    ui.add_space(16.0);
                    let (row, _) =
                        ui.allocate_exact_size(vec2(ui.available_width(), 48.0), Sense::hover());
                    spinner(ui, row);
                    ui.ctx().request_repaint_after(Duration::from_millis(100));
                } else {
                    let error = self.join_error(state, loc);
                    let label = if let Some(error) = error {
                        ui.add_space(12.0);
                        banner(ui, Icon::Error, &error);
                        c.retry
                    } else {
                        m.qr_join_confirm
                    };
                    ui.add_space(20.0);
                    if action(ui, label, Style::Filled) {
                        self.start_join_action(ui.ctx(), state, JoinAction::LeaveAndJoin, out);
                    }
                }
                ui.add_space(8.0);
                if action(ui, c.cancel, Style::Text) {
                    self.join_confirm_leave = false;
                    self.join_startup = JoinStartup::Idle;
                    if self.join_pairing_active {
                        self.join_pairing_active = false;
                        self.join_last_pairing.clone_from(&state.mesh.pairing);
                        out.push(Command::MeshClearPairing);
                    }
                }
            } else {
                heading(ui, m.qr_already_paired_title);
                paragraph(ui, m.qr_already_paired_body);
                if !state.mesh.ring_holder {
                    ui.add_space(8.0);
                    paragraph(ui, m.merge_owner_required);
                }
                ui.add_space(20.0);
                if state.mesh.ring_holder {
                    if action(ui, m.qr_open_add_device, Style::Filled) {
                        self.close(out);
                        request_open_add_device(ui.ctx());
                        ui.ctx().request_repaint();
                    }
                    ui.add_space(8.0);
                    if action(ui, m.leave_and_join, Style::Outlined) {
                        self.join_confirm_leave = true;
                    }
                } else if action(ui, m.leave_and_join, Style::Filled) {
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
            if working {
                ui.add_space(16.0);
                let (row, _) =
                    ui.allocate_exact_size(vec2(ui.available_width(), 48.0), Sense::hover());
                spinner(ui, row);
                ui.ctx().request_repaint_after(Duration::from_millis(100));
            } else {
                let error = self.join_error(state, loc);
                let label = if let Some(error) = error {
                    ui.add_space(12.0);
                    banner(ui, Icon::Error, &error);
                    c.retry
                } else {
                    m.qr_join_confirm
                };
                ui.add_space(20.0);
                if action(ui, label, Style::Filled) {
                    self.start_join_action(ui.ctx(), state, JoinAction::Join, out);
                }
            }
            ui.add_space(8.0);
            if action(ui, m.qr_join_cancel, Style::Text) {
                self.close(out);
            }
        }
    }
}
