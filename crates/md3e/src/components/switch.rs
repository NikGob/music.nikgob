//! Switch: 52x32 track, handle 16 (off) / 24 (on or with icon) / 28 (pressed),
//! position and size on a fast spatial spring, colours on fast effects.

use egui::{
    Color32, Id, Rect, Response, Sense, Stroke, Ui, Vec2, Widget, WidgetInfo, WidgetType, pos2,
    vec2,
};

use super::{anim, button::hit_rect, common, paint, paint::Radii};
use crate::{
    Icon, Theme,
    tokens::{shape, state},
};

pub const TRACK_WIDTH: f32 = 52.0;
pub const TRACK_HEIGHT: f32 = 32.0;
const ICON: f32 = 16.0;

/// A switch bound to a `bool`.
#[must_use = "add it with ui.add(Switch::new(&mut on))"]
pub struct Switch<'a> {
    on: &'a mut bool,
    icon: bool,
    enabled: bool,
    label: Option<String>,
    id_salt: Option<Id>,
}

impl<'a> Switch<'a> {
    pub fn new(on: &'a mut bool) -> Self {
        Self {
            on,
            icon: false,
            enabled: true,
            label: None,
            id_salt: None,
        }
    }

    /// Show a check (on) / cross (off) inside the handle.
    pub fn with_icon(mut self, icon: bool) -> Self {
        self.icon = icon;
        self
    }

    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// Accessible name.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub fn id_salt(mut self, salt: impl egui::AsId) -> Self {
        self.id_salt = Some(Id::new(salt));
        self
    }
}

impl Widget for Switch<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        // The id before the allocation: afterwards `next_auto_id` is the
        // next widget's, whose rect would replace this button's hit area.
        let id = self
            .id_salt
            .map_or_else(|| ui.next_auto_id(), |s| ui.id().with(s));
        let (visual, _) = ui.allocate_exact_size(vec2(TRACK_WIDTH, TRACK_HEIGHT), Sense::hover());
        let sense = if self.enabled {
            Sense::click()
        } else {
            Sense::hover()
        };
        let mut response = ui.interact(hit_rect(visual), id, sense);
        if self.enabled && response.clicked() {
            *self.on = !*self.on;
            response.mark_changed();
        }
        let on = *self.on;

        if ui.is_rect_visible(visual) {
            paint_switch(ui, id, visual, &response, on, self.icon, self.enabled);
        }
        let label = self.label.unwrap_or_default();
        let enabled = self.enabled;
        response.widget_info(|| WidgetInfo::selected(WidgetType::Checkbox, enabled, on, &label));
        response
    }
}

fn paint_switch(ui: &Ui, id: Id, rect: Rect, r: &Response, on: bool, icon: bool, enabled: bool) {
    let ctx = ui.ctx();
    let theme = Theme::get(ctx);
    let (s, motion) = (&theme.scheme, theme.motion);
    let pressed = enabled && r.is_pointer_button_down_on();
    let hovered = enabled && !crate::suppress_hover(ctx) && r.hovered();
    let focused = enabled && common::focused(r);

    let glass_sw = crate::glass::surface::switch(&theme, crate::glass::in_glass(ctx));
    let (track, border, border_w, handle, glyph) = if let Some(sw) = glass_sw {
        let bw = sw.track_off_stroke.width;
        match (enabled, on) {
            (true, true) => (
                sw.track_on,
                common::clear(sw.track_off_stroke.color),
                0.0,
                sw.thumb_on,
                sw.icon_on,
            ),
            (true, false) => (
                sw.track_off,
                sw.track_off_stroke.color,
                bw,
                sw.thumb_off,
                sw.icon_off,
            ),
            (false, true) => (
                common::fade(sw.track_on, state::DISABLED_CONTAINER),
                common::clear(sw.track_off_stroke.color),
                0.0,
                common::fade(sw.thumb_on, 0.7),
                common::fade(sw.icon_on, state::DISABLED_CONTENT),
            ),
            (false, false) => (
                common::fade(sw.track_off, 0.6),
                common::fade(sw.track_off_stroke.color, 0.5),
                bw,
                common::fade(sw.thumb_off, state::DISABLED_CONTENT),
                common::fade(sw.icon_off, state::DISABLED_CONTENT),
            ),
        }
    } else {
        let (tr, bd, h, g) = match (enabled, on) {
            (true, true) => (
                s.primary,
                common::clear(s.outline),
                if pressed || hovered {
                    s.primary_container
                } else {
                    s.on_primary
                },
                s.on_primary_container,
            ),
            (true, false) => (
                s.surface_container_highest,
                s.outline,
                if pressed || hovered {
                    s.on_surface_variant
                } else {
                    s.outline
                },
                s.surface_container_highest,
            ),
            (false, true) => (
                common::fade(s.on_surface, state::DISABLED_CONTAINER),
                common::clear(s.on_surface),
                s.surface,
                common::fade(s.on_surface, state::DISABLED_CONTENT),
            ),
            (false, false) => (
                common::fade(s.surface_container_highest, state::DISABLED_CONTAINER),
                common::fade(s.on_surface, state::DISABLED_CONTAINER),
                common::fade(s.on_surface, state::DISABLED_CONTENT),
                s.surface_container_highest,
            ),
        };
        (tr, bd, 2.0, h, g)
    };
    let track = anim::color(ctx, id.with("track"), track, motion.fast_effects);
    let border = anim::color(ctx, id.with("border"), border, motion.fast_effects);
    let handle = anim::color(ctx, id.with("handle"), handle, motion.fast_effects);
    let glyph = anim::color(ctx, id.with("glyph"), glyph, motion.fast_effects);

    let pos = anim::fraction(
        ctx,
        id.with("pos"),
        f32::from(u8::from(on)),
        motion.fast_spatial,
    );
    let target_size = if glass_sw.is_some() {
        if crate::glass::liquid(ctx) {
            if pressed { 26.0 } else { 24.0 }
        } else if pressed {
            26.0
        } else if on || icon {
            24.0
        } else {
            18.0
        }
    } else if pressed {
        28.0
    } else if on || icon {
        24.0
    } else {
        16.0
    };
    let size = anim::f32(ctx, id.with("size"), target_size, motion.fast_spatial).max(0.0);
    let center = pos2(rect.left() + 16.0 + 20.0 * pos, rect.center().y);

    let painter = ui.painter();
    let radii = Radii::all(shape::FULL);
    paint::container(painter, rect, radii, track, Stroke::NONE);
    if border.a() > 0 && border_w > 0.0 {
        paint::container(
            painter,
            rect.shrink(border_w * 0.5),
            radii,
            Color32::TRANSPARENT,
            Stroke::new(border_w, border),
        );
    }

    let layer_target = common::state_target(r, enabled, false);
    let layer = anim::fraction(ctx, id.with("layer"), layer_target, motion.fast_effects);
    if glass_sw.is_some() {
        paint::state_layer(painter, rect, radii, handle, layer * 0.65);
    } else {
        // State layer: a 40 dp circle behind the handle.
        let layer_color = if on { s.primary } else { s.on_surface };
        paint::state_layer(
            painter,
            Rect::from_center_size(center, Vec2::splat(40.0)),
            radii,
            layer_color,
            layer,
        );
    }

    let thumb = Rect::from_center_size(center, Vec2::splat(size));
    if glass_sw.is_some() {
        paint::container(
            painter,
            thumb.translate(vec2(0.0, 1.0)),
            radii,
            Color32::from_black_alpha(if theme.dark { 44 } else { 24 }),
            Stroke::NONE,
        );
        let rim = if crate::glass::liquid(ctx) {
            Stroke::new(
                0.5,
                if theme.dark {
                    Color32::WHITE.gamma_multiply(0.14)
                } else {
                    Color32::BLACK.gamma_multiply(0.06)
                },
            )
        } else {
            Stroke::NONE
        };
        paint::container(painter, thumb, radii, handle, rim);
    } else {
        paint::container(painter, thumb, radii, handle, Stroke::NONE);
    }
    if icon && size >= 20.0 {
        let (ic, fill) = if on {
            (Icon::Check, true)
        } else {
            (Icon::Close, false)
        };
        ic.widget(fill, glyph, ICON)
            .paint_at(ui, Rect::from_center_size(center, Vec2::splat(ICON)));
    }
    if focused {
        paint::focus_ring(painter, rect, radii, s.secondary);
    }
}
