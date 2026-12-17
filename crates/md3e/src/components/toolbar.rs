//! Floating toolbar container (64 tall, full shape, level 3, 8 inner padding,
//! 4 between items). Vibrant = primary-container, standard = surface-container.

use egui::{Color32, Rect, Stroke, Ui, UiBuilder};

use super::{
    button::Colors,
    paint::{self, Radii},
};
use crate::{
    Theme,
    tokens::{Elevation, shape},
};

pub const HEIGHT: f32 = 64.0;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ToolbarColor {
    Standard,
    #[default]
    Vibrant,
}

/// Container and content colours of a toolbar.
pub fn colors(color: ToolbarColor, s: &crate::ColorScheme) -> (Color32, Color32) {
    match color {
        ToolbarColor::Vibrant => (s.primary_container, s.on_primary_container),
        ToolbarColor::Standard => (s.surface_container, s.on_surface_variant),
    }
}

/// [`colors`] for `theme`: on Liquid Glass the container is glass (the
/// first colour is its tone, for checking what stands out on it) and the
/// content monochrome, whatever the colour.
pub fn themed_colors(color: ToolbarColor, theme: &Theme) -> (Color32, Color32) {
    if theme.glass.is_some() { (crate::glass::tone(theme), crate::glass::label(theme)) } else { colors(color, &theme.scheme) }
}

/// [`item_colors`] for `theme` (see [`themed_colors`]).
pub fn themed_item_colors(color: ToolbarColor, theme: &Theme) -> Colors {
    let (_, content) = themed_colors(color, theme);
    Colors { container: Color32::TRANSPARENT, content, border: Color32::TRANSPARENT }
}

/// Colours for an icon button sitting on the toolbar without its own container.
pub fn item_colors(color: ToolbarColor, s: &crate::ColorScheme) -> Colors {
    let (_, content) = colors(color, s);
    Colors {
        container: Color32::TRANSPARENT,
        content,
        border: Color32::TRANSPARENT,
    }
}

/// Paints the toolbar pill at `rect` and lays out `add_contents` inside it.
/// Also returns the pill's own response (clicks between the items).
pub fn floating_toolbar<R>(
    ui: &mut Ui,
    rect: Rect,
    color: ToolbarColor,
    add_contents: impl FnOnce(&mut Ui) -> R,
) -> (egui::Response, R) {
    let ctx = ui.ctx().clone();
    let theme = Theme::get(&ctx);
    let glass = theme.glass.is_some();
    let bg = if glass {
        // A glass capsule over the content scrolling under it; the light
        // gathers under the pointer.
        let bg = ui.interact(rect, ui.id().with("toolbar-bg"), egui::Sense::click_and_drag());
        let touch = crate::glass::Touch::of(ui, ui.id().with("toolbar-glass"), &bg);
        crate::glass::Glass::new(rect).touch(crate::glass::Touch { press: 0.0, ..touch }).paint(ui.painter());
        bg
    } else {
        let (bg, _) = colors(color, &theme.scheme);
        let rim = if theme.dark {
            theme.scheme.on_surface.gamma_multiply(0.10)
        } else {
            theme.scheme.outline_variant.gamma_multiply(0.35)
        };
        let radii = Radii::all(shape::FULL);
        paint::shadow(ui.painter(), rect, radii, Elevation::Level3);
        paint::container(ui.painter(), rect, radii, bg, Stroke::new(1.0, rim));
        // Swallow clicks and drags on the pill itself so content beneath does not get them.
        ui.interact(rect, ui.id().with("toolbar-bg"), egui::Sense::click_and_drag())
    };
    let inner = rect.shrink2(egui::vec2(8.0, 4.0));
    let build = |ui: &mut Ui| {
        ui.scope_builder(
            UiBuilder::new()
                .max_rect(inner)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
            |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                add_contents(ui)
            },
        )
        .inner
    };
    let r = if glass {
        crate::glass::with_glass_scope(&ctx, || build(ui))
    } else {
        build(ui)
    };
    (bg, r)
}
