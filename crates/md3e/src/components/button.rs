//! Common buttons and icon buttons (M3 Expressive): five sizes, round or
//! square, corners that morph on press, toggles that change shape and colour.

use egui::{
    Color32, Id, Rect, Response, Sense, Stroke, Ui, Vec2, Widget, pos2, vec2,
};

use super::{anim, paint, paint::Radii};
use crate::{
    ColorScheme, Icon, Theme, TypeRole,
    tokens::{Elevation, shape, state},
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum Size {
    Xs,
    #[default]
    S,
    M,
    L,
    Xl,
}

impl Size {
    pub const fn height(self) -> f32 {
        match self {
            Self::Xs => 32.0,
            Self::S => 40.0,
            Self::M => 56.0,
            Self::L => 96.0,
            Self::Xl => 136.0,
        }
    }

    /// Icon size inside a labelled button.
    pub const fn button_icon(self) -> f32 {
        match self {
            Self::Xs | Self::S => 20.0,
            Self::M => 24.0,
            Self::L => 32.0,
            Self::Xl => 40.0,
        }
    }

    /// Icon size inside an icon button.
    pub const fn icon_button_icon(self) -> f32 {
        match self {
            Self::Xs => 20.0,
            Self::S | Self::M => 24.0,
            Self::L => 32.0,
            Self::Xl => 40.0,
        }
    }

    pub const fn side_padding(self) -> f32 {
        match self {
            Self::Xs | Self::S => 16.0,
            Self::M => 24.0,
            Self::L => 48.0,
            Self::Xl => 64.0,
        }
    }

    pub const fn gap(self) -> f32 {
        match self {
            Self::Xs | Self::S | Self::M => 8.0,
            Self::L => 12.0,
            Self::Xl => 16.0,
        }
    }

    pub const fn label(self) -> TypeRole {
        match self {
            Self::Xs | Self::S => TypeRole::LabelLarge,
            Self::M => TypeRole::TitleMedium,
            Self::L => TypeRole::HeadlineSmall,
            Self::Xl => TypeRole::HeadlineLarge,
        }
    }

    pub const fn square_radius(self) -> f32 {
        match self {
            Self::Xs | Self::S => shape::MEDIUM,
            Self::M => shape::LARGE,
            Self::L | Self::Xl => shape::EXTRA_LARGE,
        }
    }

    pub const fn pressed_radius(self) -> f32 {
        match self {
            Self::Xs | Self::S => shape::SMALL,
            Self::M => shape::MEDIUM,
            Self::L | Self::Xl => shape::LARGE,
        }
    }

    pub const fn outline(self) -> f32 {
        match self {
            Self::Xs | Self::S | Self::M => 1.0,
            Self::L => 2.0,
            Self::Xl => 3.0,
        }
    }

    /// Padding between buttons of a standard button group.
    pub const fn group_gap(self) -> f32 {
        match self {
            Self::Xs => 18.0,
            Self::S => 12.0,
            _ => 8.0,
        }
    }

    /// Inner corner radius in a connected button group.
    pub const fn connected_inner(self) -> f32 {
        match self {
            Self::Xs => 4.0,
            Self::S | Self::M => 8.0,
            Self::L => 16.0,
            Self::Xl => 20.0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum Shape {
    #[default]
    Round,
    Square,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum Style {
    Elevated,
    #[default]
    Filled,
    Tonal,
    Outlined,
    Text,
    /// Icon buttons only: no container.
    Standard,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum IconWidth {
    Narrow,
    #[default]
    Default,
    Wide,
}

/// Container, content and border colours of a style in a toggle state.
#[derive(Clone, Copy, Debug)]
pub struct Colors {
    pub container: Color32,
    pub content: Color32,
    pub border: Color32,
}

impl Style {
    /// `toggle`: None for a plain button, Some(selected) for a toggle.
    pub fn colors(self, s: &ColorScheme, toggle: Option<bool>) -> Colors {
        let c = |container, content| Colors {
            container,
            content,
            border: Color32::TRANSPARENT,
        };
        match (self, toggle) {
            (Self::Elevated, Some(true)) => c(s.primary, s.on_primary),
            (Self::Elevated, _) => c(s.surface_container_low, s.primary),
            (Self::Filled, Some(false)) => c(s.surface_container, s.on_surface_variant),
            (Self::Filled, _) => c(s.primary, s.on_primary),
            (Self::Tonal, Some(true)) => c(s.secondary, s.on_secondary),
            (Self::Tonal, _) => c(s.secondary_container, s.on_secondary_container),
            (Self::Outlined, Some(true)) => c(s.inverse_surface, s.inverse_on_surface),
            (Self::Outlined, _) => Colors {
                container: Color32::TRANSPARENT,
                content: s.on_surface_variant,
                border: s.outline_variant,
            },
            (Self::Text, _) => c(Color32::TRANSPARENT, s.primary),
            (Self::Standard, Some(true)) => c(Color32::TRANSPARENT, s.primary),
            (Self::Standard, _) => c(Color32::TRANSPARENT, s.on_surface_variant),
        }
    }

    fn rest_elevation(self) -> Elevation {
        if self == Self::Elevated {
            Elevation::Level1
        } else {
            Elevation::Level0
        }
    }
}

/// Everything the shared painter needs for one frame of a button.
pub(crate) struct Visual<'a> {
    pub id: Id,
    pub rect: Rect,
    pub response: &'a Response,
    pub style: Style,
    pub size: Size,
    pub enabled: bool,
    /// Corner radii at rest (already resolved from shape/toggle/group).
    pub rest: Radii,
    /// Radii while pressed.
    pub pressed: Radii,
    pub toggle: Option<bool>,
    /// Overrides the style's container colour (e.g. vibrant toolbar items).
    pub colors: Option<Colors>,
}

/// The shortest a press is shown (seconds): a quick mouse click is down for
/// a frame or two, too short for the press shape to get anywhere, and the
/// spring's start and turn back read as a twitch.
const MIN_PRESS_S: f64 = 0.11;

/// Whether the button `id` shows as pressed: while it is held, and for at
/// least [`MIN_PRESS_S`] after the press began.
pub(crate) fn press_shown(ctx: &egui::Context, id: egui::Id, down: bool) -> bool {
    let key = id.with("press-hold");
    let now = anim::now(ctx);
    let (start, last) = ctx.data(|d| d.get_temp::<(f64, f64)>(key)).unwrap_or((f64::NEG_INFINITY, f64::NEG_INFINITY));
    if down {
        // A press that is not the one still held starts anew.
        let start = if now - last > 0.1 { now } else { start };
        ctx.data_mut(|d| d.insert_temp(key, (start, now)));
        return true;
    }
    let left = start + MIN_PRESS_S - now;
    if left > 0.0 {
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(left));
        return true;
    }
    false
}

/// Paints the container, state layer and focus ring; returns the content colour.
pub(crate) fn paint_container(ui: &Ui, v: &Visual<'_>) -> Color32 {
    let theme = Theme::get(ui.ctx());
    let motion = theme.motion;
    let s = &theme.scheme;
    let ctx = ui.ctx();
    let r = v.response;
    let pressed = v.enabled && press_shown(ctx, v.id, r.is_pointer_button_down_on());
    let hovered = v.enabled && !crate::suppress_hover(ctx) && r.hovered();
    let focused = v.enabled && r.has_focus() && ctx.memory(|m| m.focused() == Some(r.id));

    let in_glass = crate::glass::in_glass(ctx);
    let glass_colors = if v.colors.is_none() {
        crate::glass::surface::button(&theme, v.style, v.toggle, v.enabled, in_glass)
    } else {
        None
    };
    let mut colors = v
        .colors
        .or(glass_colors)
        .unwrap_or_else(|| v.style.colors(s, v.toggle));
    if !v.enabled && glass_colors.is_none() {
        let has_container = colors.container.a() > 0;
        colors.container = if has_container {
            s.on_surface.gamma_multiply(state::DISABLED_CONTAINER)
        } else {
            Color32::TRANSPARENT
        };
        colors.content = s.on_surface.gamma_multiply(state::DISABLED_CONTENT);
        if colors.border.a() > 0 {
            colors.border = s.on_surface.gamma_multiply(state::DISABLED_CONTAINER);
        }
    }

    let container = anim::color(ctx, v.id.with("bg"), colors.container, motion.fast_effects);
    let content = anim::color(ctx, v.id.with("fg"), colors.content, motion.fast_effects);
    let border = anim::color(ctx, v.id.with("bd"), colors.border, motion.fast_effects);

    let morph = anim::fraction(
        ctx,
        v.id.with("press"),
        if pressed { 1.0 } else { 0.0 },
        motion.fast_spatial,
    );
    // Toggle shape changes ride the same spring through `rest`.
    // Resolve "full" (infinite) radii to the rect first: springs need
    // finite targets.
    let rest_target = v.rest.clamped(v.rect);
    let pressed_target = v.pressed.clamped(v.rect);
    let rest = Radii(
        [0, 1, 2, 3]
            .map(|i| anim::f32(ctx, v.id.with(("r", i)), rest_target.0[i], motion.fast_spatial)),
    );
    let radii = rest.lerp(pressed_target, morph.clamp(0.0, 1.2)).clamped(v.rect);

    let layer = if pressed {
        state::PRESSED
    } else if focused {
        state::FOCUS
    } else if hovered {
        state::HOVER
    } else {
        0.0
    };
    let layer = anim::fraction(ctx, v.id.with("layer"), layer, motion.fast_effects);

    let painter = ui.painter();
    let liquid = crate::glass::liquid(ctx);
    let mut elevation = if v.enabled {
        v.style.rest_elevation()
    } else {
        Elevation::Level0
    };
    if hovered && elevation == Elevation::Level1 {
        elevation = Elevation::Level2;
    }
    // Apple's Liquid Glass gives its neutral filled and tonal pills a
    // soft studio elevation of their own outside glass containers.
    if liquid
        && !in_glass
        && v.enabled
        && container.a() > 0
        && matches!(v.style, Style::Filled | Style::Tonal)
        && elevation == Elevation::Level0
    {
        elevation = Elevation::Level1;
    }
    // The pill eases under the finger rather than only morphing its
    // corners, and its radii follow the eased rect.
    let rect = if liquid && v.enabled && container.a() > 0 {
        let k = 1.0 - 0.035 * morph.clamp(0.0, 1.0);
        Rect::from_center_size(v.rect.center(), v.rect.size() * k)
    } else {
        v.rect
    };
    let radii = radii.clamped(rect);
    if !(theme.glass.is_some() && in_glass) {
        paint::shadow(painter, rect, radii, elevation);
    }
    let stroke = if border.a() > 0 {
        let width = if theme.glass.is_some() && v.style != Style::Outlined {
            0.75
        } else {
            v.size.outline()
        };
        Stroke::new(width, border)
    } else {
        Stroke::NONE
    };
    paint::container(painter, rect, radii, container, stroke);
    paint::state_layer(painter, rect, radii, content, layer);
    if focused {
        paint::focus_ring(painter, rect, radii, s.secondary);
    }
    // A crisp specular hairline along the top of a filled container: the
    // light the studio key catches on the pill's crown.
    if liquid && !in_glass && container.a() > 0 {
        let inset_l = radii.0[0].min(rect.width() * 0.5);
        let inset_r = radii.0[1].min(rect.width() * 0.5);
        if rect.width() > inset_l + inset_r + 4.0 {
            let sheen = Color32::WHITE.gamma_multiply(if theme.dark { 0.22 } else { 0.85 });
            painter.line_segment(
                [pos2(rect.left() + inset_l, rect.top() + 0.5), pos2(rect.right() - inset_r, rect.top() + 0.5)],
                Stroke::new(1.0, sheen),
            );
        }
    }
    content
}

/// Rest radii for a shape, flipped when a toggle is selected.
pub(crate) fn rest_radius(size: Size, shape: Shape, toggle: Option<bool>) -> f32 {
    let round = matches!(
        (shape, toggle == Some(true)),
        (Shape::Round, false) | (Shape::Square, true)
    );
    if round {
        shape::FULL
    } else {
        size.square_radius()
    }
}

/// Grows the interactive area to the 48 dp minimum around a smaller visual.
pub(crate) fn hit_rect(visual: Rect) -> Rect {
    let min = crate::tokens::spacing::TARGET;
    let grow = vec2(
        ((min - visual.width()) * 0.5).max(0.0),
        ((min - visual.height()) * 0.5).max(0.0),
    );
    visual.expand2(grow)
}

/// A labelled button with an optional leading icon.
#[must_use = "call .ui(ui) or ui.add(button)"]
pub struct Button {
    label: String,
    icon: Option<Icon>,
    size: Size,
    style: Style,
    shape: Shape,
    toggle: Option<bool>,
    enabled: bool,
    min_width: f32,
    max_width: Option<f32>,
    /// Extra width (or less, if negative) from a button group.
    width_delta: f32,
    radii: Option<Radii>,
    pressed_radii: Option<Radii>,
    id_salt: Option<Id>,
    emphasized: bool,
    /// Overrides the style's colors (a glass segmented control's member).
    colors: Option<Colors>,
}

impl Button {
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            icon: None,
            size: Size::S,
            style: Style::Filled,
            shape: Shape::Round,
            toggle: None,
            enabled: true,
            min_width: 0.0,
            max_width: None,
            width_delta: 0.0,
            radii: None,
            pressed_radii: None,
            id_salt: None,
            emphasized: false,
            colors: None,
        }
    }

    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn size(mut self, size: Size) -> Self {
        self.size = size;
        self
    }

    pub fn style(mut self, style: Style) -> Self {
        self.style = style;
        self
    }

    pub fn shape(mut self, shape: Shape) -> Self {
        self.shape = shape;
        self
    }

    /// Makes this a toggle button in the given state (text buttons cannot toggle).
    pub fn selected(mut self, selected: bool) -> Self {
        self.toggle = Some(selected);
        self
    }

    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    pub fn min_width(mut self, w: f32) -> Self {
        self.min_width = w;
        self
    }

    pub(crate) fn max_width(mut self, w: f32) -> Self {
        self.max_width = Some(w.max(0.0));
        self
    }

    pub fn emphasized(mut self, emphasized: bool) -> Self {
        self.emphasized = emphasized;
        self
    }

    pub fn id_salt(mut self, salt: impl egui::AsId) -> Self {
        self.id_salt = Some(Id::new(salt));
        self
    }

    /// Overrides the style's container, content and border colours.
    pub fn colors(mut self, colors: Colors) -> Self {
        self.colors = Some(colors);
        self
    }

    pub(crate) fn width_delta(mut self, d: f32) -> Self {
        self.width_delta = d;
        self
    }

    pub(crate) fn radii(mut self, rest: Radii, pressed: Radii) -> Self {
        self.radii = Some(rest);
        self.pressed_radii = Some(pressed);
        self
    }

    fn label_galley(&self, ui: &Ui) -> std::sync::Arc<egui::Galley> {
        let role = self.size.label();
        let style = if self.emphasized {
            role.emphasized()
        } else {
            role.style()
        };
        let mut job = style.job(self.label.clone(), Color32::PLACEHOLDER);
        if let Some(max_width) = self.max_width {
            let icon_width = self
                .icon
                .map_or(0.0, |_| self.size.button_icon() + self.size.gap());
            let text_width = (max_width - icon_width - 2.0 * self.size.side_padding()).max(1.0);
            job.wrap = egui::text::TextWrapping::truncate_at_width(text_width);
        }
        crate::typography::layout(ui.painter(), job)
    }

    /// Natural width without group adjustments.
    pub fn natural_width(&self, ui: &Ui) -> f32 {
        let galley = self.label_galley(ui);
        self.width_for_label(galley.size().x)
    }

    fn width_for_label(&self, label_width: f32) -> f32 {
        let mut w = label_width + 2.0 * self.size.side_padding();
        if self.icon.is_some() {
            w += self.size.button_icon() + self.size.gap();
        }
        let w = w.max(self.min_width).max(self.size.height());
        self.max_width
            .map_or(w, |max| w.min(max).max(self.size.height()))
    }

    /// Returns both the minimum-size hit target and the painted bounds.
    pub(crate) fn show_with_rect(self, ui: &mut Ui) -> (Response, Rect) {
        let galley = self.label_galley(ui);
        let natural = self.width_for_label(galley.size().x);
        let size = vec2(natural + self.width_delta, self.size.height());
        // The id before the allocation: afterwards `next_auto_id` is the
        // next widget's, whose rect would replace this button's hit area.
        let id = self
            .id_salt
            .map_or_else(|| ui.next_auto_id(), |s| ui.id().with(s));
        let (visual, _) = ui.allocate_exact_size(size, Sense::hover());
        let response = ui.interact(
            hit_rect(visual),
            id,
            if self.enabled {
                Sense::click()
            } else {
                Sense::hover()
            },
        );

        if ui.is_rect_visible(visual) {
            let rest = self.radii.unwrap_or_else(|| {
                Radii::all(rest_radius(self.size, self.shape, self.toggle))
            });
            let pressed = self
                .pressed_radii
                .unwrap_or_else(|| Radii::all(self.size.pressed_radius()));
            let content = paint_container(
                ui,
                &Visual {
                    id,
                    rect: visual,
                    response: &response,
                    style: self.style,
                    size: self.size,
                    enabled: self.enabled,
                    rest,
                    pressed,
                    toggle: self.toggle,
                    colors: self.colors,
                },
            );
            let icon_w = if self.icon.is_some() {
                self.size.button_icon() + self.size.gap()
            } else {
                0.0
            };
            let total = icon_w + galley.size().x;
            let mut x = visual.center().x - total * 0.5;
            if let Some(icon) = self.icon {
                let s = self.size.button_icon();
                let r = Rect::from_min_size(egui::pos2(x, visual.center().y - s * 0.5), Vec2::splat(s));
                icon.widget(self.toggle == Some(true), content, s)
                    .paint_at(ui, r);
                x += icon_w;
            }
            let pos = egui::pos2(x, visual.center().y - galley.size().y * 0.5);
            ui.painter().galley(pos, galley, content);
        }
        let label = self.label;
        response.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::WidgetType::Button,
                self.enabled,
                self.toggle == Some(true),
                &label,
            )
        });
        (response, visual)
    }
}

impl Widget for Button {
    fn ui(self, ui: &mut Ui) -> Response {
        self.show_with_rect(ui).0
    }
}

/// An icon-only button.
#[must_use = "call .ui(ui) or ui.add(button)"]
pub struct IconButton {
    icon: Icon,
    /// A different icon for the selected state (e.g. play → pause).
    selected_icon: Option<Icon>,
    size: Size,
    style: Style,
    shape: Shape,
    width: IconWidth,
    toggle: Option<bool>,
    enabled: bool,
    tooltip: Option<String>,
    width_delta: f32,
    radii: Option<Radii>,
    pressed_radii: Option<Radii>,
    colors: Option<Colors>,
    id_salt: Option<Id>,
    filled_icon: bool,
    glyph: Option<Glyph>,
}

/// Paints a button's content in place of an icon: the icon's square and
/// the content colour.
pub type Glyph = fn(&egui::Painter, Rect, Color32);

impl IconButton {
    pub fn new(icon: Icon) -> Self {
        Self {
            icon,
            selected_icon: None,
            size: Size::S,
            style: Style::Standard,
            shape: Shape::Round,
            width: IconWidth::Default,
            toggle: None,
            enabled: true,
            tooltip: None,
            width_delta: 0.0,
            radii: None,
            pressed_radii: None,
            colors: None,
            id_salt: None,
            filled_icon: false,
            glyph: None,
        }
    }

    pub fn size(mut self, size: Size) -> Self {
        self.size = size;
        self
    }

    pub fn style(mut self, style: Style) -> Self {
        self.style = style;
        self
    }

    /// Drawn content instead of the icon (the icon still names the
    /// button for screen readers when there is no tooltip).
    pub fn glyph(mut self, glyph: Glyph) -> Self {
        self.glyph = Some(glyph);
        self
    }

    pub fn shape(mut self, shape: Shape) -> Self {
        self.shape = shape;
        self
    }

    pub fn width(mut self, width: IconWidth) -> Self {
        self.width = width;
        self
    }

    pub fn selected(mut self, selected: bool) -> Self {
        self.toggle = Some(selected);
        self
    }

    pub fn selected_icon(mut self, icon: Icon) -> Self {
        self.selected_icon = Some(icon);
        self
    }

    /// Draw the filled form of the icon even when not selected.
    pub fn filled_icon(mut self, filled: bool) -> Self {
        self.filled_icon = filled;
        self
    }

    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    pub fn tooltip(mut self, text: impl Into<String>) -> Self {
        self.tooltip = Some(text.into());
        self
    }

    pub fn colors(mut self, colors: Colors) -> Self {
        self.colors = Some(colors);
        self
    }

    pub fn id_salt(mut self, salt: impl egui::AsId) -> Self {
        self.id_salt = Some(Id::new(salt));
        self
    }

    pub(crate) fn width_delta(mut self, d: f32) -> Self {
        self.width_delta = d;
        self
    }

    pub(crate) fn radii(mut self, rest: Radii, pressed: Radii) -> Self {
        self.radii = Some(rest);
        self.pressed_radii = Some(pressed);
        self
    }

    pub(crate) fn natural_width(&self) -> f32 {
        let pad = match (self.size, self.width) {
            (Size::Xs, IconWidth::Narrow) => 4.0,
            (Size::Xs, IconWidth::Default) => 6.0,
            (Size::Xs, IconWidth::Wide) => 10.0,
            (Size::S, IconWidth::Narrow) => 4.0,
            (Size::S, IconWidth::Default) => 8.0,
            (Size::S, IconWidth::Wide) => 14.0,
            (Size::M, IconWidth::Narrow) => 12.0,
            (Size::M, IconWidth::Default) => 16.0,
            (Size::M, IconWidth::Wide) => 24.0,
            (Size::L, IconWidth::Narrow) => 16.0,
            (Size::L, IconWidth::Default) => 32.0,
            (Size::L, IconWidth::Wide) => 48.0,
            (Size::Xl, IconWidth::Narrow) => 32.0,
            (Size::Xl, IconWidth::Default) => 48.0,
            (Size::Xl, IconWidth::Wide) => 72.0,
        };
        let w = self.size.icon_button_icon() + 2.0 * pad;
        if self.width == IconWidth::Default {
            w.max(self.size.height())
        } else {
            w
        }
    }
}

impl Widget for IconButton {
    fn ui(self, ui: &mut Ui) -> Response {
        let size = vec2(self.natural_width() + self.width_delta, self.size.height());
        // The id before the allocation: afterwards `next_auto_id` is the
        // next widget's, whose rect would replace this button's hit area.
        let id = self
            .id_salt
            .map_or_else(|| ui.next_auto_id(), |s| ui.id().with(s));
        let (visual, _) = ui.allocate_exact_size(size, Sense::hover());
        let mut response = ui.interact(
            hit_rect(visual),
            id,
            if self.enabled {
                Sense::click()
            } else {
                Sense::hover()
            },
        );

        if ui.is_rect_visible(visual) {
            let rest = self.radii.unwrap_or_else(|| {
                Radii::all(rest_radius(self.size, self.shape, self.toggle))
            });
            let pressed = self
                .pressed_radii
                .unwrap_or_else(|| Radii::all(self.size.pressed_radius()));
            let content = paint_container(
                ui,
                &Visual {
                    id,
                    rect: visual,
                    response: &response,
                    style: self.style,
                    size: self.size,
                    enabled: self.enabled,
                    rest,
                    pressed,
                    toggle: self.toggle,
                    colors: self.colors,
                },
            );
            let selected = self.toggle == Some(true);
            let icon = match (selected, self.selected_icon) {
                (true, Some(i)) => i,
                _ => self.icon,
            };
            let s = self.size.icon_button_icon();
            let r = Rect::from_center_size(visual.center(), Vec2::splat(s));
            match self.glyph {
                Some(glyph) => glyph(ui.painter(), r, content),
                None => icon.widget(selected || self.filled_icon, content, s).paint_at(ui, r),
            }
        }
        if let Some(tip) = &self.tooltip {
            response = response.on_hover_text(tip);
        }
        let label = self.tooltip.clone().unwrap_or_else(|| self.icon.name().to_owned());
        response.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::WidgetType::Button,
                self.enabled,
                self.toggle == Some(true),
                &label,
            )
        });
        response
    }
}

impl Button {
    pub(crate) fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub(crate) fn height(&self) -> f32 {
        self.size.height()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Modifiers, PointerButton, Pos2, RawInput};

    fn test_ctx() -> egui::Context {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        crate::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        crate::icons::install(&ctx);
        Theme::default().with_reduced_motion(true).install(&ctx);
        ctx
    }

    fn click_events(pos: Pos2) -> Vec<Event> {
        vec![
            Event::PointerMoved(pos),
            Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
            Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: false,
                modifiers: Modifiers::NONE,
            },
        ]
    }

    #[test]
    fn disabled_buttons_never_report_clicks() {
        let ctx = test_ctx();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 400.0));
        let mut t = 0.0;
        let mut run = |events: Vec<Event>| -> ([bool; 4], [Rect; 4]) {
            t += 0.1;
            let mut clicked = [false; 4];
            let mut rects = [Rect::NOTHING; 4];
            let mut out = ctx.run_ui(
                RawInput {
                    screen_rect: Some(screen),
                    time: Some(t),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let b = ui.add(Button::new("Disabled").enabled(false).id_salt("dis-btn"));
                    rects[0] = b.rect;
                    clicked[0] = b.clicked();

                    let ib = ui.add(
                        IconButton::new(crate::Icon::Close)
                            .enabled(false)
                            .id_salt("dis-icon"),
                    );
                    rects[1] = ib.rect;
                    clicked[1] = ib.clicked();

                    let split = crate::components::SplitButton::new("disabled-split", "Disabled")
                        .enabled(false)
                        .show(ui);
                    rects[2] = split.main.rect;
                    rects[3] = split.trigger.rect;
                    clicked[2] = split.main.clicked();
                    clicked[3] = split.trigger.clicked();
                },
            );
            out.textures_delta.clear();
            (clicked, rects)
        };

        // Measure rects first, then deliver real pointer clicks onto each disabled control.
        let (clicked, rects) = run(vec![]);
        assert_eq!(clicked, [false; 4]);
        for r in rects {
            assert!(r.is_positive());
            assert_eq!(run(click_events(r.center())).0, [false; 4]);
        }
    }

    #[test]
    fn disabled_group_and_row_members_do_not_trigger_press_expansion() {
        let ctx = test_ctx();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 400.0));
        let mut t = 0.0;
        let mut run = |events: Vec<Event>| -> (Rect, Id, Rect, Id) {
            t += 0.1;
            let mut group_rect = Rect::NOTHING;
            let mut row_rect = Rect::NOTHING;
            let mut group_pressed_key = Id::NULL;
            let mut row_pressed_key = Id::NULL;
            let mut out = ctx.run_ui(
                RawInput {
                    screen_rect: Some(screen),
                    time: Some(t),
                    events,
                    ..Default::default()
                },
                |ui| {
                    group_pressed_key = ui.id().with(Id::new("dis-grp")).with("pressed");
                    let g = crate::components::ButtonGroup::new("dis-grp", Size::S).show(
                        ui,
                        vec![
                            Button::new("Off").enabled(false).into(),
                            Button::new("On").into(),
                        ],
                    );
                    group_rect = g[0].rect;

                    row_pressed_key = ui.id().with(Id::new("dis-row")).with("pressed");
                    let r = crate::components::ButtonRow::new("dis-row", Size::S).show(
                        ui,
                        vec![
                            Button::new("OffRow").enabled(false).into(),
                            Button::new("OnRow").into(),
                        ],
                    );
                    row_rect = r.responses[0].rect;
                },
            );
            out.textures_delta.clear();
            (group_rect, group_pressed_key, row_rect, row_pressed_key)
        };

        let (group_rect, group_pressed_key, row_rect, row_pressed_key) = run(vec![]);
        let press = |pos: Pos2| {
            vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: Modifiers::NONE,
                },
            ]
        };
        run(press(group_rect.center()));
        assert_eq!(ctx.data(|d| d.get_temp::<usize>(group_pressed_key)), None);
        run(press(row_rect.center()));
        assert_eq!(ctx.data(|d| d.get_temp::<usize>(row_pressed_key)), None);
    }
}

impl IconButton {
    pub(crate) fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub(crate) fn height(&self) -> f32 {
        self.size.height()
    }
}
