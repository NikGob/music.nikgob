//! Mobile MD3E bottom sheet confirming incoming local MCP / AI client
//! pairing requests ([`ViewState::mcp_pair`]).

use egui::{Context, Id, Rect, Sense, Stroke, Ui, vec2};
use nikgob_core::i18n::screens_in;
use nikgob_md3e::components::{BottomSheet, Button, Radii, Size, Style, paint};
use nikgob_md3e::screens::mcp_pair_dialog;
use nikgob_md3e::{Icon, Theme, TypeRole};
use nikgob_view::{Command, McpScope, PendingMcpClient, ViewState};

const SHEET_ID: &str = "phone-mcp-pair-sheet";
const BOTTOM_PAD: f32 = 16.0;
// Drag handle, top gap and bottom padding; BottomSheet adds the gesture inset itself.
const SHEET_CHROME: f32 = 28.0 + 8.0 + BOTTOM_PAD;

#[derive(Clone, Default)]
struct SheetState {
    active_id: Option<String>,
    answered_id: Option<String>,
    scope: McpScope,
    last_shown: Option<PendingMcpClient>,
    body_h: f32,
}

fn state_key() -> Id {
    Id::new("phone-mcp-pair-state")
}

/// Renders the MD3E bottom-sheet approval prompt whenever a local MCP client
/// awaits confirmation in [`ViewState::mcp_pair`].
pub(crate) fn overlay(ctx: &Context, state: &ViewState, out: &mut Vec<Command>) {
    overlay_at(ctx, state, mcp_pair_dialog::wall_ms(), out);
}

fn overlay_at(ctx: &Context, state: &ViewState, now_ms: i64, out: &mut Vec<Command>) {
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
        return;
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
            header(ui, scr.mcp_pair_title);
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
}

fn header(ui: &mut Ui, title: &str) {
    let s = Theme::get(ui.ctx()).scheme;
    ui.vertical_centered(|ui| {
        let (badge, _) = ui.allocate_exact_size(vec2(52.0, 52.0), Sense::hover());
        paint::container(
            ui.painter(),
            badge,
            Radii([18.0, 18.0, 10.0, 18.0]),
            s.primary_container,
            Stroke::NONE,
        );
        Icon::AutoAwesome
            .widget(false, s.on_primary_container, 28.0)
            .paint_at(ui, Rect::from_center_size(badge.center(), vec2(28.0, 28.0)));
        ui.add_space(10.0);
        ui.add(
            egui::Label::new(TypeRole::HeadlineSmall.emphasized().rich_para(title, s.on_surface))
                .wrap(),
        );
    });
    ui.add_space(12.0);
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

    fn text_center(shapes: &[egui::epaint::ClippedShape], label: &str) -> Option<Pos2> {
        shapes.iter().find_map(|s| {
            let egui::Shape::Text(t) = &s.shape else { return None };
            (t.galley.text() == label).then(|| t.galley.rect.translate(t.pos.to_vec2()).center())
        })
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
}
