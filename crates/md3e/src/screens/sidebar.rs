//! Liquid Glass's sidebar: a floating glass panel in place of the rail. In
//! its expanded state its head holds the collapse button and a compact add
//! button, the sections are rows of an icon and a name, the playlists follow
//! under their own heading, and Настройки sits at the bottom. Collapsed (or
//! when the rail is compact / below Large), it shrinks smoothly into a
//! matching compact Liquid Glass icon rail inside the same panel. What is
//! chosen is carried by a luminous frosted pill that glides from row to row on
//! a spring, its icon in the accent (no glass on glass).

use egui::{Color32, Id, Rect, Response, Sense, Ui, UiBuilder, pos2, vec2};
use nikgob_view::{Cover, PlaylistId, ViewState};

use super::liquid;
use crate::{
    Icon, Theme, TypeRole,
    components::{
        anim,
        paint::{self, Radii},
        text_line, text_plain,
    },
    glass,
};

/// One section's row.
pub struct Item<'a> {
    pub icon: Icon,
    pub label: &'a str,
    pub badge: u32,
}

/// What was used this frame.
#[derive(Default)]
pub struct Out {
    /// A section's row (its index among the items; the last is the bottom one).
    pub picked: Option<usize>,
    pub playlist: Option<PlaylistId>,
    /// The add button, to anchor its menu.
    pub add: Option<Response>,
    /// The collapse/expand button in the head was clicked.
    pub toggle_expand: bool,
}

/// The panel's corner, and the inset of what sits in it (rows get the
/// concentric corner).
pub const RADIUS: f32 = 26.0;
/// Slot width of the compact Liquid Glass icon rail.
pub const COLLAPSED_WIDTH: f32 = 80.0;
/// Slot width of the expanded Liquid Glass sidebar.
pub const EXPANDED_WIDTH: f32 = 256.0;

const INSET: f32 = 10.0;
/// Top padding inside the panel so head buttons (`34×34`) centre at `y = 35`
/// (`10` panel top inset + `8` head top + `17` half button = `35`), aligned
/// with the top bar's history buttons and search capsule.
const HEAD_TOP: f32 = 8.0;
const HEAD_BTN: f32 = 34.0;
const ROW_H: f32 = 36.0;
const COMPACT_ROW_H: f32 = 42.0;
const LIST_ROW_H: f32 = 34.0;

/// The sidebar slot width at an expansion fraction (`0.0` = compact icon rail,
/// `1.0` = expanded sidebar).
pub fn width(expansion: f32) -> f32 {
    COLLAPSED_WIDTH + (EXPANDED_WIDTH - COLLAPSED_WIDTH) * expansion.clamp(0.0, 1.0)
}

/// The panel's rect in its slot of the window's left edge.
pub fn panel(slot: Rect) -> Rect {
    Rect::from_min_max(slot.min + vec2(10.0, 10.0), slot.max - vec2(6.0, 10.0))
}

/// Draws the sidebar over `slot`: `items` with the last one at the bottom,
/// `selected` among them, `playlist` the one on screen. Adapts smoothly
/// between the compact icon rail (`expansion = 0.0`) and the expanded sidebar
/// (`expansion = 1.0`).
#[allow(clippy::too_many_arguments)]
pub fn show(
    ui: &mut Ui,
    slot: Rect,
    expansion: f32,
    can_toggle: bool,
    expanded_target: bool,
    items: &[Item<'_>],
    selected: Option<usize>,
    playlist: Option<PlaylistId>,
    state: &ViewState,
) -> Out {
    let ctx = ui.ctx().clone();
    let theme = Theme::get(&ctx);
    let k = expansion.clamp(0.0, 1.0);
    let mut out = Out::default();
    let panel = panel(slot);
    // The glass, its shadow past the slot onto the page.
    let mut painter = ui.painter().clone();
    painter.set_clip_rect(glass::shadow_extent(panel).intersect(ctx.content_rect()));
    glass::Glass::new(panel).squircle(RADIUS).large(true).paint(&painter);

    glass::with_glass_scope(&ctx, || {
        let mut ui = ui.new_child(UiBuilder::new().max_rect(panel).id_salt("liquid-sidebar"));
        ui.set_clip_rect(panel);
        let label = glass::label(&theme);
        let id = Id::new("liquid-sidebar");
        let row_w = (panel.width() - 2.0 * INSET).max(HEAD_BTN);
        let head_top = panel.top() + HEAD_TOP;

        // Head: collapse/expand toggle and compact add button. Side by side on
        // the y = 35 axis when expanded; stacked smoothly on the vertical
        // centre line in compact mode so they never collide.
        let pages = nikgob_core::i18n::pages();
        let center_x = panel.center().x - HEAD_BTN * 0.5;
        let y_stack = if can_toggle {
            1.0 - ((row_w - 84.0) / 28.0).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let x_center = 1.0 - ((row_w - 44.0) / 36.0).clamp(0.0, 1.0);
        if can_toggle {
            let toggle_x = (panel.left() + INSET) + (center_x - (panel.left() + INSET)) * x_center;
            let toggle = Rect::from_min_size(pos2(toggle_x, head_top), vec2(HEAD_BTN, HEAD_BTN));
            let (icon, tip) = if expanded_target {
                (Icon::ChevronLeft, pages.collapse_menu)
            } else {
                (Icon::ChevronRight, pages.expand_menu)
            };
            if liquid::icon_button(
                &mut ui,
                toggle,
                id.with("collapse"),
                icon,
                glass::label_variant(&theme),
                22.0,
                false,
                tip,
            )
            .clicked()
            {
                out.toggle_expand = true;
            }
        }
        let add_right_x = panel.right() - INSET - HEAD_BTN;
        let add_x = add_right_x + (center_x - add_right_x) * x_center;
        let add_y = head_top + (HEAD_BTN + 8.0) * y_stack;
        let add = Rect::from_min_size(pos2(add_x, add_y), vec2(HEAD_BTN, HEAD_BTN));
        let add_r = ui.interact(add, id.with("add"), Sense::click());
        let hover = anim::fraction(&ctx, id.with("add-hover"), f32::from(u8::from(add_r.hovered())), theme.motion.fast_effects);
        paint::container(
            ui.painter(),
            add,
            Radii::all(HEAD_BTN * 0.5),
            glass::inner_fill(&theme, 0.9 + 0.6 * hover),
            egui::Stroke::new(0.5, glass::label_variant(&theme).gamma_multiply(0.18)),
        );
        Icon::Add.widget(false, label, 22.0).paint_at(&ui, Rect::from_center_size(add.center(), vec2(22.0, 22.0)));
        out.add = Some(crate::components::tooltip::tooltip(add_r, nikgob_core::i18n::common().add, None));

        let head_bottom = add.bottom();
        let row_h = COMPACT_ROW_H + (ROW_H - COMPACT_ROW_H) * k;
        let row_gap = 6.0 + (2.0 - 6.0) * k;

        // Sections. The rows' rects are known before they are drawn, so the
        // active pill can glide between them on a spring.
        let (top, bottom) = items.split_at(items.len().saturating_sub(1));
        let bottom_y = panel.bottom() - INSET - row_h;
        let section_rect = |i: usize| {
            let y = if i < top.len() { head_bottom + 12.0 + i as f32 * (row_h + row_gap) } else { bottom_y };
            Rect::from_min_size(pos2(panel.left() + INSET, y), vec2(row_w, row_h))
        };

        // The active section's pill: it springs from the row it left to the row
        // chosen now, glowing softly out while a playlist takes the selection.
        let pill_target = playlist.is_none().then(|| selected.filter(|&i| i < items.len())).flatten().map(section_rect);
        let pill_alpha = anim::fraction(&ctx, id.with("pill-a"), f32::from(u8::from(pill_target.is_some())), theme.motion.fast_effects);
        if pill_alpha > 0.01 {
            let target_y = pill_target.map_or_else(
                || anim::peek_f32(&ctx, id.with("pill-y")).unwrap_or(head_bottom + 12.0),
                |r| r.top(),
            );
            let pill_y = anim::f32(&ctx, id.with("pill-y"), target_y, theme.motion.default_spatial);
            pill_paint(&mut ui, &theme, Rect::from_min_size(pos2(panel.left() + INSET, pill_y), vec2(row_w, row_h)), pill_alpha);
        }

        let mut y = head_bottom + 12.0;
        for (i, item) in top.iter().enumerate() {
            let rect = section_rect(i);
            if row(&mut ui, rect, id.with(("row", i)), Glyph::Icon(item.icon), item.label, item.badge, selected == Some(i), false, k).clicked() {
                out.picked = Some(i);
            }
            y += row_h + row_gap;
        }

        // The bottom section (Настройки).
        if let Some(item) = bottom.first() {
            let i = top.len();
            let rect = section_rect(i);
            if row(&mut ui, rect, id.with(("row", i)), Glyph::Icon(item.icon), item.label, item.badge, selected == Some(i), false, k).clicked() {
                out.picked = Some(i);
            }
        }

        // The playlists, scrolling between the sections and the bottom row
        // once the sidebar opens wide enough for their labels.
        let lists_alpha = ((k - 0.35) / 0.45).clamp(0.0, 1.0);
        let lists = &state.library.playlists;
        if lists_alpha > 0.01 && !lists.is_empty() {
            y += 14.0;
            // A delicate translucent separator above the heading.
            ui.painter().line_segment(
                [pos2(panel.left() + INSET, y + 4.0), pos2(panel.right() - INSET, y + 4.0)],
                egui::Stroke::new(0.5, glass::label_variant(&theme).gamma_multiply(0.20 * lists_alpha)),
            );
            y += 12.0;
            let heading_color = glass::label_variant(&theme).gamma_multiply(lists_alpha);
            let heading = text_line(ui.painter(), nikgob_core::i18n::library().tab_playlists, TypeRole::LabelMedium.style(), heading_color, row_w);
            ui.painter().galley(pos2(panel.left() + INSET + 12.0, y), heading, heading_color);
            y += 24.0;
            let area = Rect::from_min_max(pos2(panel.left() + INSET, y), pos2(panel.right() - INSET, bottom_y - 8.0));
            if area.height() > LIST_ROW_H {
                let mut aui = ui.new_child(UiBuilder::new().max_rect(area).id_salt("liquid-sidebar-lists"));
                aui.set_clip_rect(area.intersect(panel));
                aui.multiply_opacity(lists_alpha);
                let mut scroll = egui::ScrollArea::vertical()
                    .id_salt("liquid-sidebar-lists")
                    .auto_shrink([false, false]);
                if !crate::is_phone(&ctx) {
                    use egui::containers::scroll_area::ScrollSource;
                    scroll = scroll.scroll_source(ScrollSource::MOUSE_WHEEL | ScrollSource::SCROLL_BAR);
                }
                scroll.show(&mut aui, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    for p in lists.iter() {
                        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), LIST_ROW_H), Sense::hover());
                        if !ui.is_rect_visible(rect) {
                            continue;
                        }
                        let cover = p.cover.as_ref().or(p.covers.first());
                        if row(ui, rect, id.with(("list", p.id)), Glyph::Cover(cover), &p.name, 0, playlist == Some(p.id), true, 1.0).clicked() {
                            out.playlist = Some(p.id);
                        }
                    }
                });
            }
        }
    });
    out
}

enum Glyph<'a> {
    Icon(Icon),
    Cover(Option<&'a Cover>),
}

/// The active row's pill: a luminous translucent frosted-white capsule
/// with a crisp crystalline top-highlight rim.
fn pill_paint(ui: &mut Ui, theme: &Theme, rect: Rect, alpha: f32) {
    let radius = glass::concentric(RADIUS, INSET, 8.0).min(rect.height() * 0.5);
    let fill = if theme.dark {
        Color32::WHITE.gamma_multiply(0.14 * alpha)
    } else {
        crate::lerp_color(theme.scheme.surface_container_highest, Color32::WHITE, 0.45).gamma_multiply(alpha)
    };
    paint::container(ui.painter(), rect, Radii::all(radius), fill, egui::Stroke::NONE);
    let rim = Color32::WHITE.gamma_multiply(if theme.dark { 0.30 } else { 0.85 } * alpha);
    let inset = (radius * 0.7).min(rect.width() * 0.25);
    if rect.width() > 2.0 * inset + 8.0 {
        ui.painter().line_segment(
            [pos2(rect.left() + inset, rect.top() + 0.5), pos2(rect.right() - inset, rect.top() + 0.5)],
            egui::Stroke::new(1.0, rim),
        );
    }
}

/// One row: its glyph, its name, a count at the end; lit under the pointer,
/// carried by the gliding pill while chosen (`lit` false when the pill
/// above already holds the selection).
#[allow(clippy::too_many_arguments)]
fn row(ui: &mut Ui, rect: Rect, id: Id, glyph: Glyph<'_>, text: &str, badge: u32, chosen: bool, lit: bool, expansion: f32) -> Response {
    let ctx = ui.ctx().clone();
    let theme = Theme::get(&ctx);
    let r = ui.interact(rect, id, Sense::click());
    let hover = anim::fraction(&ctx, id.with("hover"), f32::from(u8::from(r.hovered())), theme.motion.fast_effects);
    let sel = anim::fraction(&ctx, id.with("sel"), f32::from(u8::from(chosen)), theme.motion.fast_effects);
    let press = 0.3 * f32::from(u8::from(r.is_pointer_button_down_on()));
    let strength = if lit { (0.55 * hover).max(sel) + press } else { 0.55 * hover + press };
    if strength > 0.01 {
        let radius = glass::concentric(RADIUS, INSET, 8.0).min(rect.height() * 0.5);
        paint::container(ui.painter(), rect, Radii::all(radius), glass::inner_fill(&theme, strength), egui::Stroke::NONE);
    }
    let label = glass::label(&theme);
    let text_alpha = ((expansion - 0.15) / 0.55).clamp(0.0, 1.0);
    let (x, icon_cx) = match glyph {
        Glyph::Icon(icon) => {
            let color = if chosen { glass::accent(&theme) } else { label };
            let glyph_size = 22.0 + (20.0 - 22.0) * expansion;
            let compact_cx = rect.center().x;
            let icon_cx = compact_cx + ((rect.left() + 22.0) - compact_cx) * expansion;
            icon.widget(chosen, color, glyph_size)
                .paint_at(ui, Rect::from_center_size(pos2(icon_cx, rect.center().y), vec2(glyph_size, glyph_size)));
            (rect.left() + 44.0, icon_cx)
        }
        Glyph::Cover(cover) => {
            let c = Rect::from_center_size(pos2(rect.left() + 24.0, rect.center().y), vec2(24.0, 24.0));
            super::common::cover(ui, cover, c, 6.0);
            ui.painter().rect_stroke(
                c,
                6.0,
                egui::Stroke::new(0.5, glass::label_variant(&theme).gamma_multiply(0.18)),
                egui::StrokeKind::Inside,
            );
            (rect.left() + 46.0, rect.left() + 24.0)
        }
    };
    let mut right = rect.right() - 12.0;
    if badge > 0 {
        // The palette's accent fill holds 4.5:1 under white digits; the raw
        // accent does not.
        let (badge_fill, badge_ink) =
            glass::surface::palette(&theme).map_or((theme.scheme.primary, theme.scheme.on_primary), |p| (p.accent_fill, p.on_accent_fill));
        let g = text_plain(ui.painter(), &badge.to_string(), TypeRole::LabelSmall.style(), badge_ink);
        if expansion < 0.5 {
            let w = (g.size().x + 8.0).max(16.0);
            let pill = Rect::from_center_size(pos2(icon_cx + 11.0, rect.center().y - 10.0), vec2(w, 16.0));
            paint::container(ui.painter(), pill, Radii::all(8.0), badge_fill, egui::Stroke::NONE);
            ui.painter().galley(pill.center() - g.size() * 0.5, g, badge_ink);
        } else {
            let w = (g.size().x + 12.0).max(20.0);
            let pill = Rect::from_center_size(pos2(right - w * 0.5, rect.center().y), vec2(w, 18.0));
            paint::container(ui.painter(), pill, Radii::all(9.0), badge_fill, egui::Stroke::NONE);
            ui.painter().galley(pill.center() - g.size() * 0.5, g, badge_ink);
            right = pill.left() - 8.0;
        }
    }
    if text_alpha > 0.01 && right > x + 4.0 {
        // The chosen row's label is emphasized, Apple's bold hierarchy.
        let style = if chosen { TypeRole::LabelLarge.emphasized() } else { TypeRole::LabelLarge.style() };
        let color = label.gamma_multiply(text_alpha);
        let g = text_line(ui.painter(), text, style, color, (right - x).max(1.0));
        ui.painter().with_clip_rect(rect).galley(pos2(x, rect.center().y - g.size().y * 0.5), g, color);
    }
    if expansion < 0.5 {
        crate::components::tooltip::tooltip(r, text, None)
    } else {
        r
    }
}
