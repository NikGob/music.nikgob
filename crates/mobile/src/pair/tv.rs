//! TV code entry and approval.

use egui::Ui;
use nikgob_core::i18n::{common_in, mesh_in, mobile_in};
use nikgob_md3e::Icon;
use nikgob_md3e::components::Style;
use nikgob_md3e::screens::tv_pair_dialog::{
    format_six_digits, pair_entry, pair_feedback, pair_header,
};
use nikgob_view::{Command, TvPairStatus, ViewState};

use super::{SheetView, TvPairSheet, action, back_row, pill, primary, scan};

impl TvPairSheet {
    pub(super) fn open_tv(&mut self, pending: Option<&str>, out: &mut Vec<Command>) {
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

    pub(super) fn tv_view(&mut self, ui: &mut Ui, state: &ViewState, out: &mut Vec<Command>) {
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
            if !done && scan::available(ui.ctx()) {
                // The TV's QR code reopens this view with its code filled in.
                ui.add_space(8.0);
                scan::button(ui, loc, true, "phone-tv-scan-qr");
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
