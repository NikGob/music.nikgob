//! Interactive MD3E confirmation dialogs for local MCP / AI clients:
//! - Pairing requests (`POST /v1/mcp/pair`, [`ViewState::mcp_pair`]) with a
//!   3-tier least-privilege scope selector (`Guest` / `Control` / `Owner`).
//! - In-player destructive action approvals ([`ViewState::mcp_approvals`]) with
//!   a safety cooldown before confirming destructive operations.
//!
//! Shared pairing helpers also power the mobile bottom sheet in
//! `crates/mobile/src/mcp_pair.rs`.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use egui::{Align, Color32, Context, Galley, Id, Layout, Painter, Rect, Sense, Stroke, Ui, pos2, vec2};
use nikgob_core::i18n::{
    Locale, mobile_in,
    screens::{
        fmt_mcp_approval_more_in, fmt_mcp_pair_expires_in, fmt_mcp_pair_source_in, screens_in,
    },
};
use nikgob_view::{Command, McpScope, PendingMcpApproval, PendingMcpClient, ViewState};

use crate::{
    Icon, Theme, TypeRole, TypeStyle,
    components::{
        Button, ConnectedGroup, Dialog, Radii, Size, Style,
        button::Colors,
        dialog::{DESTRUCTIVE_COOLDOWN_S, cooldown_state},
        paint, text_plain,
    },
};

fn active_id_key() -> Id {
    Id::new("md3e-mcp-pair-active-id")
}

fn closed_id_key() -> Id {
    Id::new("md3e-mcp-pair-closed-id")
}

fn active_approval_id_key() -> Id {
    Id::new("md3e-mcp-approval-active-id")
}

fn closed_approval_id_key() -> Id {
    Id::new("md3e-mcp-approval-closed-id")
}

/// Current wall-clock unix timestamp in milliseconds.
pub fn wall_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// Whole seconds remaining until `expires_unix_ms` (clamped to `0`).
pub fn remaining_secs(expires_unix_ms: i64, now_ms: i64) -> u64 {
    let rem_ms = expires_unix_ms.saturating_sub(now_ms).max(0) as u64;
    rem_ms.div_ceil(1000)
}

/// Formats a client name with locale-appropriate quotation marks.
pub fn quoted_client_name(loc: Locale, name: &str) -> String {
    match loc {
        Locale::Ru => format!("«{name}»"),
        Locale::En => format!("“{name}”"),
    }
}

/// Records the currently visible MCP pairing request id in `ctx` so modal
/// overlay queries and Back-button handlers see it cleanly across desktop and
/// mobile shells.
pub fn set_active(ctx: &Context, id: Option<&str>) {
    ctx.data_mut(|d| match id {
        Some(id) => {
            d.insert_temp(active_id_key(), id.to_owned());
        }
        None => {
            d.remove::<String>(active_id_key());
        }
    });
}

/// Records the currently visible destructive MCP approval id in `ctx`.
fn set_active_approval(ctx: &Context, id: Option<&str>) {
    ctx.data_mut(|d| match id {
        Some(id) => {
            d.insert_temp(active_approval_id_key(), id.to_owned());
        }
        None => {
            d.remove::<String>(active_approval_id_key());
        }
    });
}

fn take_closed_approval_id(ctx: &Context) -> Option<String> {
    ctx.data_mut(|d| d.remove_temp::<String>(closed_approval_id_key()))
}

/// True while an MCP pairing dialog/sheet or destructive action approval dialog
/// is currently open.
pub fn is_open(ctx: &Context) -> bool {
    ctx.data(|d| {
        d.get_temp::<String>(active_id_key()).is_some()
            || d.get_temp::<String>(active_approval_id_key()).is_some()
    })
}

/// Dismisses the active MCP pairing or destructive approval dialog/sheet by
/// denying its request. Returns `true` when an active prompt was closed.
pub fn close(ctx: &Context, out: &mut Vec<Command>) -> bool {
    let pair_id = ctx.data_mut(|d| d.remove_temp::<String>(active_id_key()));
    if let Some(id) = pair_id {
        ctx.data_mut(|d| d.insert_temp(closed_id_key(), id.clone()));
        out.push(Command::DenyMcpPair { id });
        ctx.request_repaint();
        return true;
    }
    let approval_id = ctx.data_mut(|d| d.remove_temp::<String>(active_approval_id_key()));
    if let Some(id) = approval_id {
        ctx.data_mut(|d| d.insert_temp(closed_approval_id_key(), id.clone()));
        out.push(Command::DenyMcpAction { id });
        ctx.request_repaint();
        true
    } else {
        false
    }
}

/// Consumes a request id dismissed externally through [`close`] so the active
/// dialog or sheet marks it answered without emitting a second denial.
pub fn take_closed_id(ctx: &Context) -> Option<String> {
    ctx.data_mut(|d| d.remove_temp::<String>(closed_id_key()))
}

fn mcp_pair_source(loc: Locale, source: &str, phone: bool) -> String {
    if phone {
        let here = mobile_in(loc).this_phone;
        let source = source.trim();
        if source.is_empty() {
            here.to_owned()
        } else {
            format!("{here} · {source}")
        }
    } else {
        fmt_mcp_pair_source_in(loc, source)
    }
}

/// Sample second count used to reserve a non-reflowing width for the expiry
/// pill across `59 s` -> `9 s` -> `0 s` transitions.
fn countdown_sample_secs(rem_s: u64) -> u64 {
    if rem_s >= 1000 { rem_s } else { 888 }
}

fn wrap_text(
    painter: &Painter,
    text: &str,
    style: TypeStyle,
    color: Color32,
    max_width: f32,
) -> Arc<Galley> {
    let max_width = max_width.max(1.0);
    let mut job = egui::text::LayoutJob::single_section(text.to_owned(), style.text_format(color));
    job.wrap.max_width = max_width;
    job.wrap.max_rows = usize::MAX;
    job.wrap.overflow_character = None;
    job.wrap.break_anywhere = false;
    let galley = crate::typography::layout(painter, job.clone());
    if galley.size().x > max_width + 0.5 {
        job.wrap.break_anywhere = true;
        return crate::typography::layout(painter, job);
    }
    galley
}

/// Renders the shared MD3E content block of an MCP client approval prompt:
/// subtitle, client identity card (name, queue counter, loopback source,
/// non-reflowing countdown pill), 2-way scope switcher (`Owner` / `Guest`),
/// passive owner-request note when applicable, scope description, and
/// revocation hint.
pub fn show_details(
    ui: &mut Ui,
    client: &PendingMcpClient,
    queue_len: usize,
    loc: Locale,
    scope: &mut McpScope,
    now_ms: i64,
) {
    show_details_for(ui, client, queue_len, loc, scope, now_ms, crate::is_phone(ui.ctx()));
}

/// Like [`show_details`], with explicit desktop vs phone copy selection.
pub fn show_details_for(
    ui: &mut Ui,
    client: &PendingMcpClient,
    queue_len: usize,
    loc: Locale,
    scope: &mut McpScope,
    now_ms: i64,
    phone: bool,
) {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let scr = screens_in(loc);
    let rem_s = remaining_secs(client.expires_unix_ms, now_ms);
    if rem_s > 0 && ui.is_enabled() {
        ui.ctx().request_repaint_after(Duration::from_millis(500));
    }

    let subtitle = if phone { scr.mcp_pair_subtitle_phone } else { scr.mcp_pair_body };
    ui.add(egui::Label::new(TypeRole::BodyMedium.style().rich_para(subtitle, s.on_surface_variant)).wrap());
    ui.add_space(16.0);

    // Client identity card: quoted client name + fixed trailing queue column,
    // source metadata, and a non-reflowing countdown pill.
    egui::Frame::NONE
        .fill(s.surface_container)
        .corner_radius(16)
        .inner_margin(egui::Margin::symmetric(14, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 0.0;

            let avail_w = ui.available_width();
            let name = quoted_client_name(loc, &client.client_name);
            let name_style = TypeRole::TitleMedium.emphasized();
            if queue_len > 1 {
                let counter = format!("1 / {queue_len}");
                let counter_galley = text_plain(
                    ui.painter(),
                    &counter,
                    TypeRole::LabelMedium.emphasized(),
                    s.on_secondary_container,
                );
                let col_w = (counter_galley.size().x + 16.0).ceil().max(48.0);
                let badge_h = (counter_galley.size().y + 6.0).ceil().max(24.0);
                let gap = 10.0;
                let name_w = (avail_w - col_w - gap).max(80.0);
                let name_galley = wrap_text(ui.painter(), &name, name_style, s.on_surface, name_w);
                let row_h = name_galley.size().y.max(badge_h);
                let (row_rect, _) = ui.allocate_exact_size(vec2(avail_w, row_h), Sense::hover());
                let name_y = if name_galley.rows.len() <= 1 {
                    row_rect.top() + (row_h - name_galley.size().y).max(0.0) * 0.5
                } else {
                    row_rect.top()
                };
                ui.painter().galley(pos2(row_rect.left(), name_y), name_galley, s.on_surface);
                let badge_rect = Rect::from_min_size(
                    pos2(row_rect.right() - col_w, row_rect.top()),
                    vec2(col_w, badge_h),
                );
                paint::container(
                    ui.painter(),
                    badge_rect,
                    Radii::all(badge_h * 0.5),
                    s.secondary_container,
                    Stroke::NONE,
                );
                ui.painter().galley(
                    badge_rect.center() - counter_galley.size() * 0.5,
                    counter_galley,
                    s.on_secondary_container,
                );
            } else {
                let name_galley = wrap_text(ui.painter(), &name, name_style, s.on_surface, avail_w);
                let (row_rect, _) =
                    ui.allocate_exact_size(vec2(avail_w, name_galley.size().y), Sense::hover());
                ui.painter().galley(row_rect.min, name_galley, s.on_surface);
            }

            ui.add_space(4.0);
            let source = mcp_pair_source(loc, &client.source, phone);
            ui.add(
                egui::Label::new(
                    TypeRole::BodySmall.style().rich_para(&source, s.on_surface_variant),
                )
                .wrap(),
            );

            ui.add_space(8.0);
            let expires_text = fmt_mcp_pair_expires_in(loc, rem_s);
            let max_expires_text = fmt_mcp_pair_expires_in(loc, countdown_sample_secs(rem_s));
            let pill_style = TypeRole::LabelMedium.style();
            let max_galley = text_plain(ui.painter(), &max_expires_text, pill_style, s.on_surface_variant);
            let cur_galley = text_plain(ui.painter(), &expires_text, pill_style, s.on_surface_variant);
            let icon_size = 14.0;
            let icon_gap = 6.0;
            let pad_x = 10.0;
            let pill_h = (max_galley.size().y + 8.0).ceil().max(24.0);
            let text_w = max_galley.size().x.max(cur_galley.size().x);
            let pill_w = (pad_x * 2.0 + icon_size + icon_gap + text_w)
                .ceil()
                .min(avail_w);
            let (pill_rect, _) = ui.allocate_exact_size(vec2(pill_w, pill_h), Sense::hover());
            paint::container(
                ui.painter(),
                pill_rect,
                Radii::all(pill_h * 0.5),
                s.surface_container_high,
                Stroke::NONE,
            );
            let icon_center = pos2(pill_rect.left() + pad_x + icon_size * 0.5, pill_rect.center().y);
            Icon::HourglassEmpty
                .widget(false, s.on_surface_variant, icon_size)
                .paint_at(ui, Rect::from_center_size(icon_center, vec2(icon_size, icon_size)));
            let text_pos = pos2(
                pill_rect.left() + pad_x + icon_size + icon_gap,
                pill_rect.center().y - cur_galley.size().y * 0.5,
            );
            ui.painter().galley(text_pos, cur_galley, s.on_surface_variant);
        });

    ui.add_space(16.0);

    // 3-tier scope selector (Guest / Control / Owner) with equal-width connected buttons.
    ui.label(TypeRole::LabelLarge.style().rich_para(scr.mcp_pair_access, s.on_surface_variant));
    let requested_note = match client.requested {
        McpScope::Owner => Some(scr.mcp_pair_owner_requested),
        McpScope::Control => Some(scr.mcp_pair_control_requested),
        McpScope::Guest => None,
    };
    if let Some(note) = requested_note {
        ui.add_space(4.0);
        ui.add(
            egui::Label::new(TypeRole::BodySmall.style().rich_para(note, s.on_surface_variant))
                .wrap(),
        );
    }
    ui.add_space(8.0);
    let labels = [scr.mcp_scope_guest, scr.mcp_scope_control, scr.mcp_scope_owner];
    let selected = match *scope {
        McpScope::Guest => 0,
        McpScope::Control => 1,
        McpScope::Owner => 2,
    };
    let third_w = ((ui.available_width() - 4.0) / 3.0).floor().max(72.0);
    if let Some(picked) = ConnectedGroup::new(("mcp-pair-scope", &client.id), &labels)
        .size(Size::S)
        .equal_width(third_w)
        .show(ui, selected)
    {
        *scope = match picked {
            0 => McpScope::Guest,
            1 => McpScope::Control,
            _ => McpScope::Owner,
        };
    }
    ui.add_space(8.0);
    let hint = match *scope {
        McpScope::Owner => scr.mcp_scope_owner_hint,
        McpScope::Control => scr.mcp_scope_control_hint,
        McpScope::Guest => scr.mcp_scope_guest_hint,
    };
    ui.add(egui::Label::new(TypeRole::BodySmall.style().rich_para(hint, s.on_surface_variant)).wrap());
    ui.add_space(6.0);
    let revoke_hint = if phone {
        scr.mcp_pair_revoke_hint_phone
    } else {
        scr.mcp_pair_revoke_hint
    };
    ui.add(
        egui::Label::new(TypeRole::BodySmall.style().rich_para(revoke_hint, s.outline)).wrap(),
    );
}

fn action_icon(action: &str) -> Icon {
    match action {
        "trash" | "playlist_delete" | "playlist_remove" => Icon::Delete,
        "retag" | "playlist_rename" => Icon::Edit,
        _ => Icon::Error,
    }
}

fn action_label<'a>(loc: Locale, action: &'a str) -> &'a str {
    let scr = screens_in(loc);
    match action {
        "trash" => scr.mcp_action_trash,
        "retag" => scr.mcp_action_retag,
        "playlist_remove" => scr.mcp_action_playlist_remove,
        "playlist_rename" => scr.mcp_action_playlist_rename,
        "playlist_delete" => scr.mcp_action_playlist_delete,
        other => other,
    }
}

fn paint_expiry_pill(ui: &mut Ui, loc: Locale, rem_s: u64, avail_w: f32) {
    let s = Theme::get(ui.ctx()).scheme;
    let expires_text = fmt_mcp_pair_expires_in(loc, rem_s);
    let max_expires_text = fmt_mcp_pair_expires_in(loc, countdown_sample_secs(rem_s));
    let pill_style = TypeRole::LabelMedium.style();
    let max_galley = text_plain(ui.painter(), &max_expires_text, pill_style, s.on_surface_variant);
    let cur_galley = text_plain(ui.painter(), &expires_text, pill_style, s.on_surface_variant);
    let icon_size = 14.0;
    let icon_gap = 6.0;
    let pad_x = 10.0;
    let pill_h = (max_galley.size().y + 8.0).ceil().max(24.0);
    let text_w = max_galley.size().x.max(cur_galley.size().x);
    let pill_w = (pad_x * 2.0 + icon_size + icon_gap + text_w)
        .ceil()
        .min(avail_w);
    let (pill_rect, _) = ui.allocate_exact_size(vec2(pill_w, pill_h), Sense::hover());
    paint::container(
        ui.painter(),
        pill_rect,
        Radii::all(pill_h * 0.5),
        s.surface_container_high,
        Stroke::NONE,
    );
    let icon_center = pos2(pill_rect.left() + pad_x + icon_size * 0.5, pill_rect.center().y);
    Icon::HourglassEmpty
        .widget(false, s.on_surface_variant, icon_size)
        .paint_at(ui, Rect::from_center_size(icon_center, vec2(icon_size, icon_size)));
    let text_pos = pos2(
        pill_rect.left() + pad_x + icon_size + icon_gap,
        pill_rect.center().y - cur_galley.size().y * 0.5,
    );
    ui.painter().galley(text_pos, cur_galley, s.on_surface_variant);
}

fn show_approval_details(
    ui: &mut Ui,
    approval: &PendingMcpApproval,
    queue_len: usize,
    loc: Locale,
    now_ms: i64,
) {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let scr = screens_in(loc);
    let rem_s = remaining_secs(approval.expires_unix_ms, now_ms);
    if rem_s > 0 && ui.is_enabled() {
        ui.ctx().request_repaint_after(Duration::from_millis(500));
    }

    ui.add(
        egui::Label::new(
            TypeRole::BodyMedium
                .style()
                .rich_para(scr.mcp_approval_subtitle, s.on_surface_variant),
        )
        .wrap(),
    );
    ui.add_space(14.0);

    egui::Frame::NONE
        .fill(s.surface_container)
        .corner_radius(16)
        .inner_margin(egui::Margin::symmetric(14, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 0.0;

            let avail_w = ui.available_width();
            let name = quoted_client_name(loc, &approval.client_name);
            let name_style = TypeRole::TitleMedium.emphasized();
            if queue_len > 1 {
                let counter = format!("1 / {queue_len}");
                let counter_galley = text_plain(
                    ui.painter(),
                    &counter,
                    TypeRole::LabelMedium.emphasized(),
                    s.on_secondary_container,
                );
                let col_w = (counter_galley.size().x + 16.0).ceil().max(48.0);
                let badge_h = (counter_galley.size().y + 6.0).ceil().max(24.0);
                let gap = 10.0;
                let name_w = (avail_w - col_w - gap).max(80.0);
                let name_galley = wrap_text(ui.painter(), &name, name_style, s.on_surface, name_w);
                let row_h = name_galley.size().y.max(badge_h);
                let (row_rect, _) = ui.allocate_exact_size(vec2(avail_w, row_h), Sense::hover());
                let name_y = if name_galley.rows.len() <= 1 {
                    row_rect.top() + (row_h - name_galley.size().y).max(0.0) * 0.5
                } else {
                    row_rect.top()
                };
                ui.painter().galley(pos2(row_rect.left(), name_y), name_galley, s.on_surface);
                let badge_rect = Rect::from_min_size(
                    pos2(row_rect.right() - col_w, row_rect.top()),
                    vec2(col_w, badge_h),
                );
                paint::container(
                    ui.painter(),
                    badge_rect,
                    Radii::all(badge_h * 0.5),
                    s.secondary_container,
                    Stroke::NONE,
                );
                ui.painter().galley(
                    badge_rect.center() - counter_galley.size() * 0.5,
                    counter_galley,
                    s.on_secondary_container,
                );
            } else {
                let name_galley = wrap_text(ui.painter(), &name, name_style, s.on_surface, avail_w);
                let (row_rect, _) =
                    ui.allocate_exact_size(vec2(avail_w, name_galley.size().y), Sense::hover());
                ui.painter().galley(row_rect.min, name_galley, s.on_surface);
            }

            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
                let label = action_label(loc, &approval.action);
                let (pill_bg, pill_fg) = if approval.reversible {
                    (s.secondary_container, s.on_secondary_container)
                } else {
                    (s.error_container, s.on_error_container)
                };
                let pill_galley = text_plain(
                    ui.painter(),
                    label,
                    TypeRole::LabelMedium.emphasized(),
                    pill_fg,
                );
                let pill_h = (pill_galley.size().y + 8.0).ceil().max(24.0);
                let pill_w = (pill_galley.size().x + 20.0).ceil().min(avail_w);
                let (pill_rect, _) = ui.allocate_exact_size(vec2(pill_w, pill_h), Sense::hover());
                paint::container(
                    ui.painter(),
                    pill_rect,
                    Radii::all(pill_h * 0.5),
                    pill_bg,
                    Stroke::NONE,
                );
                ui.painter().galley(
                    pill_rect.center() - pill_galley.size() * 0.5,
                    pill_galley,
                    pill_fg,
                );
                paint_expiry_pill(ui, loc, rem_s, avail_w);
            });

            if !approval.summary.trim().is_empty() {
                ui.add_space(10.0);
                ui.add(
                    egui::Label::new(
                        TypeRole::BodyMedium
                            .style()
                            .rich_para(approval.summary.trim(), s.on_surface),
                    )
                    .wrap(),
                );
            }

            if !approval.items_preview.is_empty() {
                ui.add_space(10.0);
                egui::Frame::NONE
                    .fill(s.surface_container_low)
                    .corner_radius(12)
                    .inner_margin(egui::Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.spacing_mut().item_spacing.y = 4.0;
                        for item in &approval.items_preview {
                            ui.add(
                                egui::Label::new(
                                    TypeRole::BodySmall
                                        .style()
                                        .rich_para(format!("• {item}"), s.on_surface_variant),
                                )
                                .wrap(),
                            );
                        }
                        if let Some(extra) = approval
                            .affected
                            .checked_sub(approval.items_preview.len())
                            .filter(|&n| n > 0)
                        {
                            ui.add(
                                egui::Label::new(
                                    TypeRole::LabelSmall.style().rich_para(
                                        fmt_mcp_approval_more_in(loc, extra),
                                        s.outline,
                                    ),
                                )
                                .wrap(),
                            );
                        }
                    });
            }

            ui.add_space(10.0);
            let (rev_text, rev_col, rev_style) = if approval.reversible {
                (scr.mcp_approval_reversible, s.on_surface_variant, TypeRole::BodySmall.style())
            } else {
                (scr.mcp_approval_irreversible, s.error, TypeRole::LabelMedium.emphasized())
            };
            ui.add(egui::Label::new(rev_style.rich_para(rev_text, rev_col)).wrap());
        });
}

/// Presentation state for the Desktop MCP pairing and destructive action
/// approval dialogs.
#[derive(Default)]
pub struct McpPairDialog {
    active_id: Option<String>,
    answered_id: Option<String>,
    scope: McpScope,
    /// Keeps the last shown client around briefly for the dialog's exit fade.
    last_shown: Option<PendingMcpClient>,
    approval_active_id: Option<String>,
    approval_answered_id: Option<String>,
    approval_opened_at: Option<f64>,
    approval_last_shown: Option<PendingMcpApproval>,
}

impl McpPairDialog {
    pub fn show(&mut self, ctx: &Context, state: &ViewState, out: &mut Vec<Command>) {
        self.show_at(ctx, state, wall_ms(), out);
    }

    pub(crate) fn show_at(
        &mut self,
        ctx: &Context,
        state: &ViewState,
        now_ms: i64,
        out: &mut Vec<Command>,
    ) {
        let head = state.mcp_pair.first();
        if let Some(client) = head {
            if self.active_id.as_deref() != Some(client.id.as_str()) {
                self.active_id = Some(client.id.clone());
                self.answered_id = None;
                self.scope = McpScope::Guest;
            }
            if take_closed_id(ctx).as_deref() == Some(client.id.as_str()) {
                self.answered_id = Some(client.id.clone());
            }
            self.last_shown = Some(client.clone());
        } else {
            let _ = take_closed_id(ctx);
            self.active_id = None;
            self.answered_id = None;
        }

        let live_client = head.filter(|c| self.answered_id.as_deref() != Some(c.id.as_str()));
        let mut open = live_client.is_some();
        set_active(ctx, live_client.map(|c| c.id.as_str()));

        let pair_visible = if let Some(shown) = live_client.cloned().or_else(|| self.last_shown.clone()) {
            let loc = state.prefs.resolved_locale();
            let scr = screens_in(loc);
            let queue_len = state.mcp_pair.len();
            let screen = ctx.content_rect();
            let avail_h = (screen.height() - crate::ime_bottom(ctx)).max(200.0);
            let max_body_h = (avail_h - 240.0).max(80.0);
            let mut approve = false;
            let mut deny = false;

            let res = Dialog::new("md3e-mcp-pair-dialog", scr.mcp_pair_title)
                .icon(Icon::AutoAwesome)
                .max_width(440.0)
                .show_with(ctx, &mut open, |ui| {
                    if live_client.is_none() {
                        ui.disable();
                    }
                    ui.add_space(12.0);
                    egui::ScrollArea::vertical()
                        .id_salt(("md3e-mcp-pair-scroll", &shown.id))
                        .min_scrolled_height(max_body_h)
                        .max_height(max_body_h)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            show_details_for(ui, &shown, queue_len, loc, &mut self.scope, now_ms, false);
                        });
                    ui.add_space(20.0);
                    let row = vec2(ui.available_width(), Size::S.height());
                    ui.allocate_ui_with_layout(row, Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        approve = ui
                            .add(
                                Button::new(scr.mcp_pair_allow)
                                    .style(Style::Filled)
                                    .size(Size::S)
                                    .emphasized(true)
                                    .id_salt(("mcp-pair-allow", &shown.id)),
                            )
                            .clicked();
                        deny = ui
                            .add(
                                Button::new(scr.mcp_pair_deny)
                                    .style(Style::Text)
                                    .size(Size::S)
                                    .id_salt(("mcp-pair-deny", &shown.id)),
                            )
                            .clicked();
                    });
                });

            let pair_animating = Dialog::is_animating(ctx, "md3e-mcp-pair-dialog");
            if !open && !pair_animating && head.is_none() {
                self.last_shown = None;
            }

            if let Some(client) = live_client {
                if approve {
                    self.answered_id = Some(client.id.clone());
                    set_active(ctx, None);
                    out.push(Command::ApproveMcpPair {
                        id: client.id.clone(),
                        scope: self.scope,
                    });
                } else if deny || res.dismissed {
                    self.answered_id = Some(client.id.clone());
                    set_active(ctx, None);
                    out.push(Command::DenyMcpPair { id: client.id.clone() });
                }
            }
            live_client.is_some() || head.is_some() || pair_animating
        } else {
            false
        };

        if pair_visible {
            set_active_approval(ctx, None);
            self.approval_active_id = None;
            self.approval_opened_at = None;
            return;
        }

        self.show_approval_at(ctx, state, now_ms, out);
    }

    fn show_approval_at(
        &mut self,
        ctx: &Context,
        state: &ViewState,
        now_ms: i64,
        out: &mut Vec<Command>,
    ) {
        let now_s = ctx.input(|i| i.time);
        let head = state.mcp_approvals.first();
        if let Some(approval) = head {
            if self.approval_active_id.as_deref() != Some(approval.id.as_str()) {
                self.approval_active_id = Some(approval.id.clone());
                self.approval_answered_id = None;
                self.approval_opened_at = Some(now_s);
            }
            if take_closed_approval_id(ctx).as_deref() == Some(approval.id.as_str()) {
                self.approval_answered_id = Some(approval.id.clone());
            }
            self.approval_last_shown = Some(approval.clone());
        } else {
            let _ = take_closed_approval_id(ctx);
            self.approval_active_id = None;
            self.approval_answered_id = None;
            self.approval_opened_at = None;
        }

        let live = head.filter(|a| self.approval_answered_id.as_deref() != Some(a.id.as_str()));
        let mut open = live.is_some();
        set_active_approval(ctx, live.map(|a| a.id.as_str()));

        let Some(shown) = live.cloned().or_else(|| self.approval_last_shown.clone()) else {
            return;
        };

        let loc = state.prefs.resolved_locale();
        let scr = screens_in(loc);
        let s = Theme::get(ctx).scheme;
        let queue_len = state.mcp_approvals.len();
        let screen = ctx.content_rect();
        let avail_h = (screen.height() - crate::ime_bottom(ctx)).max(200.0);
        let max_body_h = (avail_h - 240.0).max(80.0);
        let elapsed = self
            .approval_opened_at
            .map_or(0.0, |opened| (now_s - opened).max(0.0) as f32);
        let (rem_cd, approve_label) =
            cooldown_state(scr.mcp_approval_approve, DESTRUCTIVE_COOLDOWN_S, elapsed);
        let approve_ready = live.is_some() && rem_cd <= 0.0;
        if live.is_some() && rem_cd > 0.0 {
            ctx.request_repaint_after(Duration::from_secs_f32(rem_cd.clamp(0.016, 0.1)));
        }

        let mut approve = false;
        let mut deny = false;
        let res = Dialog::new("md3e-mcp-approval-dialog", scr.mcp_approval_title)
            .icon(action_icon(&shown.action))
            .max_width(460.0)
            .show_with(ctx, &mut open, |ui| {
                if live.is_none() {
                    ui.disable();
                }
                ui.add_space(12.0);
                egui::ScrollArea::vertical()
                    .id_salt(("md3e-mcp-approval-scroll", &shown.id))
                    .min_scrolled_height(max_body_h)
                    .max_height(max_body_h)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        show_approval_details(ui, &shown, queue_len, loc, now_ms);
                    });
                ui.add_space(20.0);
                let row = vec2(ui.available_width(), Size::S.height());
                ui.allocate_ui_with_layout(row, Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let mut approve_btn = Button::new(&approve_label)
                        .style(Style::Filled)
                        .size(Size::S)
                        .emphasized(true)
                        .enabled(approve_ready)
                        .id_salt(("mcp-approval-approve", &shown.id));
                    if !shown.reversible && approve_ready {
                        approve_btn = approve_btn.colors(Colors {
                            container: s.error,
                            content: s.on_error,
                            border: Color32::TRANSPARENT,
                        });
                    }
                    approve = ui.add(approve_btn).clicked() && approve_ready;
                    deny = ui
                        .add(
                            Button::new(scr.mcp_pair_deny)
                                .style(Style::Text)
                                .size(Size::S)
                                .id_salt(("mcp-approval-deny", &shown.id)),
                        )
                        .clicked();
                });
            });

        if !open && !Dialog::is_animating(ctx, "md3e-mcp-approval-dialog") && head.is_none() {
            self.approval_last_shown = None;
        }

        if let Some(approval) = live {
            if approve {
                self.approval_answered_id = Some(approval.id.clone());
                set_active_approval(ctx, None);
                out.push(Command::ApproveMcpAction {
                    id: approval.id.clone(),
                });
            } else if deny || res.dismissed {
                self.approval_answered_id = Some(approval.id.clone());
                set_active_approval(ctx, None);
                out.push(Command::DenyMcpAction {
                    id: approval.id.clone(),
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Key, Modifiers, Pos2, RawInput};

    fn test_context() -> Context {
        let ctx = Context::default();
        let mut fonts = egui::FontDefinitions::default();
        crate::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        crate::icons::install(&ctx);
        Theme::default().with_reduced_motion(true).install(&ctx);
        ctx
    }

    fn pending(id: &str, name: &str, requested: McpScope, expires_unix_ms: i64) -> PendingMcpClient {
        PendingMcpClient {
            id: id.into(),
            client_name: name.into(),
            requested,
            source: "127.0.0.1".into(),
            expires_unix_ms,
        }
    }

    fn text_rect(shapes: &[egui::epaint::ClippedShape], label: &str) -> Option<Rect> {
        shapes.iter().find_map(|s| {
            let egui::Shape::Text(t) = &s.shape else { return None };
            (t.galley.text() == label).then(|| t.galley.rect.translate(t.pos.to_vec2()))
        })
    }

    fn text_center(shapes: &[egui::epaint::ClippedShape], label: &str) -> Option<Pos2> {
        text_rect(shapes, label).map(|r| r.center())
    }

    fn click_events(pos: Pos2) -> Vec<Event> {
        let press = |pressed| Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: Modifiers::NONE,
        };
        vec![Event::PointerMoved(pos), press(true), press(false)]
    }

    #[test]
    fn remaining_secs_and_quotes_format_cleanly() {
        assert_eq!(remaining_secs(10_500, 10_000), 1);
        assert_eq!(remaining_secs(70_000, 10_000), 60);
        assert_eq!(remaining_secs(9_000, 10_000), 0);
        assert_eq!(quoted_client_name(Locale::Ru, "Claude Desktop"), "«Claude Desktop»");
        assert_eq!(quoted_client_name(Locale::En, "Claude Desktop"), "“Claude Desktop”");
    }

    #[test]
    fn scope_defaults_to_guest_and_allows_explicit_override() {
        let ctx = test_context();
        let mut dlg = McpPairDialog::default();
        let mut state = ViewState::default();
        state.prefs.language = nikgob_core::i18n::LangPref::Ru;
        state.mcp_pair.push(pending("req1", "Claude Desktop", McpScope::Owner, 70_000));
        let scr = screens_in(Locale::Ru);

        let mut time = 0.0;
        let mut step = |dlg: &mut McpPairDialog, events: Vec<Event>, st: &ViewState| {
            time += 0.2;
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 700.0))),
                time: Some(time),
                events,
                ..Default::default()
            };
            let mut out = Vec::new();
            let mut rendered = ctx.run_ui(input, |ui| dlg.show_at(ui.ctx(), st, 10_000, &mut out));
            rendered.textures_delta.clear();
            (rendered.shapes, out)
        };

        // Initial layout frames: presence seeds on frame 1, centered Area sizes
        // on frame 2, and paints its full shapes by frame 3.
        let mut shapes = Vec::new();
        for _ in 0..3 {
            let (s, out) = step(&mut dlg, vec![], &state);
            assert!(out.is_empty());
            shapes = s;
        }
        assert!(is_open(&ctx));
        assert_eq!(
            dlg.scope,
            McpScope::Guest,
            "scope must always initialize to least-privilege Guest"
        );
        assert!(text_center(&shapes, "«Claude Desktop»").is_some());
        assert!(
            text_center(&shapes, scr.mcp_pair_owner_requested).is_some(),
            "passive note must explain that the client asked for full access"
        );

        // Clicking "Разрешить" without changing scope grants Guest!
        let allow_pos = text_center(&shapes, "Разрешить").expect("Allow button");
        let (_, out) = step(&mut dlg, click_events(allow_pos), &state);
        assert_eq!(
            out,
            [Command::ApproveMcpPair {
                id: "req1".into(),
                scope: McpScope::Guest,
            }]
        );
        assert!(!is_open(&ctx));

        // While waiting for the runtime to clear `state.mcp_pair`, no duplicate command fires.
        let (_, out) = step(&mut dlg, vec![], &state);
        assert!(out.is_empty());

        // When the next queued client arrives requesting Owner, scope still starts on Guest;
        // user can explicitly elevate to Owner before approving.
        state.mcp_pair = vec![pending("req2", "Cursor", McpScope::Owner, 80_000)];
        let (_, out) = step(&mut dlg, vec![], &state);
        assert!(out.is_empty());
        let (shapes, out) = step(&mut dlg, vec![], &state);
        assert!(out.is_empty());
        assert_eq!(dlg.scope, McpScope::Guest);
        assert!(text_center(&shapes, scr.mcp_pair_owner_requested).is_some());

        let owner_pos = text_center(&shapes, "Владелец").expect("Owner segment button");
        let (shapes, out) = step(&mut dlg, click_events(owner_pos), &state);
        assert!(out.is_empty());
        assert_eq!(dlg.scope, McpScope::Owner);

        let allow_pos = text_center(&shapes, "Разрешить").expect("Allow button for req2");
        let (_, out) = step(&mut dlg, click_events(allow_pos), &state);
        assert_eq!(
            out,
            [Command::ApproveMcpPair {
                id: "req2".into(),
                scope: McpScope::Owner,
            }]
        );
    }

    #[test]
    fn layout_keeps_queue_counter_countdown_and_buttons_stable() {
        let ctx = test_context();
        let mut dlg = McpPairDialog::default();
        let mut state = ViewState::default();
        state.prefs.language = nikgob_core::i18n::LangPref::En;
        let long_name = "SuperLongUnbrokenClientNameWithoutAnySpacesForWrappingCheck01234";
        state.mcp_pair = vec![
            pending("q1", long_name, McpScope::Guest, 69_000),
            pending("q2", "Second", McpScope::Guest, 75_000),
            pending("q3", "Third", McpScope::Guest, 80_000),
        ];

        let mut time = 0.0;
        let mut run = |dlg: &mut McpPairDialog, now_ms: i64, size: egui::Vec2| {
            let mut shapes = Vec::new();
            for _ in 0..3 {
                time += 0.2;
                let input = RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                    time: Some(time),
                    ..Default::default()
                };
                let mut out = Vec::new();
                let mut rendered = ctx.run_ui(input, |ui| dlg.show_at(ui.ctx(), &state, now_ms, &mut out));
                rendered.textures_delta.clear();
                shapes = rendered.shapes;
            }
            shapes
        };

        // 59 s remaining: queue counter sits cleanly to the right of the wrapped name.
        let shapes_59 = run(&mut dlg, 10_000, vec2(1000.0, 700.0));
        let counter_rect = text_rect(&shapes_59, "1 / 3").expect("1 / 3 counter");
        let quoted_long = quoted_client_name(Locale::En, long_name);
        let name_rect = text_rect(&shapes_59, &quoted_long).expect("wrapped long client name");
        assert!(
            name_rect.right() < counter_rect.left(),
            "wrapped client name must not overlap fixed trailing counter: name={name_rect:?} counter={counter_rect:?}"
        );
        assert!(
            text_rect(&shapes_59, screens_in(Locale::En).mcp_pair_owner_requested).is_none(),
            "guest request must not display the owner-requested note"
        );
        let allow_59 = text_rect(&shapes_59, "Allow").expect("Allow button at 59 s");
        assert!(text_rect(&shapes_59, "Expires in 59 s").is_some());

        // 9 s remaining: non-reflowing countdown row keeps button layout stable.
        let shapes_9 = run(&mut dlg, 60_000, vec2(1000.0, 700.0));
        let allow_9 = text_rect(&shapes_9, "Allow").expect("Allow button at 9 s");
        assert!(text_rect(&shapes_9, "Expires in 9 s").is_some());
        assert!(
            (allow_59.top() - allow_9.top()).abs() < 0.5,
            "countdown transition 59 s -> 9 s must not reflow dialog height: {allow_59:?} vs {allow_9:?}"
        );

        // Short window: bounded ScrollArea keeps Allow and Deny inside viewport.
        let short = run(&mut dlg, 60_000, vec2(600.0, 360.0));
        let allow_short = text_rect(&short, "Allow").expect("Allow button on short window");
        let deny_short = text_rect(&short, "Deny").expect("Deny button on short window");
        assert!(
            allow_short.bottom() <= 360.0 && deny_short.bottom() <= 360.0,
            "buttons must remain accessible inside short viewport: allow={allow_short:?} deny={deny_short:?}"
        );
    }

    #[test]
    fn escape_and_deny_button_reject_pending_request_cleanly() {
        let ctx = test_context();
        let mut dlg = McpPairDialog::default();
        let mut state = ViewState::default();
        state.prefs.language = nikgob_core::i18n::LangPref::En;
        state.mcp_pair.push(pending("esc1", "Codex", McpScope::Guest, 70_000));

        let mut time = 0.0;
        let mut step = |events: Vec<Event>, st: &ViewState| {
            time += 0.2;
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 700.0))),
                time: Some(time),
                events,
                ..Default::default()
            };
            let mut out = Vec::new();
            let mut rendered = ctx.run_ui(input, |ui| dlg.show_at(ui.ctx(), st, 10_000, &mut out));
            rendered.textures_delta.clear();
            (rendered.shapes, out)
        };

        step(vec![], &state);
        step(vec![], &state);
        assert!(is_open(&ctx));

        let esc = Event::Key {
            key: Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        let (_, out) = step(vec![esc], &state);
        assert_eq!(out, [Command::DenyMcpPair { id: "esc1".into() }]);
        assert!(!is_open(&ctx));

        // Second request denied via explicit Deny button.
        state.mcp_pair = vec![pending("btn1", "Claude Code", McpScope::Owner, 70_000)];
        step(vec![], &state);
        let (shapes, _) = step(vec![], &state);
        let deny_pos = text_center(&shapes, "Deny").expect("Deny button");
        let (_, out) = step(click_events(deny_pos), &state);
        assert_eq!(out, [Command::DenyMcpPair { id: "btn1".into() }]);

        // External modal close (e.g. Back button) denies once without duplicating on next frame.
        state.mcp_pair = vec![pending("ext1", "Cursor", McpScope::Guest, 70_000)];
        step(vec![], &state);
        assert!(is_open(&ctx));
        let mut back_out = Vec::new();
        assert!(close(&ctx, &mut back_out));
        assert_eq!(back_out, [Command::DenyMcpPair { id: "ext1".into() }]);
        assert!(!is_open(&ctx));
        let (_, out) = step(vec![], &state);
        assert!(out.is_empty());
        assert!(!is_open(&ctx));
    }

    #[test]
    fn three_tier_scope_supports_control_tier_and_requested_note() {
        let ctx = test_context();
        let mut dlg = McpPairDialog::default();
        let mut state = ViewState::default();
        state.prefs.language = nikgob_core::i18n::LangPref::Ru;
        state.mcp_pair.push(pending("ctrl1", "Claude Code", McpScope::Control, 70_000));
        let scr = screens_in(Locale::Ru);

        let mut time = 0.0;
        let mut step = |dlg: &mut McpPairDialog, events: Vec<Event>, st: &ViewState| {
            time += 0.2;
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 700.0))),
                time: Some(time),
                events,
                ..Default::default()
            };
            let mut out = Vec::new();
            let mut rendered = ctx.run_ui(input, |ui| dlg.show_at(ui.ctx(), st, 10_000, &mut out));
            rendered.textures_delta.clear();
            (rendered.shapes, out)
        };

        let mut shapes = Vec::new();
        for _ in 0..3 {
            let (s, out) = step(&mut dlg, vec![], &state);
            assert!(out.is_empty());
            shapes = s;
        }
        assert_eq!(dlg.scope, McpScope::Guest);
        assert!(text_center(&shapes, scr.mcp_pair_control_requested).is_some());

        let ctrl_pos = text_center(&shapes, scr.mcp_scope_control).expect("Control tier button");
        let (shapes, out) = step(&mut dlg, click_events(ctrl_pos), &state);
        assert!(out.is_empty());
        assert_eq!(dlg.scope, McpScope::Control);

        let allow_pos = text_center(&shapes, scr.mcp_pair_allow).expect("Allow button");
        let (_, out) = step(&mut dlg, click_events(allow_pos), &state);
        assert_eq!(
            out,
            [Command::ApproveMcpPair {
                id: "ctrl1".into(),
                scope: McpScope::Control,
            }]
        );
    }

    #[test]
    fn destructive_approval_enforces_cooldown_and_dismisses_cleanly() {
        let ctx = test_context();
        let mut dlg = McpPairDialog::default();
        let mut state = ViewState::default();
        state.prefs.language = nikgob_core::i18n::LangPref::En;
        state.mcp_approvals.push(PendingMcpApproval {
            id: "ap_1".into(),
            client_name: "MCP: Claude Desktop".into(),
            action: "trash".into(),
            summary: "Move 3 tracks to Trash".into(),
            affected: 3,
            items_preview: vec!["Kino — Gruppa Krovi".into(), "Ado — Show".into()],
            reversible: true,
            expires_unix_ms: 70_000,
        });

        let mut step_at = |t: f64, size: egui::Vec2, events: Vec<Event>, st: &ViewState| {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                time: Some(t),
                events,
                ..Default::default()
            };
            let mut out = Vec::new();
            let mut rendered = ctx.run_ui(input, |ui| dlg.show_at(ui.ctx(), st, 10_000, &mut out));
            rendered.textures_delta.clear();
            (rendered.shapes, out)
        };

        // Initial frames: cooldown active ("Approve (2)"), early click does not emit.
        let _ = step_at(10.0, vec2(900.0, 700.0), vec![], &state);
        let _ = step_at(10.1, vec2(900.0, 700.0), vec![], &state);
        let (shapes, out) = step_at(10.2, vec2(900.0, 700.0), vec![], &state);
        assert!(out.is_empty());
        assert!(is_open(&ctx));
        assert!(text_center(&shapes, "and 1 more").is_some());
        let early_pos = text_center(&shapes, "Approve (2)").expect("Cooldown Approve label");
        let (_, early_out) = step_at(10.3, vec2(900.0, 700.0), click_events(early_pos), &state);
        assert!(early_out.is_empty(), "cooldown must block early approve: {early_out:?}");

        // After >= 2.0 s cooldown, Approve is enabled and emits ApproveMcpAction.
        let (shapes_ready, _) = step_at(12.2, vec2(600.0, 360.0), vec![], &state);
        let approve_rect = text_rect(&shapes_ready, "Approve").expect("Ready Approve button");
        let deny_rect = text_rect(&shapes_ready, "Deny").expect("Deny button on short viewport");
        assert!(approve_rect.bottom() <= 360.0 && deny_rect.bottom() <= 360.0);
        let (_, approved_out) =
            step_at(12.3, vec2(600.0, 360.0), click_events(approve_rect.center()), &state);
        assert_eq!(approved_out, [Command::ApproveMcpAction { id: "ap_1".into() }]);
        assert!(!is_open(&ctx));

        // Second approval denied cleanly via Escape / external close().
        state.mcp_approvals = vec![PendingMcpApproval {
            id: "ap_2".into(),
            client_name: "MCP: Cursor".into(),
            action: "playlist_delete".into(),
            summary: "Delete playlist Mix".into(),
            affected: 1,
            items_preview: vec!["Mix".into()],
            reversible: false,
            expires_unix_ms: 80_000,
        }];
        let _ = step_at(13.0, vec2(900.0, 700.0), vec![], &state);
        let _ = step_at(13.1, vec2(900.0, 700.0), vec![], &state);
        assert!(is_open(&ctx));
        let mut back_out = Vec::new();
        assert!(close(&ctx, &mut back_out));
        assert_eq!(back_out, [Command::DenyMcpAction { id: "ap_2".into() }]);
        let (_, dup_out) = step_at(13.2, vec2(900.0, 700.0), vec![], &state);
        assert!(dup_out.is_empty());
        assert!(!is_open(&ctx));
    }
}
