//! Navigation rail: collapsed (96, indicator 56×32 with the label under the
//! icon) and expanded (icon and label in a row), morphing between the two
//! on a default spatial spring. A FAB / extended FAB sits on top.

use egui::{Color32, Id, Rect, Response, Sense, Stroke, Ui, pos2, vec2};

use super::{anim, paint, paint::Radii};
use crate::{
    Icon, Theme, TypeRole,
    tokens::{Elevation, shape, state},
};

pub const COLLAPSED_WIDTH: f32 = 96.0;
pub const EXPANDED_WIDTH: f32 = 256.0;

pub struct RailItem<'a> {
    pub icon: Icon,
    pub label: &'a str,
    pub badge: Option<u32>,
}

#[derive(Default)]
pub struct RailOutput {
    pub clicked: Option<usize>,
    pub bottom_clicked: Option<usize>,
    pub fab: Option<Response>,
}

pub struct NavRail<'a> {
    pub id: Id,
    /// 0 = collapsed, 1 = expanded (already animated by the caller).
    pub expansion: f32,
    pub fab: Option<(Icon, &'a str)>,
    /// The caller draws the FAB itself (its own menu's button, over the
    /// same spot): the rail keeps its room and answers its clicks only.
    pub fab_drawn: bool,
    pub items: &'a [RailItem<'a>],
    pub bottom: &'a [RailItem<'a>],
    pub selected: Option<usize>,
    pub bottom_selected: Option<usize>,
}

/// The rail width at an expansion fraction.
pub fn width(expansion: f32) -> f32 {
    COLLAPSED_WIDTH + (EXPANDED_WIDTH - COLLAPSED_WIDTH) * expansion
}

struct ItemGeometry {
    collapsed: Rect,
    expanded: Rect,
    indicator: Rect,
    hit: Rect,
}

fn item_geometry(origin: egui::Pos2, label_width: f32, k: f32) -> ItemGeometry {
    let center = origin + vec2(COLLAPSED_WIDTH * 0.5, 16.0);
    let collapsed = Rect::from_center_size(center, vec2(56.0, 32.0));
    // Include the label 4 dp below the pill, but leave the rail gutters inert.
    let collapsed_hit = Rect::from_center_size(center + vec2(0.0, 12.0), vec2(72.0, 56.0));
    let expanded = Rect::from_min_size(
        origin + vec2(12.0, 0.0),
        vec2(16.0 + 24.0 + 12.0 + label_width + 20.0, 56.0),
    );
    ItemGeometry {
        collapsed,
        expanded,
        indicator: lerp_rect(collapsed, expanded, k),
        hit: lerp_rect(collapsed_hit, expanded, k),
    }
}

fn item_step(k: f32) -> f32 {
    76.0 - 16.0 * k
}

impl NavRail<'_> {
    pub fn show(self, ui: &mut Ui) -> RailOutput {
        let ctx = ui.ctx().clone();
        let theme = Theme::get(&ctx);
        let s = theme.scheme;
        let k = self.expansion.clamp(0.0, 1.0);
        let full = ui.max_rect();
        let glass = theme.glass.is_some();
        let sea_glass = crate::glass::sea(&ctx);
        if glass {
            let island = Rect::from_min_max(full.min + vec2(8.0, 6.0), full.max - vec2(6.0, 8.0));
            // Its shadow falls past the rail's own clip, onto the page.
            let mut painter = ui.painter().clone();
            painter.set_clip_rect(crate::glass::shadow_extent(island).intersect(ctx.content_rect()));
            crate::glass::Glass::new(island).squircle(28.0).large(true).paint(&painter);
        }
        let rail_tok = crate::glass::surface::rail(&theme);
        let (sel_fill, sel_stroke, sel_content, idle_content, sel_label) = if let Some(rt) = rail_tok {
            (rt.active_fill, rt.active_stroke, rt.active_fg, rt.inactive_fg, rt.active_fg)
        } else {
            (s.secondary_container, Stroke::NONE, s.on_secondary_container, s.on_surface_variant, s.secondary)
        };

        let render = |ui: &mut Ui| -> RailOutput {
            let mut out = RailOutput::default();
            let mut y = full.top() + if sea_glass { 60.0 } else { 44.0 };

            if let Some((icon, label)) = self.fab {
                let (fab_fill, fab_stroke, fab_fg) = rail_tok.map_or(
                    (s.primary_container, Stroke::NONE, s.on_primary_container),
                    |rt| (rt.fab_fill, rt.fab_stroke, rt.fab_fg),
                );
                let w_c = 56.0;
                let label_galley = (k > 0.0).then(|| rail_label(ui, label, TypeRole::LabelLarge));
                let w_e = 16.0 + 24.0 + 8.0 + label_galley.as_ref().map_or(0.0, |g| g.size().x) + 16.0;
                let w = w_c + (w_e - w_c) * k;
                // Expanded, its left edge and icon line up with the indicators'.
                let x = full.left() + 20.0 + (12.0 - 20.0) * k;
                let rect = Rect::from_min_size(pos2(x, y), vec2(w, 56.0));
                let id = self.id.with("fab");
                let r = ui.interact(rect, id, Sense::click());
                let hovered = r.hovered();
                let pressed = r.is_pointer_button_down_on();
                let elevation = if hovered { Elevation::Level4 } else { Elevation::Level3 };
                let radii = Radii::all(shape::LARGE);
                let paint_fab = !self.fab_drawn;
                if paint_fab {
                    if rail_tok.is_none() {
                        paint::shadow(ui.painter(), rect, radii, elevation);
                    }
                    paint::container(ui.painter(), rect, radii, fab_fill, fab_stroke);
                }
                let layer = anim::fraction(
                    ui.ctx(),
                    id.with("l"),
                    if pressed {
                        state::PRESSED
                    } else if hovered {
                        state::HOVER
                    } else {
                        0.0
                    },
                    theme.motion.fast_effects,
                );
                if paint_fab {
                    paint::state_layer(ui.painter(), rect, radii, fab_fg, layer);
                }
                let icon_x = rect.left() + 16.0 + (rect.width() - 32.0 - 24.0) * 0.5 * (1.0 - k);
                if paint_fab {
                    icon.widget(false, fab_fg, 24.0).paint_at(
                        ui,
                        Rect::from_min_size(pos2(icon_x, rect.center().y - 12.0), vec2(24.0, 24.0)),
                    );
                }
                if paint_fab && k > 0.05 && let Some(label_galley) = label_galley {
                    let painter = ui.painter().with_clip_rect(rect);
                    painter.galley(
                        pos2(rect.left() + 48.0, rect.center().y - label_galley.size().y * 0.5),
                        label_galley,
                        fab_fg.gamma_multiply(k),
                    );
                }
                y = rect.bottom() + 40.0;
                out.fab = Some(r.on_hover_text(label));
            }

            let draw = |ui: &mut Ui, items: &[RailItem<'_>], selected: Option<usize>, y: &mut f32, group: &str| {
                let mut clicked = None;
                for (i, item) in items.iter().enumerate() {
                    let expanded = (k > 0.0).then(|| rail_label(ui, item.label, TypeRole::LabelLarge));
                    let label_w = expanded.as_ref().map_or(0.0, |g| g.size().x);
                    let ItemGeometry { collapsed: ind_c, expanded: ind_e, indicator: ind, hit } =
                        item_geometry(pos2(full.left(), *y), label_w, k);
                    let id = self.id.with((group, i));
                    let resp = ui.interact(hit, id, Sense::click());
                    // egui also considers nearby widgets in the empty margins.
                    let hovered = resp.hover_pos().is_some_and(|p| hit.contains(p));
                    let is_sel = selected == Some(i);
                    let sel_k = anim::fraction(
                        ui.ctx(),
                        id.with("sel"),
                        if is_sel { 1.0 } else { 0.0 },
                        theme.motion.fast_spatial,
                    );
                    if sel_k > 0.001 {
                        // Keep spring overshoot inside the indicator.
                        let ak = sel_k.clamp(0.0, 1.0);
                        let grown = Rect::from_center_size(ind.center(), vec2(ind.width() * ak, ind.height()));
                        let stroke = if sel_stroke.is_empty() {
                            Stroke::NONE
                        } else {
                            Stroke::new(sel_stroke.width, sel_stroke.color.gamma_multiply(ak))
                        };
                        paint::container(
                            ui.painter(),
                            grown,
                            Radii::all(shape::FULL),
                            sel_fill.gamma_multiply(ak),
                            stroke,
                        );
                    }
                    let content = if is_sel { sel_content } else { idle_content };
                    let layer = anim::fraction(
                        ui.ctx(),
                        id.with("l"),
                        if hovered && resp.is_pointer_button_down_on() {
                            state::PRESSED
                        } else if hovered {
                            state::HOVER
                        } else {
                            0.0
                        },
                        theme.motion.fast_effects,
                    );
                    paint::state_layer(ui.painter(), ind, Radii::all(shape::FULL), content, layer);

                    let icon_c = ind_c.center();
                    let icon_e = pos2(ind_e.left() + 16.0 + 12.0, ind_e.center().y);
                    let icon_pos = icon_c + (icon_e - icon_c) * k;
                    item.icon.widget(is_sel, content, 24.0).paint_at(
                        ui,
                        Rect::from_center_size(icon_pos, vec2(24.0, 24.0)),
                    );
                    if let Some(n) = item.badge.filter(|&n| n > 0) {
                        badge(ui, icon_pos + vec2(6.0, -12.0), n, &s);
                    }
                    let label_color = if is_sel { sel_label } else { idle_content };
                    if k < 0.95 {
                        let g = rail_label(ui, item.label, TypeRole::LabelMedium);
                        let at = pos2(ind_c.center().x - g.size().x * 0.5, ind_c.bottom() + 4.0);
                        ui.painter().galley(at, g, label_color.gamma_multiply(1.0 - k));
                    }
                    if k > 0.05 && let Some(g) = expanded {
                        let at = pos2(ind_e.left() + 52.0, ind_e.center().y - g.size().y * 0.5);
                        ui.painter().with_clip_rect(ind_e).galley(at, g, content.gamma_multiply(k));
                    }
                    if resp.clicked() && resp.interact_pointer_pos().is_none_or(|p| hit.contains(p)) {
                        clicked = Some(i);
                    }
                    if k < 0.5 && hovered {
                        resp.on_hover_text(item.label);
                    }
                    *y += item_step(k);
                }
                clicked
            };

            out.clicked = draw(ui, self.items, self.selected, &mut y, "item");
            // Keep the last destination anchored even when several share the bottom group.
            let bottom_h = 84.0 + self.bottom.len().saturating_sub(1) as f32 * item_step(k);
            let mut by = (full.bottom() - bottom_h).max(y);
            out.bottom_clicked = draw(ui, self.bottom, self.bottom_selected, &mut by, "bottom");
            out
        };

        if glass {
            crate::glass::with_glass_scope(&ctx, || render(ui))
        } else {
            render(ui)
        }
    }
}

fn rail_label(ui: &Ui, text: &str, role: TypeRole) -> std::sync::Arc<egui::Galley> {
    let job = egui::text::LayoutJob::simple_singleline(text.to_owned(), role.font_id(), Color32::PLACEHOLDER);
    crate::typography::layout(ui.painter(), job)
}

fn lerp_rect(a: Rect, b: Rect, t: f32) -> Rect {
    Rect::from_min_max(a.min + (b.min - a.min) * t, a.max + (b.max - a.max) * t)
}

/// The large badge (16 tall, error colours) with a count.
pub fn badge(ui: &Ui, left_center: egui::Pos2, n: u32, s: &crate::ColorScheme) {
    let theme = Theme::get(ui.ctx());
    let (bg, fg) = crate::glass::surface::palette(&theme)
        .map_or((s.error, s.on_error), |p| (p.accent_fill, p.on_accent_fill));
    let text = if n > 999 { "999+".to_owned() } else { n.to_string() };
    let galley = rail_label(ui, &text, TypeRole::LabelSmall);
    let w = (galley.size().x + 8.0).max(16.0);
    let rect = Rect::from_min_size(pos2(left_center.x, left_center.y - 8.0), vec2(w, 16.0));
    paint::container(ui.painter(), rect, Radii::all(shape::FULL), bg, Stroke::NONE);
    ui.painter().galley(
        rect.center() - galley.size() * 0.5,
        galley,
        fg,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collapsed_target_wraps_pill_and_label_inside_rail() {
        let origin = pos2(10.0, 40.0);
        let item = item_geometry(origin, 0.0, 0.0);
        let rail = Rect::from_min_size(origin, vec2(COLLAPSED_WIDTH, item_step(0.0)));
        assert_eq!(item.indicator.size(), vec2(56.0, 32.0));
        assert_eq!(item.indicator.center(), origin + vec2(48.0, 16.0));
        assert_eq!(item.hit.size(), vec2(72.0, 56.0));
        assert_eq!(item.hit.left() - rail.left(), 12.0);
        assert_eq!(rail.right() - item.hit.right(), 12.0);
        assert!(item.hit.contains_rect(item.indicator));
        let label = Rect::from_min_size(origin + vec2(14.0, 36.0), vec2(68.0, 16.0));
        assert!(item.hit.contains_rect(label));
    }

    #[test]
    fn indicator_and_hit_interpolate_to_expanded_pill_without_overlap() {
        let origin = pos2(8.0, 20.0);
        for step in 0..=16 {
            let k = step as f32 / 16.0;
            let item = item_geometry(origin, 80.0, k);
            assert_eq!(item.indicator.min, origin + vec2(20.0 - 8.0 * k, 0.0));
            assert_eq!(item.indicator.size(), vec2(56.0 + 96.0 * k, 32.0 + 24.0 * k));
            assert_eq!(item.hit.size(), vec2(72.0 + 80.0 * k, 56.0));
            assert!(item.hit.contains_rect(item.indicator));
            assert!(item.hit.right() < origin.x + width(k));
            let next = item_geometry(origin + vec2(0.0, item_step(k)), 60.0, k);
            assert!(!item.hit.intersects(next.hit));
            assert_eq!(next.hit.top() - item.hit.bottom(), 20.0 - 16.0 * k);
        }
        let expanded = item_geometry(origin, 80.0, 1.0);
        assert_eq!(expanded.hit, expanded.indicator);
        assert_eq!(expanded.hit, Rect::from_min_size(origin + vec2(12.0, 0.0), vec2(152.0, 56.0)));
    }
}
