//! Mobile MD3E bottom sheets confirming incoming local MCP / AI client
//! pairing requests ([`ViewState::mcp_pair`]) and in-player destructive action
//! approvals ([`ViewState::mcp_approvals`]).

use std::sync::Arc;
use std::time::Duration;

use egui::{Color32, Context, Galley, Id, Painter, Rect, Sense, Stroke, Ui, pos2, vec2};
use nikgob_core::i18n::{
    Locale,
    screens::{fmt_mcp_approval_more_in, fmt_mcp_pair_expires_in, screens_in},
};
use nikgob_md3e::components::button::Colors;
use nikgob_md3e::components::dialog::DESTRUCTIVE_COOLDOWN_S;
use nikgob_md3e::components::{BottomSheet, Button, Radii, Size, Style, paint};
use nikgob_md3e::screens::mcp_pair_dialog;
use nikgob_md3e::{Icon, Theme, TypeRole, TypeStyle};
use nikgob_view::{Command, McpScope, PendingMcpApproval, PendingMcpClient, ViewState};

const SHEET_ID: &str = "phone-mcp-pair-sheet";
const APPROVAL_SHEET_ID: &str = "phone-mcp-approval-sheet";
const BOTTOM_PAD: f32 = 16.0;
// Drag handle, top gap and bottom padding; BottomSheet adds the gesture inset itself.
const SHEET_CHROME: f32 = 28.0 + 8.0 + BOTTOM_PAD;
// Pinned bottom actions block for destructive approvals:
// 16 dp top gap + 56 dp Approve (Size::M) + 8 dp gap + 40 dp Deny (Size::S) + 4 dp safety.
const APPROVAL_ACTIONS_H: f32 = 16.0 + 56.0 + 8.0 + 40.0 + 4.0;

#[derive(Clone, Default)]
struct SheetState {
    active_id: Option<String>,
    answered_id: Option<String>,
    scope: McpScope,
    last_shown: Option<PendingMcpClient>,
    body_h: f32,
}

#[derive(Clone, Default)]
struct ApprovalSheetState {
    active_id: Option<String>,
    answered_id: Option<String>,
    opened_at: Option<f64>,
    last_shown: Option<PendingMcpApproval>,
    body_h: f32,
    scroll_id: Option<Id>,
}

fn state_key() -> Id {
    Id::new("phone-mcp-pair-state")
}

fn approval_state_key() -> Id {
    Id::new("phone-mcp-approval-state")
}

// Mirrors `crates/md3e/src/screens/mcp_pair_dialog.rs` so `mcp_pair_dialog::is_open`
// and `mcp_pair_dialog::close` handle mobile destructive approvals seamlessly.
fn active_approval_id_key() -> Id {
    Id::new("md3e-mcp-approval-active-id")
}

fn closed_approval_id_key() -> Id {
    Id::new("md3e-mcp-approval-closed-id")
}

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

/// Renders the MD3E bottom-sheet approval prompt whenever a local MCP client
/// awaits pairing in [`ViewState::mcp_pair`] or destructive action confirmation
/// in [`ViewState::mcp_approvals`].
pub(crate) fn overlay(ctx: &Context, state: &ViewState, out: &mut Vec<Command>) {
    overlay_at(ctx, state, mcp_pair_dialog::wall_ms(), out);
}

fn overlay_at(ctx: &Context, state: &ViewState, now_ms: i64, out: &mut Vec<Command>) {
    let pair_live = show_pair_at(ctx, state, now_ms, out);
    if pair_live {
        set_active_approval(ctx, None);
        // Pause any pending approval's cooldown while pairing takes precedence so
        // resuming never permits an accidental instant tap on Approve.
        ctx.data_mut(|d| {
            if let Some(mut mem) = d.get_temp::<ApprovalSheetState>(approval_state_key()) {
                mem.opened_at = None;
                d.insert_temp(approval_state_key(), mem);
            }
        });
        return;
    }

    show_approval_at(ctx, state, now_ms, out);
}

fn show_pair_at(ctx: &Context, state: &ViewState, now_ms: i64, out: &mut Vec<Command>) -> bool {
    let mut mem = ctx.data(|d| d.get_temp::<SheetState>(state_key())).unwrap_or_default();
    let head = state.mcp_pair.first();

    if let Some(client) = head {
        if mem.active_id.as_deref() != Some(client.id.as_str()) {
            if mem.active_id.is_some() {
                BottomSheet::rewind(ctx, Id::new(SHEET_ID));
            }
            mem.active_id = Some(client.id.clone());
            mem.answered_id = None;
            mem.scope = McpScope::Guest;
            mem.body_h = 0.0;
        }
        if mcp_pair_dialog::take_closed_id(ctx).as_deref() == Some(client.id.as_str()) {
            mem.answered_id = Some(client.id.clone());
        }
        mem.last_shown = Some(client.clone());
    } else {
        let _ = mcp_pair_dialog::take_closed_id(ctx);
        mem.active_id = None;
        mem.answered_id = None;
    }

    let live_client = head.filter(|c| mem.answered_id.as_deref() != Some(c.id.as_str()));
    let open = live_client.is_some();
    mcp_pair_dialog::set_active(ctx, live_client.map(|c| c.id.as_str()));

    let Some(shown) = live_client.cloned().or_else(|| mem.last_shown.clone()) else {
        ctx.data_mut(|d| d.remove::<SheetState>(state_key()));
        return false;
    };

    let loc = state.prefs.resolved_locale();
    let scr = screens_in(loc);
    let queue_len = state.mcp_pair.len();
    let mut visible = open;
    let mut measured = mem.body_h;
    let mut drew = false;
    let mut approve = false;
    let mut deny = false;
    let h = if mem.body_h > 0.0 {
        mem.body_h + SHEET_CHROME
    } else {
        ctx.content_rect().height()
    };

    let res = BottomSheet::new(SHEET_ID)
        .height(h)
        .max_width(520.0)
        .header_height(48.0)
        .padding(20.0, BOTTOM_PAD)
        .show(ctx, &mut visible, |ui| {
            drew = true;
            if !open {
                ui.disable();
            }
            ui.spacing_mut().item_spacing.y = 0.0;
            let s = Theme::get(ui.ctx()).scheme;
            header_with(
                ui,
                Icon::AutoAwesome,
                s.primary_container,
                s.on_primary_container,
                scr.mcp_pair_title,
            );
            mcp_pair_dialog::show_details_for(
                ui,
                &shown,
                queue_len,
                loc,
                &mut mem.scope,
                now_ms,
                true,
            );
            ui.add_space(20.0);
            approve = ui
                .add(
                    Button::new(scr.mcp_pair_allow)
                        .style(Style::Filled)
                        .size(Size::M)
                        .min_width(ui.available_width())
                        .emphasized(true)
                        .id_salt(("phone-mcp-pair-allow", &shown.id)),
                )
                .clicked();
            ui.add_space(8.0);
            deny = ui
                .add(
                    Button::new(scr.mcp_pair_deny)
                        .style(Style::Text)
                        .size(Size::S)
                        .min_width(ui.available_width())
                        .id_salt(("phone-mcp-pair-deny", &shown.id)),
                )
                .clicked();
            if open {
                measured = (ui.min_rect().height() + 4.0).ceil();
                if (mem.body_h - measured).abs() >= 1.0 {
                    ctx.request_discard("Fit phone MCP pairing sheet to its content");
                }
            }
        });

    mem.body_h = measured;

    if let Some(client) = live_client {
        if approve {
            mem.answered_id = Some(client.id.clone());
            mcp_pair_dialog::set_active(ctx, None);
            out.push(Command::ApproveMcpPair {
                id: client.id.clone(),
                scope: mem.scope,
            });
        } else if deny || res.dismissed {
            mem.answered_id = Some(client.id.clone());
            mcp_pair_dialog::set_active(ctx, None);
            out.push(Command::DenyMcpPair { id: client.id.clone() });
        }
    } else if !drew && head.is_none() {
        mem.last_shown = None;
        mem.body_h = 0.0;
    }

    if mem.last_shown.is_some() || mem.active_id.is_some() {
        ctx.data_mut(|d| d.insert_temp(state_key(), mem));
    } else {
        ctx.data_mut(|d| d.remove::<SheetState>(state_key()));
    }

    open
}

fn show_approval_at(ctx: &Context, state: &ViewState, now_ms: i64, out: &mut Vec<Command>) {
    let now_s = ctx.input(|i| i.time);
    let mut mem = ctx
        .data(|d| d.get_temp::<ApprovalSheetState>(approval_state_key()))
        .unwrap_or_default();
    let head = state.mcp_approvals.first();
    let mut reset_scroll = false;

    if let Some(approval) = head {
        if mem.active_id.as_deref() != Some(approval.id.as_str()) {
            if mem.active_id.is_some() {
                BottomSheet::rewind(ctx, Id::new(APPROVAL_SHEET_ID));
            }
            mem.active_id = Some(approval.id.clone());
            mem.answered_id = None;
            mem.opened_at = Some(now_s);
            mem.body_h = 0.0;
            reset_scroll = true;
        } else if mem.opened_at.is_none() {
            BottomSheet::rewind(ctx, Id::new(APPROVAL_SHEET_ID));
            mem.opened_at = Some(now_s);
            reset_scroll = true;
        }
        if take_closed_approval_id(ctx).as_deref() == Some(approval.id.as_str()) {
            mem.answered_id = Some(approval.id.clone());
        }
        mem.last_shown = Some(approval.clone());
    } else {
        let _ = take_closed_approval_id(ctx);
        mem.active_id = None;
        mem.answered_id = None;
        mem.opened_at = None;
    }

    let live = head.filter(|a| mem.answered_id.as_deref() != Some(a.id.as_str()));
    let open = live.is_some();
    set_active_approval(ctx, live.map(|a| a.id.as_str()));

    let Some(shown) = live.cloned().or_else(|| mem.last_shown.clone()) else {
        ctx.data_mut(|d| d.remove::<ApprovalSheetState>(approval_state_key()));
        return;
    };

    let loc = state.prefs.resolved_locale();
    let scr = screens_in(loc);
    let s = Theme::get(ctx).scheme;
    let queue_len = state.mcp_approvals.len();
    let elapsed = mem
        .opened_at
        .map_or(0.0, |opened| (now_s - opened).max(0.0) as f32);
    let (rem_cd, approve_label) =
        cooldown_state(scr.mcp_approval_approve, DESTRUCTIVE_COOLDOWN_S, elapsed);
    let approve_ready = live.is_some() && rem_cd <= 0.0;
    if live.is_some() && rem_cd > 0.0 {
        ctx.request_repaint_after(Duration::from_secs_f32(rem_cd.clamp(0.016, 0.1)));
    }

    let screen = ctx.content_rect();
    let ime = nikgob_md3e::ime_bottom(ctx);
    let safe_bottom = nikgob_md3e::components::sheet::bottom_inset(ctx);
    let extra_bottom = if ime > 0.0 { 0.0 } else { safe_bottom };
    let max_sheet_h = ((screen.bottom() - ime) - screen.top() - 24.0).max(120.0);
    let max_inner_h = (max_sheet_h - SHEET_CHROME - extra_bottom).max(120.0);
    let max_scroll_h = (max_inner_h - APPROVAL_ACTIONS_H).max(60.0);

    let mut visible = open;
    let mut measured = mem.body_h;
    let mut drew = false;
    let mut approve = false;
    let mut deny = false;
    let h = if mem.body_h > 0.0 {
        mem.body_h + SHEET_CHROME
    } else {
        max_sheet_h
    };

    let mut sheet = BottomSheet::new(APPROVAL_SHEET_ID)
        .height(h)
        .max_width(520.0)
        .header_height(48.0)
        .padding(20.0, BOTTOM_PAD)
        .scrollable(false);
    if !reset_scroll
        && let Some(scroll_id) = mem.scroll_id
    {
        sheet = sheet.external_scroll(scroll_id);
    }
    let mut next_scroll_id = (!reset_scroll).then_some(mem.scroll_id).flatten();
    let res = sheet.show(ctx, &mut visible, |ui| {
            drew = true;
            if !open {
                ui.disable();
            }
            ui.spacing_mut().item_spacing.y = 0.0;

            let allow_scroll_drag =
                open && !nikgob_md3e::components::sheet::sheet_dragging(ui.ctx());
            let scroll_out = nikgob_md3e::vertical_scroll(
                ui,
                ("phone-mcp-approval-scroll", &shown.id),
                reset_scroll,
                allow_scroll_drag,
            )
            .auto_shrink([false, true])
            .min_scrolled_height(0.0)
            .max_height(max_scroll_h)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 0.0;
                let (badge_bg, badge_fg) = if shown.reversible {
                    (s.secondary_container, s.on_secondary_container)
                } else {
                    (s.error_container, s.on_error_container)
                };
                header_with(
                    ui,
                    action_icon(&shown.action),
                    badge_bg,
                    badge_fg,
                    scr.mcp_approval_title,
                );
                show_approval_details(ui, &shown, queue_len, loc, now_ms);
            });
            next_scroll_id = Some(scroll_out.id);

            ui.add_space(16.0);
            let mut approve_btn = Button::new(approve_label)
                .style(Style::Filled)
                .size(Size::M)
                .min_width(ui.available_width())
                .emphasized(true)
                .enabled(approve_ready)
                .id_salt(("phone-mcp-approval-approve", &shown.id));
            if !shown.reversible && approve_ready {
                approve_btn = approve_btn.colors(Colors {
                    container: s.error,
                    content: s.on_error,
                    border: Color32::TRANSPARENT,
                });
            }
            approve = ui.add(approve_btn).clicked() && approve_ready;
            ui.add_space(8.0);
            deny = ui
                .add(
                    Button::new(scr.mcp_pair_deny)
                        .style(Style::Text)
                        .size(Size::S)
                        .min_width(ui.available_width())
                        .id_salt(("phone-mcp-approval-deny", &shown.id)),
                )
                .clicked();

            if open {
                measured = (ui.min_rect().height() + 4.0).ceil().min(max_inner_h);
                if (mem.body_h - measured).abs() >= 1.0 {
                    ctx.request_discard("Fit phone MCP approval sheet to its content");
                }
            }
        });

    mem.body_h = measured;
    mem.scroll_id = next_scroll_id;

    if let Some(approval) = live {
        if approve {
            mem.answered_id = Some(approval.id.clone());
            set_active_approval(ctx, None);
            out.push(Command::ApproveMcpAction {
                id: approval.id.clone(),
            });
        } else if deny || res.dismissed {
            mem.answered_id = Some(approval.id.clone());
            set_active_approval(ctx, None);
            out.push(Command::DenyMcpAction {
                id: approval.id.clone(),
            });
        }
    } else if !drew && head.is_none() {
        mem.last_shown = None;
        mem.body_h = 0.0;
        mem.scroll_id = None;
    }

    if mem.last_shown.is_some() || mem.active_id.is_some() {
        ctx.data_mut(|d| d.insert_temp(approval_state_key(), mem));
    } else {
        ctx.data_mut(|d| d.remove::<ApprovalSheetState>(approval_state_key()));
    }
}

fn header_with(ui: &mut Ui, icon: Icon, badge_bg: Color32, badge_fg: Color32, title: &str) {
    let s = Theme::get(ui.ctx()).scheme;
    ui.vertical_centered(|ui| {
        let (badge, _) = ui.allocate_exact_size(vec2(52.0, 52.0), Sense::hover());
        paint::container(
            ui.painter(),
            badge,
            Radii([18.0, 18.0, 10.0, 18.0]),
            badge_bg,
            Stroke::NONE,
        );
        icon.widget(false, badge_fg, 28.0)
            .paint_at(ui, Rect::from_center_size(badge.center(), vec2(28.0, 28.0)));
        ui.add_space(10.0);
        ui.add(
            egui::Label::new(TypeRole::HeadlineSmall.emphasized().rich_para(title, s.on_surface))
                .wrap(),
        );
    });
    ui.add_space(12.0);
}

fn cooldown_state(label: &str, cooldown_secs: f32, elapsed: f32) -> (f32, String) {
    if cooldown_secs <= 0.0 || !cooldown_secs.is_finite() {
        return (0.0, label.to_owned());
    }
    let elapsed = if elapsed.is_finite() { elapsed.max(0.0) } else { 0.0 };
    let rem = (cooldown_secs - elapsed).max(0.0);
    if rem > 0.0 {
        let whole = rem.ceil() as u32;
        (rem, format!("{label} ({whole})"))
    } else {
        (0.0, label.to_owned())
    }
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

fn countdown_sample_secs(rem_s: u64) -> u64 {
    if rem_s >= 1000 { rem_s } else { 888 }
}

fn text_plain(painter: &Painter, text: &str, style: TypeStyle, color: Color32) -> Arc<Galley> {
    nikgob_md3e::typography::layout(painter, style.job(text, color))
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
    let galley = nikgob_md3e::typography::layout(painter, job.clone());
    if galley.size().x > max_width + 0.5 {
        job.wrap.break_anywhere = true;
        return nikgob_md3e::typography::layout(painter, job);
    }
    galley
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
    let s = Theme::get(ui.ctx()).scheme;
    let scr = screens_in(loc);
    let rem_s = mcp_pair_dialog::remaining_secs(approval.expires_unix_ms, now_ms);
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
            let name = mcp_pair_dialog::quoted_client_name(loc, &approval.client_name);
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
                let max_text_w = (avail_w - 20.0).max(1.0);
                let pill_galley = crate::text::line(
                    ui,
                    label,
                    TypeRole::LabelMedium.emphasized(),
                    pill_fg,
                    max_text_w,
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

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Modifiers, Pos2, RawInput};

    fn test_context() -> Context {
        let ctx = Context::default();
        let mut fonts = egui::FontDefinitions::default();
        nikgob_md3e::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        nikgob_md3e::icons::install(&ctx);
        Theme::default().with_reduced_motion(true).install(&ctx);
        nikgob_md3e::set_phone(&ctx, true);
        ctx
    }

    fn pending(id: &str, name: &str, requested: McpScope) -> PendingMcpClient {
        PendingMcpClient {
            id: id.into(),
            client_name: name.into(),
            requested,
            source: "127.0.0.1".into(),
            expires_unix_ms: 70_000,
        }
    }

    fn pending_approval(
        id: &str,
        name: &str,
        action: &str,
        reversible: bool,
    ) -> PendingMcpApproval {
        PendingMcpApproval {
            id: id.into(),
            client_name: name.into(),
            action: action.into(),
            summary: "Move 3 tracks to Trash".into(),
            affected: 3,
            items_preview: vec!["Kino — Gruppa Krovi".into(), "Ado — Show".into()],
            reversible,
            expires_unix_ms: 70_000,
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

    #[test]
    fn mobile_sheet_defaults_to_guest_allows_override_and_back_dismissal() {
        let ctx = test_context();
        let mut state = ViewState::default();
        state.prefs.language = nikgob_core::i18n::LangPref::Ru;
        state.mcp_pair.push(pending("m1", "Claude Desktop", McpScope::Owner));
        let scr = screens_in(nikgob_core::i18n::Locale::Ru);

        let mut time = 0.0;
        let mut step = |events: Vec<Event>, st: &ViewState| {
            time += 0.2;
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(392.0, 852.0))),
                time: Some(time),
                events,
                ..Default::default()
            };
            let mut out = Vec::new();
            let mut rendered = ctx.run_ui(input, |ui| overlay_at(ui.ctx(), st, 10_000, &mut out));
            rendered.textures_delta.clear();
            (rendered.shapes, out)
        };
        let click = |pos: Pos2, st: &ViewState, step: &mut dyn FnMut(Vec<Event>, &ViewState) -> (Vec<egui::epaint::ClippedShape>, Vec<Command>)| {
            let press = |pressed| Event::PointerButton {
                pos,
                pressed,
                button: egui::PointerButton::Primary,
                modifiers: Modifiers::NONE,
            };
            step(vec![Event::PointerMoved(pos)], st);
            step(vec![press(true)], st);
            step(vec![press(false)], st)
        };

        // Settle sheet height & reveal animation.
        let mut shapes = Vec::new();
        for _ in 0..4 {
            let (s, out) = step(vec![], &state);
            assert!(out.is_empty());
            shapes = s;
        }
        assert!(mcp_pair_dialog::is_open(&ctx));
        assert!(text_center(&shapes, scr.mcp_pair_subtitle_phone).is_some());
        assert!(text_center(&shapes, scr.mcp_pair_revoke_hint_phone).is_some());
        assert!(text_center(&shapes, scr.mcp_pair_owner_requested).is_some());
        assert!(text_center(&shapes, scr.mcp_pair_body).is_none());
        assert!(text_center(&shapes, scr.mcp_pair_revoke_hint).is_none());

        // Even when the client requested Owner, scope defaults to Guest;
        // explicitly switching to Owner and tapping "Разрешить" grants Owner.
        let owner_pos = text_center(&shapes, "Владелец").expect("Owner button");
        let (mut shapes, out) = click(owner_pos, &state, &mut step);
        assert!(out.is_empty());

        let allow_pos = text_center(&shapes, "Разрешить").expect("Allow button");
        let (_, out) = click(allow_pos, &state, &mut step);
        assert_eq!(
            out,
            [Command::ApproveMcpPair {
                id: "m1".into(),
                scope: McpScope::Owner,
            }]
        );
        assert!(!mcp_pair_dialog::is_open(&ctx));

        // Second request also requesting Owner resets back to Guest by default.
        state.mcp_pair = vec![pending("m2", "Codex", McpScope::Owner)];
        for _ in 0..4 {
            let (s, out) = step(vec![], &state);
            assert!(out.is_empty());
            shapes = s;
        }
        let allow_pos = text_center(&shapes, "Разрешить").expect("Allow button for m2");
        let (_, out) = click(allow_pos, &state, &mut step);
        assert_eq!(
            out,
            [Command::ApproveMcpPair {
                id: "m2".into(),
                scope: McpScope::Guest,
            }]
        );

        // Third request dismissed via Back (`mcp_pair_dialog::close`).
        state.mcp_pair = vec![pending("m3", "Cursor", McpScope::Owner)];
        for _ in 0..3 {
            step(vec![], &state);
        }
        assert!(mcp_pair_dialog::is_open(&ctx));
        let mut back_out = Vec::new();
        assert!(mcp_pair_dialog::close(&ctx, &mut back_out));
        assert_eq!(back_out, [Command::DenyMcpPair { id: "m3".into() }]);
        let (_, out) = step(vec![], &state);
        assert!(out.is_empty());
        assert!(!mcp_pair_dialog::is_open(&ctx));
    }

    #[test]
    fn mobile_approval_sheet_enforces_cooldown_fits_short_screen_and_handles_back() {
        let ctx = test_context();
        let mut state = ViewState::default();
        state.prefs.language = nikgob_core::i18n::LangPref::En;
        state
            .mcp_approvals
            .push(pending_approval("ap_1", "MCP: Claude Desktop", "trash", true));
        let scr = screens_in(Locale::En);

        let step_at = |t: f64, size: egui::Vec2, events: Vec<Event>, st: &ViewState| {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                time: Some(t),
                events,
                ..Default::default()
            };
            let mut out = Vec::new();
            let mut rendered = ctx.run_ui(input, |ui| overlay_at(ui.ctx(), st, 10_000, &mut out));
            rendered.textures_delta.clear();
            (rendered.shapes, out)
        };
        let click_at = |t0: f64, size: egui::Vec2, pos: Pos2, st: &ViewState| {
            let press = |pressed| Event::PointerButton {
                pos,
                pressed,
                button: egui::PointerButton::Primary,
                modifiers: Modifiers::NONE,
            };
            step_at(t0, size, vec![Event::PointerMoved(pos)], st);
            step_at(t0 + 0.02, size, vec![press(true)], st);
            step_at(t0 + 0.04, size, vec![press(false)], st)
        };

        let phone = vec2(392.0, 852.0);
        let mut shapes = Vec::new();
        for i in 0_u32..4 {
            let (s, out) = step_at(10.0 + f64::from(i) * 0.2, phone, vec![], &state);
            assert!(out.is_empty());
            shapes = s;
        }
        assert!(mcp_pair_dialog::is_open(&ctx));
        assert!(text_center(&shapes, scr.mcp_approval_title).is_some());
        assert!(text_center(&shapes, scr.mcp_action_trash).is_some());
        assert!(text_center(&shapes, scr.mcp_approval_reversible).is_some());
        assert!(text_center(&shapes, "and 1 more").is_some());

        // Cooldown blocks early tap on Approve.
        let early_pos = text_center(&shapes, "Approve (2)").expect("Cooldown Approve label");
        let (_, early_out) = click_at(10.7, phone, early_pos, &state);
        assert!(early_out.is_empty(), "cooldown must block early approve: {early_out:?}");

        // After >= 2.0 s cooldown, buttons stay unclipped even on a short landscape viewport.
        let short = vec2(560.0, 360.0);
        let mut shapes_ready = Vec::new();
        for i in 0_u32..3 {
            let (s, out) = step_at(12.2 + f64::from(i) * 0.2, short, vec![], &state);
            assert!(out.is_empty());
            shapes_ready = s;
        }
        let approve_rect = text_rect(&shapes_ready, "Approve").expect("Ready Approve button");
        let deny_rect = text_rect(&shapes_ready, "Deny").expect("Deny button on short viewport");
        assert!(
            approve_rect.bottom() <= 360.0 && deny_rect.bottom() <= 360.0,
            "buttons must remain inside short viewport: approve={approve_rect:?} deny={deny_rect:?}"
        );

        let (_, approved_out) = click_at(12.7, short, approve_rect.center(), &state);
        assert_eq!(approved_out, [Command::ApproveMcpAction { id: "ap_1".into() }]);
        assert!(!mcp_pair_dialog::is_open(&ctx));

        // Second approval (irreversible) dismissed cleanly via Back (`mcp_pair_dialog::close`).
        state.mcp_approvals = vec![pending_approval(
            "ap_2",
            "MCP: Cursor",
            "playlist_delete",
            false,
        )];
        for i in 0_u32..4 {
            let (s, out) = step_at(13.0 + f64::from(i) * 0.2, phone, vec![], &state);
            assert!(out.is_empty());
            shapes = s;
        }
        assert!(mcp_pair_dialog::is_open(&ctx));
        assert!(text_center(&shapes, scr.mcp_action_playlist_delete).is_some());
        assert!(text_center(&shapes, scr.mcp_approval_irreversible).is_some());

        let mut back_out = Vec::new();
        assert!(mcp_pair_dialog::close(&ctx, &mut back_out));
        assert_eq!(back_out, [Command::DenyMcpAction { id: "ap_2".into() }]);
        let (_, dup_out) = step_at(13.8, phone, vec![], &state);
        assert!(dup_out.is_empty());
        assert!(!mcp_pair_dialog::is_open(&ctx));

        // Third approval denied immediately via the Deny button during cooldown.
        state.mcp_approvals = vec![pending_approval("ap_3", "MCP: Codex", "retag", true)];
        for i in 0_u32..4 {
            let (s, out) = step_at(14.0 + f64::from(i) * 0.2, phone, vec![], &state);
            assert!(out.is_empty());
            shapes = s;
        }
        assert!(text_center(&shapes, "Approve (2)").is_some());
        let deny_pos = text_center(&shapes, "Deny").expect("Deny button during cooldown");
        let (_, deny_out) = click_at(14.7, phone, deny_pos, &state);
        assert_eq!(deny_out, [Command::DenyMcpAction { id: "ap_3".into() }]);
        assert!(!mcp_pair_dialog::is_open(&ctx));
    }

    #[test]
    fn pairing_takes_precedence_over_approval_and_resets_cooldown() {
        let ctx = test_context();
        let mut state = ViewState::default();
        state.prefs.language = nikgob_core::i18n::LangPref::En;
        state.mcp_pair.push(pending("p1", "Claude Desktop", McpScope::Guest));
        state
            .mcp_approvals
            .push(pending_approval("ap_q", "MCP: Cursor", "trash", true));
        let scr = screens_in(Locale::En);
        let phone = vec2(392.0, 852.0);

        let step_at = |t: f64, events: Vec<Event>, st: &ViewState| {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, phone)),
                time: Some(t),
                events,
                ..Default::default()
            };
            let mut out = Vec::new();
            let mut rendered = ctx.run_ui(input, |ui| overlay_at(ui.ctx(), st, 10_000, &mut out));
            rendered.textures_delta.clear();
            (rendered.shapes, out)
        };

        let mut shapes = Vec::new();
        for i in 0_u32..4 {
            let (s, out) = step_at(1.0 + f64::from(i) * 0.2, vec![], &state);
            assert!(out.is_empty());
            shapes = s;
        }
        assert!(mcp_pair_dialog::is_open(&ctx));
        assert!(text_center(&shapes, scr.mcp_pair_title).is_some());
        assert!(text_center(&shapes, scr.mcp_approval_title).is_none());

        // Once pairing clears, the queued approval opens with a fresh cooldown.
        state.mcp_pair.clear();
        for i in 0_u32..4 {
            let (s, out) = step_at(5.0 + f64::from(i) * 0.2, vec![], &state);
            assert!(out.is_empty());
            shapes = s;
        }
        assert!(mcp_pair_dialog::is_open(&ctx));
        assert!(text_center(&shapes, scr.mcp_approval_title).is_some());
        assert!(text_center(&shapes, "Approve (2)").is_some());
    }
}
