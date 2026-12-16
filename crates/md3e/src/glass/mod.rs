//! Glass: the material of the floating layer, in two styles. Sea Glass
//! harmonizes Material's layout and dynamic colour into calm ocean-tumbled
//! mineral tones ([`sea_scheme`]) with matte frosted glass; Liquid Glass
//! (Apple's) is clear and colourless over a neutral page ([`neutral_scheme`])
//! with a layout of its own.
//!
//! Two layers of glass discipline: content (shelves, grids, track rows, tables,
//! cards, inline controls) uses lightweight tonal surfaces ([`surface`]) and
//! never runs a GPU blur pass. Floating chrome (the player pill, navigation
//! island/sidebar, search capsule and dropdown, menus, popovers, dialogs,
//! snackbars, Now Playing capsules) paints one [`Glass`] surface. Controls
//! inside a glass surface run within [`with_glass_scope`] and use tonal fills
//! ([`inner_fill`]), never a second pass of glass (zero glass on glass).
//!
//! A surface is one [`Glass`] painted before its contents. With a GL
//! context it is a paint callback ([`gpu`]): what was already drawn under
//! it is copied, blurred (dual Kawase) and lensed at the rim by one shader.
//! Without one (tests, a software renderer, a driver that refuses the
//! shaders) and under «Снизить прозрачность» it is frosted glass made of
//! plain meshes ([`fallback`]), opaque when transparency is reduced.

mod edge;
mod fallback;
#[allow(unsafe_code)]
mod gpu;
mod liquid_optics;
mod liquid_shader;
mod neutral;
mod optics;
pub mod sea;
mod sea_shader;
mod shaders;
pub mod surface;

use egui::{Color32, Context, Id, Painter, Pos2, Rect, Response, Shape, Ui, layers::ShapeIdx};

pub use edge::{EdgeSide, scroll_edge, scroll_edge_strength};
pub use neutral::scheme as neutral_scheme;
pub use nikgob_view::GlassVariant;
pub use optics::legible_range;
pub use sea::scheme as sea_scheme;
pub use surface::{in_glass, with_glass_scope};

use crate::{Theme, components::paint::Radii};

/// Which of the two glass styles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GlassStyle {
    /// «Морское стекло»: matte ocean-tumbled frosted glass with sea-washed
    /// dynamic colour.
    Sea,
    /// Apple's Liquid Glass: clear, colourless glass over a neutral page,
    /// with its own sidebar, top bar and player.
    Liquid,
}

/// What the theme's glass is made of ([`Theme::glass`]); `None` there is
/// Material 3 Expressive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GlassLook {
    pub style: GlassStyle,
    pub variant: GlassVariant,
    /// «Снизить прозрачность»: opaque frosted surfaces, nothing behind
    /// them sampled.
    pub reduce_transparency: bool,
}

impl GlassLook {
    pub const fn new(style: GlassStyle, variant: GlassVariant, reduce_transparency: bool) -> Self {
        Self { style, variant, reduce_transparency }
    }

    pub fn liquid(self) -> bool {
        self.style == GlassStyle::Liquid
    }
}

/// Whether `ctx`'s theme has glass (either style).
pub fn on(ctx: &Context) -> bool {
    Theme::get(ctx).glass.is_some()
}

/// Whether `ctx`'s theme is Apple's Liquid Glass (its own layout).
pub fn liquid(ctx: &Context) -> bool {
    Theme::get(ctx).glass.is_some_and(GlassLook::liquid)
}

/// Whether `ctx`'s theme is Sea Glass («Морское стекло»).
pub fn sea(ctx: &Context) -> bool {
    Theme::get(ctx).glass.is_some_and(|g| g.style == GlassStyle::Sea)
}

/// A concentric radius: the parent's minus the inset between them, never
/// below `min` (Apple's `.concentric(minimum:)`).
pub fn concentric(outer: f32, inset: f32, min: f32) -> f32 {
    (outer - inset).max(min)
}

/// [`concentric`] for every corner.
pub fn concentric_radii(outer: Radii, inset: f32, min: f32) -> Radii {
    Radii(outer.0.map(|r| concentric(r, inset, min)))
}

/// The label colour on the theme's glass: monochrome over colourful
/// content, the tinted variant's own content colour on its accent.
pub fn label(theme: &Theme) -> Color32 {
    match theme.glass.map(|g| g.variant) {
        Some(GlassVariant::Tinted) => theme.scheme.on_primary_container,
        _ => theme.scheme.on_surface,
    }
}

/// About the tone the theme's glass settles at (the regular variant over
/// mid-grey content): for choosing what stands out on it.
pub fn tone(theme: &Theme) -> Color32 {
    let s = &theme.scheme;
    let liquid = theme.glass.is_some_and(GlassLook::liquid);
    match theme.glass.map(|g| g.variant) {
        Some(GlassVariant::Tinted) => s.primary_container,
        // Clear glass over the page: about the page, a little lifted.
        _ if liquid && theme.dark => crate::lerp_color(s.surface, Color32::WHITE, 0.07),
        _ if liquid => crate::lerp_color(s.surface_container_low, Color32::WHITE, 0.5),
        _ => sea::neutral_body(theme),
    }
}

/// The secondary label colour on the theme's glass.
///
/// In light Liquid Glass we use a richer graphite grey (`#424245`) rather than
/// `#6E6E73` so secondary captions keep WCAG AA contrast over translucent
/// crystal glass without forcing the backdrop luminance floor up to opaque white.
/// On tinted glass it is an opaque blend towards the tint (a translucent
/// label would composite to less contrast than the glass's range keeps).
pub fn label_variant(theme: &Theme) -> Color32 {
    match theme.glass.map(|g| g.variant) {
        Some(GlassVariant::Tinted) => {
            let s = &theme.scheme;
            sea::ensure_contrast(crate::lerp_color(s.on_primary_container, s.primary_container, 0.18), s.primary_container, optics::LEGIBLE)
        }
        _ if !theme.dark && theme.glass.is_some_and(GlassLook::liquid) => Color32::from_rgb(0x42, 0x42, 0x45),
        _ => theme.scheme.on_surface_variant,
    }
}

/// The accent of small active marks on the theme's glass (an icon that is
/// on, the chosen row's glyph): the palette's accent stroke, deepened or
/// lifted until it keeps 3:1 (WCAG's non-text contrast) against the glass
/// at the far edge of the range the glass keeps its labels in. Material's
/// primary outside glass themes.
pub fn accent(theme: &Theme) -> Color32 {
    let Some(pal) = surface::palette(theme) else { return theme.scheme.primary };
    let (floor, ceiling) = legible_range(label_variant(theme), optics::LEGIBLE);
    let worst = if ceiling < 1.0 { ceiling } else { floor };
    let grey = Color32::from_gray((optics::to_gamma(worst) * 255.0).round() as u8);
    sea::ensure_contrast(pal.accent_stroke, grey, 3.0)
}

/// A tonal fill for a control inside a glass surface (an active capsule, a
/// toggle that is on, a pressed button): the label or coastal mist colour at
/// `strength` (0..1 of a full tonal layer). No backdrop is sampled, so a glass
/// panel never holds glass.
pub fn inner_fill(theme: &Theme, strength: f32) -> Color32 {
    let s = strength.clamp(0.0, 2.0);
    if theme.glass.is_some_and(|g| g.style == GlassStyle::Sea) {
        let (tint, base) = if theme.dark {
            (sea::INK_DARK_MIST, 0.11)
        } else {
            (sea::INK_LIGHT_MIST, 0.08)
        };
        return tint.gamma_multiply((base * s).min(1.0));
    }
    let base = if theme.dark { 0.16 } else { 0.10 };
    label(theme).gamma_multiply((base * s).min(1.0))
}

/// The colours of a button inside a glass surface: a tonal fill at rest,
/// the label colour itself while selected (no glass on glass).
pub fn button_colors(theme: &Theme, selected: bool) -> crate::components::button::Colors {
    let (container, content) = if selected { (label(theme), tone(theme)) } else { (inner_fill(theme, 1.0), label(theme)) };
    crate::components::button::Colors { container, content, border: Color32::TRANSPARENT }
}

/// The springs of a surface's response to the pointer: the light gathers
/// under it, the specular rim turns to it, and a press makes the surface
/// swell a little.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Touch {
    pub hover: f32,
    pub press: f32,
    pub pointer: Option<Pos2>,
}

impl Touch {
    /// The springs of `response` (kept under `id`).
    pub fn of(ui: &Ui, id: Id, response: &Response) -> Self {
        let ctx = ui.ctx();
        let theme = Theme::get(ctx);
        let hovered = response.hovered() || response.contains_pointer();
        let hover = crate::components::anim::fraction(ctx, id.with("glass-hover"), f32::from(u8::from(hovered)), theme.motion.fast_effects);
        let press = crate::components::anim::fraction(
            ctx,
            id.with("glass-press"),
            f32::from(u8::from(response.is_pointer_button_down_on())),
            theme.motion.fast_spatial,
        );
        Self { hover, press, pointer: response.hover_pos().or_else(|| ctx.pointer_latest_pos()) }
    }

    /// The scale a pressed surface swells to (a spring with a little
    /// bounce, none under reduced motion).
    pub fn scale(&self, reduced_motion: bool) -> f32 {
        if reduced_motion { 1.0 } else { 1.0 + 0.014 * self.press }
    }
}

/// How big a surface counts as large: sidebars, menus, sheets and dialogs
/// are thicker and more opaque than bars (Apple's adaptivity).
const LARGE: f32 = 120.0;

/// One glass surface, painted before what sits on it.
#[derive(Clone, Copy, Debug)]
pub struct Glass {
    rect: Rect,
    radii: Radii,
    /// 0: circular corners; 1: continuous curvature (a squircle).
    smooth: f32,
    variant: Option<GlassVariant>,
    tint: Option<Color32>,
    content: Option<Color32>,
    large: Option<bool>,
    thin: bool,
    shadow: bool,
    touch: Touch,
    materialize: f32,
}

impl Glass {
    /// A capsule in `rect` (radius half its height), the default shape of
    /// floating controls.
    pub fn new(rect: Rect) -> Self {
        Self {
            rect,
            radii: Radii::all(rect.height() * 0.5),
            smooth: 0.0,
            variant: None,
            tint: None,
            content: None,
            large: None,
            thin: false,
            shadow: true,
            touch: Touch::default(),
            materialize: 1.0,
        }
    }

    /// Per-corner radii (circular corners).
    #[must_use]
    pub fn radii(mut self, radii: impl Into<Radii>) -> Self {
        self.radii = radii.into();
        self.smooth = 0.0;
        self
    }

    /// Continuous-curvature corners (a squircle) of radius `r`: panels,
    /// menus and sheets.
    #[must_use]
    pub fn squircle(mut self, r: f32) -> Self {
        self.radii = Radii::all(r);
        self.smooth = 1.0;
        self
    }

    /// Another variant than the theme's.
    #[must_use]
    pub fn variant(mut self, variant: GlassVariant) -> Self {
        self.variant = Some(variant);
        self
    }

    /// The tint of [`GlassVariant::Tinted`] (the scheme's primary container
    /// by default, the accent of the cover).
    #[must_use]
    pub fn tint(mut self, tint: Color32) -> Self {
        self.tint = Some(tint);
        self
    }

    /// The colour of the labels drawn on it ([`label`] by default): the
    /// glass keeps its tone in the range where they stay legible.
    #[must_use]
    pub fn content(mut self, content: Color32) -> Self {
        self.content = Some(content);
        self
    }

    /// Large (thick, more opaque) or small, instead of by its size.
    #[must_use]
    pub fn large(mut self, large: bool) -> Self {
        self.large = Some(large);
        self
    }

    /// A slightly airier pane than its size would make it.
    #[must_use]
    pub fn thin(mut self, thin: bool) -> Self {
        self.thin = thin;
        self
    }

    /// No shadow under it (a surface flush with another).
    #[must_use]
    pub fn no_shadow(mut self) -> Self {
        self.shadow = false;
        self
    }

    /// The pointer's springs ([`Touch::of`]).
    #[must_use]
    pub fn touch(mut self, touch: Touch) -> Self {
        self.touch = touch;
        self
    }

    /// How far it has materialized (0..1): appearing, the lensing and the
    /// blur form rather than the surface fading in.
    #[must_use]
    pub fn materialize(mut self, k: f32) -> Self {
        self.materialize = k.clamp(0.0, 1.0);
        self
    }

    /// The rect it is painted in, after the press's swell (at most a
    /// couple of points, whatever its size).
    pub fn shown_rect(&self, ctx: &Context) -> Rect {
        let s = self.touch.scale(Theme::get(ctx).reduced_motion) - 1.0;
        let grow = (self.rect.width().min(self.rect.height()) * s).min(2.5 * s / 0.014);
        self.rect.expand(grow.min(2.5))
    }

    /// The shapes that paint it with `ctx`'s theme at `opacity`, for a
    /// placeholder laid before the size of what sits on it was known (see
    /// [`Self::paint_at`]). Outside glass themes they are the frosted
    /// fallback anyway (a caller asked for glass); screens check [`on`] to
    /// keep Material.
    pub fn shapes(self, ctx: &Context, opacity: f32) -> Vec<Shape> {
        let theme = Theme::get(ctx);
        let mut out = Vec::new();
        if self.materialize <= 0.0 || !self.rect.is_positive() {
            return out;
        }
        let rect = self.shown_rect(ctx);
        let scale = rect.width() / self.rect.width().max(1e-3);
        let radii = Radii(self.radii.0.map(|r| r * scale)).clamped(rect);
        let look = theme.glass.unwrap_or(GlassLook::new(GlassStyle::Sea, GlassVariant::Regular, false));
        let large = self.large.unwrap_or(rect.width().min(rect.height()) >= LARGE);
        // Clear glass is for controls over media; anything large and full
        // of text (menus, popovers, dialogs) stays regular.
        let variant = match self.variant.unwrap_or(look.variant) {
            GlassVariant::Clear if large && self.variant.is_none() => GlassVariant::Regular,
            v => v,
        };
        // The labels the range must keep legible: the secondary ones, the
        // dimmer of the two (on tinted glass too).
        let content = self.content.unwrap_or_else(|| label_variant(&theme));
        let tint = self.tint.unwrap_or(theme.scheme.primary_container);
        let mut params = optics::Params::new(&theme, variant, large, content, tint, self.shadow);
        if self.thin {
            params.fill = params.fill.map(|c| c * 0.85);
        }
        let shape = optics::Shape { rect, radii, smooth: self.smooth };
        if !look.reduce_transparency && gpu::usable(ctx) {
            out.push(gpu::surface(ctx, shape, params, self.touch, self.materialize, opacity));
        } else {
            fallback::surface(&mut out, theme.dark, shape, &params, look.reduce_transparency, self.touch, self.materialize);
        }
        out
    }

    /// Paints it now, under whatever `painter` gets next.
    pub fn paint(self, painter: &Painter) {
        painter.extend(self.shapes(painter.ctx(), painter.opacity()));
    }

    /// Paints it into the placeholder `at` (laid with
    /// `painter.add(Shape::Noop)` before the contents).
    pub fn paint_at(self, painter: &Painter, at: ShapeIdx) {
        painter.set(at, Shape::Vec(self.shapes(painter.ctx(), painter.opacity())));
    }
}

/// A floating surface: `glass` when the theme is glass, otherwise the Material
/// container exactly as before (its shadow at `elevation`, then `fill` in
/// `radii`).
pub fn or_material(painter: &Painter, glass: Glass, radii: Radii, fill: Color32, elevation: crate::Elevation) {
    if on(painter.ctx()) {
        glass.paint(painter);
    } else {
        crate::components::paint::shadow(painter, glass.rect, radii, elevation);
        crate::components::paint::container(painter, glass.rect, radii, fill, egui::Stroke::NONE);
    }
}

/// The corner of a glass panel (a menu, a popover, a dropdown, a dialog):
/// rounder than Material's menus, continuous.
pub const PANEL_RADIUS: f32 = 22.0;
/// The corner of a large glass sheet or dialog.
pub const SHEET_RADIUS: f32 = 32.0;

/// The rect a [`Glass`] of `rect` takes with its shadow: what to leave free
/// around it.
pub fn shadow_extent(rect: Rect) -> Rect {
    rect.expand(optics::SHADOW_BLUR + optics::SHADOW_Y + 2.0)
}

/// Draws the frosted fallback from now on (no GL work), e.g. in a test.
pub fn force_fallback(on: bool) {
    gpu::force_fallback(on);
}

#[cfg(test)]
mod tests;
