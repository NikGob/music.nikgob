//! Search: the 56 dp search bar (full radius, `surface-container-high`,
//! leading search icon, body-large input, trailing clear button) and the
//! docked search view (radius 28, 56 dp header) the bar expands into with a
//! container-transform: the container's height follows a slow spatial
//! spring while the results cross-fade in.
//!
//! Ctrl+K / Ctrl+F focus the search (see [`shortcut_pressed`] and
//! [`Search::request_open`]); Esc or a click outside collapses the view.

use egui::{
    Align, Area, Context, Frame, Id, Key, Margin, Modifiers, Order, Rect, Response, RichText,
    Sense, Stroke, TextEdit, Ui, UiBuilder, pos2, vec2,
};

use super::{anim, common, paint, paint::Radii};
use crate::{
    Icon, Theme, TypeRole,
    tokens::{Elevation, shape},
};

fn focus_rim(painter: &egui::Painter, rect: Rect, color: egui::Color32) {
    painter.rect_stroke(rect, rect.height() * 0.5, Stroke::new(1.5, color), egui::StrokeKind::Inside);
}

pub const HEIGHT: f32 = 56.0;
const RADIUS: f32 = 28.0;

/// True (and consumed) when Ctrl+K or Ctrl+F was pressed this frame.
pub fn shortcut_pressed(ctx: &Context) -> bool {
    ctx.input_mut(|i| {
        i.consume_key(Modifiers::COMMAND, Key::K) | i.consume_key(Modifiers::COMMAND, Key::F)
    })
}

struct HeaderOut {
    edit: Response,
    clear_clicked: bool,
    back_clicked: bool,
    submitted: bool,
}

/// The 56 dp header row: leading icon, input, clear button.
fn header(
    ui: &mut Ui,
    rect: Rect,
    id: Id,
    text: &mut String,
    placeholder: &str,
    back: bool,
    focus: bool,
) -> HeaderOut {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let glass = theme.glass.is_some();
    let ink = if glass { crate::glass::label(&theme) } else { s.on_surface };
    let ink_variant = if glass { crate::glass::label_variant(&theme) } else { s.on_surface_variant };
    let edit_id = id.with("edit");

    // A compact pill (Liquid Glass's top bar) sets everything a size down.
    let compact = rect.height() < 48.0;
    let (edge, glyph, text_x, font) =
        if compact { (20.0, 18.0, 38.0, TypeRole::BodyMedium) } else { (28.0, 24.0, 56.0, TypeRole::BodyLarge) };
    // Leading icon (a back arrow inside the expanded view).
    let lead_c = pos2(rect.left() + edge, rect.center().y);
    let mut back_clicked = false;
    if back {
        let r = ui.interact(
            egui::Rect::from_center_size(lead_c, vec2(48.0, 48.0)),
            id.with("back"),
            Sense::click(),
        );
        back_clicked = r.clicked();
        let l = common::layer_opacity(ui.ctx(), id.with("back"), &r, true);
        paint::state_layer(
            ui.painter(),
            Rect::from_center_size(lead_c, vec2(40.0, 40.0)),
            Radii::all(shape::FULL),
            ink,
            l,
        );
        r.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Close search"));
    }
    let lead_icon = if back { Icon::ArrowBack } else { Icon::Search };
    lead_icon
        .widget(false, if compact { ink_variant } else { ink }, glyph)
        .paint_at(ui, Rect::from_center_size(lead_c, vec2(glyph, glyph)));

    // Input.
    // One row tall: TextEdit draws its hint at the top of the rect.
    let has_text = !text.is_empty();
    let font_id = font.font_id();
    let row_h = ui.ctx().fonts_mut(|f| f.row_height(&font_id));
    let text_rect = Rect::from_min_max(
        pos2(rect.left() + text_x, rect.center().y - row_h * 0.5),
        pos2(
            rect.right() - if has_text { text_x } else { 16.0 },
            rect.center().y + row_h * 0.5,
        ),
    );
    let edit = ui
        .scope_builder(
            UiBuilder::new()
                .max_rect(text_rect)
                .layout(egui::Layout::left_to_right(Align::Center)),
            |ui| {
                ui.spacing_mut().interact_size.y = row_h;
                TextEdit::singleline(text)
                    .id(edit_id)
                    .frame(Frame::NONE)
                    .margin(Margin::ZERO)
                    .font(font_id.clone())
                    .text_color(ink)
                    .layouter(&mut |ui, text, _| {
                        crate::typography::layout_text_edit_bidi(ui, text, font_id.clone(), ink, f32::INFINITY)
                    })
                    .desired_width(text_rect.width())
                    .min_size(vec2(text_rect.width(), row_h))
                    .vertical_align(Align::Center)
                    .hint_text(RichText::new(crate::typography::bidi_visual_runs(placeholder)).color(ink_variant))
                    .show(ui)
            },
        )
        .inner
        .response
        .response;
    if focus {
        edit.request_focus();
    }
    let submitted = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));

    // Clear button.
    let mut clear_clicked = false;
    if has_text {
        let c = pos2(rect.right() - edge, rect.center().y);
        let r = ui.interact(
            Rect::from_center_size(c, vec2(48.0, 48.0).min(vec2(rect.height(), rect.height()))),
            id.with("clear"),
            Sense::click(),
        );
        clear_clicked = r.clicked();
        let l = common::layer_opacity(ui.ctx(), id.with("clear"), &r, true);
        let disc = if compact { 30.0 } else { 40.0 };
        paint::state_layer(
            ui.painter(),
            Rect::from_center_size(c, vec2(disc, disc)),
            Radii::all(shape::FULL),
            ink_variant,
            l,
        );
        Icon::Close
            .widget(false, ink_variant, glyph)
            .paint_at(ui, Rect::from_center_size(c, vec2(glyph, glyph)));
        r.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Clear"));
    }
    HeaderOut {
        edit,
        clear_clicked,
        back_clicked,
        submitted,
    }
}

/// What a [`SearchBar`] reported.
pub struct SearchBarOutput {
    pub response: Response,
    pub rect: Rect,
    pub focused: bool,
    pub submitted: bool,
    /// The clear button emptied the text.
    pub cleared: bool,
    /// The leading ← was tapped (with [`SearchBar::back`]).
    pub back_clicked: bool,
}

/// A stand-alone search bar (no expanding view).
#[must_use = "call .show(ui, &mut text)"]
pub struct SearchBar {
    id: Id,
    placeholder: String,
    width: Option<f32>,
    height: f32,
    shortcut: bool,
    back: bool,
}

impl SearchBar {
    pub fn new(id_salt: impl egui::AsId) -> Self {
        Self {
            id: Id::new(id_salt),
            placeholder: String::new(),
            width: None,
            height: HEIGHT,
            shortcut: true,
            back: false,
        }
    }

    /// A ← in place of the leading search icon (a search screen of its
    /// own, the phone's).
    pub fn back(mut self, on: bool) -> Self {
        self.back = on;
        self
    }

    pub fn placeholder(mut self, text: impl Into<String>) -> Self {
        self.placeholder = text.into();
        self
    }

    pub fn width(mut self, w: f32) -> Self {
        self.width = Some(w);
        self
    }

    /// Another height than Material's 56 dp (under 48: the compact pill,
    /// smaller glyphs and text).
    pub fn height(mut self, h: f32) -> Self {
        self.height = h;
        self
    }

    /// Ctrl+K / Ctrl+F focus the bar (default on).
    pub fn shortcut(mut self, on: bool) -> Self {
        self.shortcut = on;
        self
    }

    pub fn show(self, ui: &mut Ui, text: &mut String) -> SearchBarOutput {
        let ctx = ui.ctx().clone();
        let theme = Theme::get(&ctx);
        let (s, motion) = (theme.scheme, theme.motion);
        let width = self.width.unwrap_or_else(|| ui.available_width());
        let (rect, _) = ui.allocate_exact_size(vec2(width, self.height), Sense::hover());
        let bg = ui.interact(rect, self.id.with("bg"), Sense::click_and_drag());
        let edit_id = self.id.with("edit");
        let focus = self.shortcut && shortcut_pressed(&ctx);
        if bg.clicked() {
            ctx.memory_mut(|m| m.request_focus(edit_id));
        }
        let radii = Radii::all(shape::FULL);
        let glass = theme.glass.is_some();
        if glass {
            // A glass capsule floating over the content; the light
            // gathers under the pointer instead of a state layer.
            let touch = crate::glass::Touch::of(ui, self.id.with("glass"), &bg);
            crate::glass::Glass::new(rect).touch(touch).paint(ui.painter());
        } else {
            paint::container(
                ui.painter(),
                rect,
                radii,
                s.surface_container_high,
                Stroke::NONE,
            );
            let layer = anim::fraction(
                &ctx,
                self.id.with("layer"),
                if bg.contains_pointer() { 0.08 } else { 0.0 },
                motion.fast_effects,
            );
            paint::state_layer(ui.painter(), rect, radii, s.on_surface, layer);
        }
        let out = if glass {
            crate::glass::with_glass_scope(&ctx, || {
                header(ui, rect, self.id, text, &self.placeholder, self.back, focus)
            })
        } else {
            header(ui, rect, self.id, text, &self.placeholder, self.back, focus)
        };
        let mut cleared = false;
        if out.clear_clicked {
            text.clear();
            cleared = true;
            out.edit.request_focus();
        }
        // Liquid Glass: a subtle focus rim glow around the crystal capsule.
        if crate::glass::liquid(&ctx) && out.edit.has_focus() {
            let rim = s.primary.gamma_multiply(if theme.dark { 0.55 } else { 0.45 });
            focus_rim(ui.painter(), rect, rim);
        }
        SearchBarOutput {
            focused: out.edit.has_focus(),
            submitted: out.submitted,
            response: out.edit,
            rect,
            cleared,
            back_clicked: out.back_clicked,
        }
    }
}

/// What a [`Search`] reported.
pub struct SearchOutput {
    /// The view is open (or still animating open).
    pub expanded: bool,
    pub changed: bool,
    pub submitted: bool,
    /// The view was collapsed this frame.
    pub collapsed: bool,
    pub bar_rect: Rect,
}

/// A search bar that expands into a docked search view.
#[must_use = "call .show(ui, &mut text, |ui| results)"]
pub struct Search {
    id: Id,
    placeholder: String,
    width: Option<f32>,
    view_height: f32,
}

impl Search {
    pub fn new(id_salt: impl egui::AsId) -> Self {
        Self {
            id: Id::new(id_salt),
            placeholder: String::new(),
            width: None,
            view_height: 480.0,
        }
    }

    pub fn placeholder(mut self, text: impl Into<String>) -> Self {
        self.placeholder = text.into();
        self
    }

    pub fn width(mut self, w: f32) -> Self {
        self.width = Some(w);
        self
    }

    /// Height of the open view including the 56 dp header (default 480).
    pub fn view_height(mut self, h: f32) -> Self {
        self.view_height = h.max(HEIGHT + 56.0);
        self
    }

    /// Opens and focuses the search `id_salt` from anywhere (a menu item,
    /// a custom shortcut).
    pub fn request_open(ctx: &Context, id_salt: impl egui::AsId) {
        let id = Id::new(id_salt);
        ctx.data_mut(|d| d.insert_temp(id.with("req"), true));
        ctx.request_repaint();
    }

    pub fn is_expanded(ctx: &Context, id_salt: impl egui::AsId) -> bool {
        ctx.data(|d| d.get_temp::<bool>(Id::new(id_salt).with("exp")))
            .unwrap_or(false)
    }

    /// `results` draws the view's content under the header; it is shown
    /// (cross-faded) while the view is open.
    pub fn show(
        self,
        ui: &mut Ui,
        text: &mut String,
        results: impl FnOnce(&mut Ui),
    ) -> SearchOutput {
        let ctx = ui.ctx().clone();
        let theme = Theme::get(&ctx);
        let (s, motion) = (theme.scheme, theme.motion);
        let id = self.id;
        let edit_id = id.with("edit");
        let exp_key = id.with("exp");
        let width = self.width.unwrap_or_else(|| ui.available_width());
        let (bar, _) = ui.allocate_exact_size(vec2(width, HEIGHT), Sense::hover());

        let was_expanded = ctx.data(|d| d.get_temp::<bool>(exp_key)).unwrap_or(false);
        let mut expanded = was_expanded;
        let mut focus = false;
        let requested = ctx
            .data_mut(|d| d.remove_temp::<bool>(id.with("req")))
            .unwrap_or(false);
        if requested || shortcut_pressed(&ctx) {
            expanded = true;
            focus = true;
        }
        if expanded && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            expanded = false;
        }

        let k = anim::fraction(
            &ctx,
            id.with("k"),
            f32::from(u8::from(expanded)),
            motion.slow_spatial,
        );
        let ke = anim::fraction(
            &ctx,
            id.with("ke"),
            f32::from(u8::from(expanded)),
            motion.default_effects,
        )
        .clamp(0.0, 1.0);
        let showing_view = expanded || k.abs() > 0.002 || ke > 0.002;

        let mut changed = false;
        let mut submitted = false;
        let glass = theme.glass.is_some();
        if !showing_view {
            // Collapsed: an ordinary bar in the layout.
            let bg = ui.interact(bar, id.with("bg"), Sense::click_and_drag());
            if bg.clicked() {
                expanded = true;
            }
            let radii = Radii::all(shape::FULL);
            if glass {
                let touch = crate::glass::Touch::of(ui, id.with("glass"), &bg);
                crate::glass::Glass::new(bar).touch(touch).paint(ui.painter());
            } else {
                paint::container(
                    ui.painter(),
                    bar,
                    radii,
                    s.surface_container_high,
                    Stroke::NONE,
                );
                let layer = anim::fraction(
                    &ctx,
                    id.with("layer"),
                    if bg.contains_pointer() { 0.08 } else { 0.0 },
                    motion.fast_effects,
                );
                paint::state_layer(ui.painter(), bar, radii, s.on_surface, layer);
            }
            let before = text.clone();
            let out = if glass {
                crate::glass::with_glass_scope(&ctx, || {
                    header(ui, bar, id, text, &self.placeholder, false, false)
                })
            } else {
                header(ui, bar, id, text, &self.placeholder, false, false)
            };
            changed |= *text != before;
            if out.clear_clicked {
                text.clear();
                changed = true;
                expanded = true;
            }
            if out.edit.gained_focus() {
                expanded = true;
            }
            submitted |= out.submitted;
        } else {
            let view_h = HEIGHT + (self.view_height - HEIGHT) * k.max(0.0);
            let view_rect = Rect::from_min_size(bar.min, vec2(width, view_h.max(HEIGHT)));
            let radii = Radii::all(RADIUS);
            let mut clicked_close = false;
            let area = Area::new(id.with("view"))
                .fade_in(false)
                .order(Order::Foreground)
                .fixed_pos(bar.min)
                .constrain(false)
                .interactable(true)
                .show(&ctx, |ui| {
                    let (rect, _) = ui.allocate_exact_size(view_rect.size(), Sense::hover());
                    if glass {
                        crate::glass::Glass::new(rect)
                            .squircle(RADIUS)
                            .large(true)
                            .paint(ui.painter());
                    } else {
                        let shadow = if ke > 0.05 {
                            Elevation::Level3
                        } else {
                            Elevation::Level0
                        };
                        paint::shadow(ui.painter(), rect, radii, shadow);
                        paint::container(
                            ui.painter(),
                            rect,
                            radii,
                            s.surface_container_high,
                            Stroke::NONE,
                        );
                    }
                    // Swallow clicks and drags on the container.
                    ui.interact(rect, id.with("view-bg"), Sense::click_and_drag());
                    let header_rect = Rect::from_min_size(rect.min, vec2(width, HEIGHT));
                    let run_inner = |ui: &mut Ui| {
                        let before = text.clone();
                        let out = header(
                            ui,
                            header_rect,
                            id,
                            text,
                            &self.placeholder,
                            ke > 0.5,
                            focus,
                        );
                        changed |= *text != before;
                        submitted |= out.submitted;
                        if out.clear_clicked {
                            text.clear();
                            changed = true;
                            out.edit.request_focus();
                        }
                        clicked_close = out.back_clicked;
                        if ke > 0.01 {
                            let body = Rect::from_min_max(
                                pos2(rect.left(), rect.top() + HEIGHT),
                                pos2(rect.right(), rect.bottom() - 8.0),
                            );
                            if body.height() > 8.0 {
                                let sep = crate::glass::surface::divider(&theme, true)
                                    .map_or_else(
                                        || Stroke::new(1.0, common::fade(s.outline_variant, ke)),
                                        |st| Stroke::new(st.width, common::fade(st.color, ke)),
                                    );
                                ui.painter().line_segment(
                                    [body.left_top(), body.right_top()],
                                    sep,
                                );
                                let mut child = ui
                                    .new_child(UiBuilder::new().max_rect(body.shrink2(vec2(0.0, 1.0))));
                                child.set_clip_rect(body.intersect(ui.clip_rect()));
                                child.set_opacity(ke);
                                results(&mut child);
                            }
                        }
                    };
                    if glass {
                        crate::glass::with_glass_scope(&ctx, || run_inner(ui));
                    } else {
                        run_inner(ui);
                    }
                });
            let _ = area;
            if clicked_close {
                expanded = false;
            }
            // A press outside the view collapses it.
            if expanded
                && ctx.input(|i| {
                    i.pointer.any_pressed()
                        && i.pointer
                            .interact_pos()
                            .is_some_and(|p| !view_rect.contains(p))
                })
            {
                expanded = false;
            }
        }

        let collapsed = was_expanded && !expanded;
        if collapsed {
            ctx.memory_mut(|m| m.surrender_focus(edit_id));
        }
        if expanded && !was_expanded {
            ctx.memory_mut(|m| m.request_focus(edit_id));
        }
        ctx.data_mut(|d| d.insert_temp(exp_key, expanded));
        SearchOutput {
            expanded: showing_view,
            changed,
            submitted,
            collapsed,
            bar_rect: bar,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn liquid_focus_rim_stays_inside_the_bar() {
        let rect = Rect::from_min_size(pos2(10.0, 10.0), vec2(240.0, HEIGHT));
        let mut out = Context::default().run_ui(egui::RawInput::default(), |ui| {
            focus_rim(ui.painter(), rect, egui::Color32::WHITE);
        });
        out.textures_delta.clear();
        assert!(out.shapes.iter().any(|s| matches!(
            &s.shape,
            egui::Shape::Rect(r) if r.rect == rect && r.stroke_kind == egui::StrokeKind::Inside
        )));
    }
}
