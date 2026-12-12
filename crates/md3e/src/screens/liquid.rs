//! The controls of Liquid Glass's own layout: plain round buttons that
//! light up from within on glass, the round glass buttons of the top bar,
//! and the thin line sliders of the player.

use egui::{Color32, Id, Pos2, Rect, Response, Sense, Ui, pos2, vec2};

use crate::{
    Icon, Theme,
    components::{anim, paint::{self, Radii}, tooltip::tooltip},
    glass,
};

fn icon_button_shell(ui: &mut Ui, rect: Rect, id: Id) -> Response {
    let theme = Theme::get(ui.ctx());
    let r = ui.interact(rect, id, Sense::click());
    let hover = anim::fraction(ui.ctx(), id.with("hover"), f32::from(u8::from(r.hovered())), theme.motion.fast_effects);
    let press = anim::fraction(ui.ctx(), id.with("press"), f32::from(u8::from(r.is_pointer_button_down_on())), theme.motion.fast_effects);
    let k = 0.7 * hover + 0.5 * press;
    if k > 0.01 {
        // A soft glass-droplet halo under the pointer: a wide luminous
        // wash with the lit disc inside it (no glass on glass).
        let halo = Rect::from_center_size(rect.center(), rect.size() * (1.0 - 0.06 * press) + vec2(6.0, 6.0));
        paint::container(ui.painter(), halo, Radii::all(halo.height() * 0.5), glass::inner_fill(&theme, k * 0.45), egui::Stroke::NONE);
        let disc = Rect::from_center_size(rect.center(), rect.size() * (1.0 - 0.06 * press));
        paint::container(ui.painter(), disc, Radii::all(disc.height() * 0.5), glass::inner_fill(&theme, k), egui::Stroke::NONE);
    }
    r
}

/// A round button with no container: the icon in `color`, a soft fill of
/// light under the pointer and while pressed (no glass on glass).
#[allow(clippy::too_many_arguments)]
pub fn icon_button(ui: &mut Ui, rect: Rect, id: Id, icon: Icon, color: Color32, size: f32, filled: bool, tip: &str) -> Response {
    let r = icon_button_shell(ui, rect, id);
    icon.widget(filled, color, size)
        .paint_at(ui, Rect::from_center_size(rect.center(), vec2(size, size)));
    if tip.is_empty() { r } else { tooltip(r, tip, None) }
}

/// A round button with no container and no icon (e.g. while a loading
/// indicator sits in its centre): same droplet hover and press feel as
/// [`icon_button`].
pub fn icon_button_blank(ui: &mut Ui, rect: Rect, id: Id, tip: &str) -> Response {
    let r = icon_button_shell(ui, rect, id);
    if tip.is_empty() { r } else { tooltip(r, tip, None) }
}

/// A round button of its own glass (the top bar's ← and →): `enabled`
/// false dims its glyph and takes no clicks. A true crystal lens: the
/// capsule swells under the press, its glyph with it.
pub fn glass_button(ui: &mut Ui, rect: Rect, id: Id, icon: Icon, enabled: bool, tip: &str) -> Response {
    let theme = Theme::get(ui.ctx());
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let r = ui.interact(rect, id, sense);
    let touch = glass::Touch::of(ui, id, &r);
    glass::Glass::new(rect).touch(if enabled { touch } else { glass::Touch::default() }).paint(ui.painter());
    let c = glass::label(&theme);
    let color = if enabled { c } else { c.gamma_multiply(0.32) };
    let size = 19.0 * (1.0 + 0.08 * touch.press);
    icon.widget(false, color, size)
        .paint_at(ui, Rect::from_center_size(rect.center(), vec2(size, size)));
    if enabled && !tip.is_empty() { tooltip(r, tip, None) } else { r }
}

/// What a [`thin_slider`] did this frame.
pub struct Thin {
    /// The value under the pointer while it is held.
    pub held: Option<f32>,
    /// The value it was let go at (a click or the end of a drag).
    pub committed: Option<f32>,
}

/// A thin line slider (0..1) across `rect`: a hairline track that thickens
/// under the pointer into a crisp pearl thumb, morphing on drag into a
/// translucent crystal lozenge (zero nested GPU glass).
pub fn thin_slider(ui: &mut Ui, rect: Rect, id: Id, value: f32, fill: Color32, track: Color32) -> Thin {
    let ctx = ui.ctx().clone();
    let theme = Theme::get(&ctx);
    let r = ui.interact(rect.expand2(vec2(4.0, 8.0)), id, Sense::click_and_drag());
    let at = |p: Pos2| ((p.x - rect.left()) / rect.width().max(1.0)).clamp(0.0, 1.0);
    let held_key = id.with("held");
    let ignored_id = id.with("dismissing-press");
    let down = ctx.input(|i| i.pointer.any_down());
    let mut ignored = down && ctx.data(|d| d.get_temp::<bool>(ignored_id)).unwrap_or(false);
    if r.is_pointer_button_down_on() && crate::components::slider::press_dismisses(&ctx) {
        ignored = true;
    }
    if ignored {
        ctx.data_mut(|d| d.insert_temp(ignored_id, true));
    } else {
        ctx.data_mut(|d| d.remove::<bool>(ignored_id));
    }
    let mut held = None;
    if !ignored
        && (r.dragged() || r.is_pointer_button_down_on())
        && let Some(p) = r.interact_pointer_pos()
    {
        held = Some(at(p));
        ctx.data_mut(|d| d.insert_temp(held_key, at(p)));
    }
    let mut committed = None;
    let was_ignored = ctx.data(|d| d.get_temp::<bool>(ignored_id.with("last"))).unwrap_or(false);
    if (r.drag_stopped() || r.clicked()) && !ignored && !was_ignored {
        committed = r.interact_pointer_pos().map(at).or_else(|| ctx.data(|d| d.get_temp::<f32>(held_key)));
    }
    if r.drag_stopped() || r.clicked() || ignored {
        ctx.data_mut(|d| d.remove::<f32>(held_key));
    }
    ctx.data_mut(|d| d.insert_temp(ignored_id.with("last"), ignored));
    if !ignored && (held.is_some() || r.dragged() || r.is_pointer_button_down_on()) {
        crate::set_control_drag(&ctx);
    }

    let shown = held.or(committed).unwrap_or(value).clamp(0.0, 1.0);
    let lit = r.hovered() || held.is_some();
    let hover_k = anim::fraction(&ctx, id.with("lit"), f32::from(u8::from(lit)), theme.motion.fast_effects).clamp(0.0, 1.0);
    let drag_k = anim::fraction(&ctx, id.with("drag"), f32::from(u8::from(held.is_some())), theme.motion.fast_spatial);
    let dk = drag_k.clamp(0.0, 1.0);
    let scale = hover_k.max(dk);

    // 3.5 px hairline at rest -> 5.5 px under pointer or while dragging.
    let h = 3.5 + 2.0 * scale;
    let line = Rect::from_center_size(rect.center(), vec2(rect.width(), h));
    let painter = ui.painter();
    painter.rect_filled(line, h * 0.5, track);
    let x = line.left() + line.width() * shown;
    if shown > 0.0 {
        // At its exact place: whole pixels would make the end tick along.
        paint::container_smooth(painter, Rect::from_min_max(line.min, pos2(x.max(line.left() + h), line.max.y)), Radii::all(h * 0.5), fill, egui::Stroke::NONE);
    }
    if scale > 0.01 {
        // Hover: 10x10 pearl circle. Drag: smoothly morphs to 18x12 crystal lozenge.
        let stretch = drag_k.clamp(0.0, 1.15);
        let tw = (10.0 + 8.0 * stretch) * scale;
        let th = (10.0 + 2.0 * stretch) * scale;
        let tr = th * 0.5;
        let thumb = Rect::from_center_size(pos2(x, line.center().y), vec2(tw, th));
        let mut sh = crate::tokens::Elevation::Level1.shadow();
        sh.color = sh.color.gamma_multiply(scale);
        painter.add(sh.as_shape(thumb, egui::CornerRadius::same(tr.round().clamp(0.0, 255.0) as u8)));
        let crystal_a = if theme.dark { 0.86 } else { 0.94 };
        let body_a = (1.0 - (1.0 - crystal_a) * dk) * scale;
        let border = if theme.dark {
            Color32::WHITE.gamma_multiply((0.28 + 0.34 * dk) * scale)
        } else {
            Color32::BLACK.gamma_multiply((0.12 + 0.04 * dk) * scale)
        };
        paint::container_smooth(painter, thumb, Radii::all(tr), Color32::WHITE.gamma_multiply(body_a), egui::Stroke::new(0.75, border));
        if thumb.width() > tr * 1.4 + 2.0 {
            let rim_a = if theme.dark { 0.72 } else { 0.95 } * scale * (0.45 + 0.55 * dk);
            let inset = tr * 0.65;
            painter.add(egui::Shape::Path(egui::epaint::PathShape::line(
                vec![pos2(thumb.left() + inset, thumb.top() + 0.75), pos2(thumb.right() - inset, thumb.top() + 0.75)],
                egui::Stroke::new(1.0, Color32::WHITE.gamma_multiply(rim_a)),
            )));
        }
    }
    Thin { held, committed }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thin_slider_respects_press_dismisses() {
        let ctx = egui::Context::default();
        let mut time = 0.0;
        let card = Rect::from_min_size(pos2(500.0, 20.0), vec2(200.0, 100.0));
        let line = Rect::from_min_size(pos2(20.0, 20.0), vec2(400.0, 24.0));
        let mut frame = |events: Vec<egui::Event>, card_up: bool| -> (Option<f32>, Option<f32>) {
            time += 0.05;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0))),
                time: Some(time),
                events,
                ..Default::default()
            };
            let mut got = (None, None);
            let mut out = ctx.run_ui(input, |ui| {
                let o = thin_slider(ui, line, Id::new("s"), 0.5, Color32::WHITE, Color32::GRAY);
                got = (o.held, o.committed);
                if card_up {
                    crate::components::slider::note_dismissible(ui.ctx(), card);
                }
            });
            out.textures_delta.clear();
            got
        };
        let at = pos2(380.0, 32.0);
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let click = |frame: &mut dyn FnMut(Vec<egui::Event>, bool) -> (Option<f32>, Option<f32>), card: [bool; 4]| {
            vec![
                frame(vec![egui::Event::PointerMoved(at)], card[0]),
                frame(vec![button(true)], card[1]),
                frame(vec![button(false)], card[2]),
                frame(Vec::new(), card[3]),
            ]
        };
        frame(Vec::new(), false);
        let seen = click(&mut frame, [true, false, false, false]);
        assert!(seen.iter().all(|(h, c)| h.is_none() && c.is_none()), "{seen:?}");
        let seen = click(&mut frame, [false; 4]);
        assert!(seen.iter().any(|(_, c)| c.is_some()), "a plain click sets it: {seen:?}");
    }
}
