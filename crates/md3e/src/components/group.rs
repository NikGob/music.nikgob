//! Button groups: the standard group (pressing a button widens it and
//! squeezes its neighbours) and the connected group (2 dp gaps, inner
//! corners small, the selected item fully round).

use egui::{Id, Response, Ui};

use super::{
    anim,
    button::{Button, IconButton, Size},
    paint::Radii,
};
use crate::{Theme, tokens::shape};

/// One member of a group.
pub enum Item {
    Button(Button),
    Icon(IconButton),
}

impl From<Button> for Item {
    fn from(b: Button) -> Self {
        Self::Button(b)
    }
}

impl From<IconButton> for Item {
    fn from(b: IconButton) -> Self {
        Self::Icon(b)
    }
}

impl Item {
    pub(crate) fn is_enabled(&self) -> bool {
        match self {
            Self::Button(b) => b.is_enabled(),
            Self::Icon(b) => b.is_enabled(),
        }
    }

    pub(crate) fn natural_width(&self, ui: &Ui) -> f32 {
        match self {
            Self::Button(b) => b.natural_width(ui),
            Self::Icon(b) => b.natural_width(),
        }
    }

    fn height(&self) -> f32 {
        match self {
            Self::Button(b) => b.height(),
            Self::Icon(b) => b.height(),
        }
    }
}

/// How much a pressed member grows, as a fraction of its width (Compose
/// `ButtonGroupDefaults.ExpandedRatio`).
const EXPAND_RATIO: f32 = 0.15;

/// A standard button group. Members should share size and shape.
pub struct ButtonGroup {
    id: Id,
    size: Size,
}

impl ButtonGroup {
    pub fn new(id_salt: impl egui::AsId, size: Size) -> Self {
        Self {
            id: Id::new(id_salt),
            size,
        }
    }

    pub fn show(self, ui: &mut Ui, items: Vec<Item>) -> Vec<Response> {
        let id = ui.id().with(self.id);
        let motion = Theme::get(ui.ctx()).motion;
        let pressed: Option<usize> = ui.ctx().data(|d| d.get_temp(id.with("pressed")));
        let widths: Vec<f32> = items.iter().map(|i| i.natural_width(ui)).collect();
        let n = items.len();

        let mut deltas = vec![0.0; n];
        if let Some(p) = pressed.filter(|&p| p < n && items[p].is_enabled()) {
            let grow = widths[p] * EXPAND_RATIO;
            deltas[p] += grow;
            let neighbours: Vec<usize> = [p.checked_sub(1), (p + 1 < n).then_some(p + 1)]
                .into_iter()
                .flatten()
                .collect();
            for &j in &neighbours {
                deltas[j] -= grow / neighbours.len() as f32;
            }
        }

        let mut responses = Vec::with_capacity(n);
        let mut now_pressed = None;
        // A fixed-height row so members of different sizes (the hero play
        // button among M buttons) share one centre line.
        let row_h = items.iter().map(Item::height).fold(0.0, f32::max);
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), row_h),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing.x = self.size.group_gap();
                for (i, item) in items.into_iter().enumerate() {
                    let d = anim::f32(ui.ctx(), id.with(("w", i)), deltas[i], motion.fast_spatial);
                    let enabled = item.is_enabled();
                    let r = match item {
                        Item::Button(b) => ui.add(b.width_delta(d).id_salt((self.id, i))),
                        Item::Icon(b) => ui.add(b.width_delta(d).id_salt((self.id, i))),
                    };
                    if enabled
                        && super::button::press_shown(ui.ctx(), r.id, r.is_pointer_button_down_on())
                    {
                        now_pressed = Some(i);
                    }
                    responses.push(r);
                }
            },
        );
        ui.ctx().data_mut(|d| match now_pressed {
            Some(p) => {
                d.insert_temp(id.with("pressed"), p);
            }
            None => d.remove::<usize>(id.with("pressed")),
        });
        responses
    }
}

/// A connected button group used as a single-select switcher (replaces
/// segmented buttons). Returns the newly selected index when it changes.
pub struct ConnectedGroup<'a> {
    id: Id,
    size: Size,
    labels: &'a [&'a str],
    icons: Option<&'a [crate::Icon]>,
    glyphs: Option<&'a [super::button::Glyph]>,
    equal_width: Option<f32>,
    reselect: bool,
    enabled: Option<&'a [bool]>,
}

impl<'a> ConnectedGroup<'a> {
    pub fn new(id_salt: impl egui::AsId, labels: &'a [&'a str]) -> Self {
        Self {
            id: Id::new(id_salt),
            size: Size::S,
            labels,
            icons: None,
            glyphs: None,
            equal_width: None,
            reselect: false,
            enabled: None,
        }
    }

    /// Which members can be chosen (the rest are drawn disabled).
    pub fn enabled(mut self, enabled: &'a [bool]) -> Self {
        self.enabled = Some(enabled);
        self
    }

    /// Also report a click on the member that is already selected (for
    /// groups where that means "close").
    pub fn reselect(mut self, on: bool) -> Self {
        self.reselect = on;
        self
    }

    pub fn size(mut self, size: Size) -> Self {
        self.size = size;
        self
    }

    /// Icon-only members (labels then become tooltips).
    pub fn icons(mut self, icons: &'a [crate::Icon]) -> Self {
        self.icons = Some(icons);
        self
    }

    /// Icon-only members drawn by these painters (labels then become
    /// tooltips).
    pub fn glyphs(mut self, glyphs: &'a [super::button::Glyph]) -> Self {
        self.glyphs = Some(glyphs);
        self
    }

    /// Give every member the same width.
    pub fn equal_width(mut self, width: f32) -> Self {
        self.equal_width = Some(width);
        self
    }

    pub fn show(self, ui: &mut Ui, selected: usize) -> Option<usize> {
        if crate::glass::on(ui.ctx()) {
            self.show_glass(ui, selected)
        } else {
            self.show_material(ui, selected)
        }
    }

    /// The Material 3 connected group: 2 dp gaps, inner corners small, the
    /// selected member fully round.
    fn show_material(self, ui: &mut Ui, selected: usize) -> Option<usize> {
        let n = self.labels.len();
        let inner = self.size.connected_inner();
        let pressed_inner = inner * 0.5;
        let mut changed = None;
        // Exactly one button tall: `horizontal` starts from a shorter row
        // and pushes the buttons off the parent's centre line.
        let row = egui::vec2(ui.available_width(), self.size.height());
        ui.allocate_ui_with_layout(
            row,
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                for i in 0..n {
                    let sel = i == selected;
                    let on = self
                        .enabled
                        .is_none_or(|e| e.get(i).copied().unwrap_or(true));
                    let l = if i == 0 || sel { shape::FULL } else { inner };
                    let r = if i + 1 == n || sel {
                        shape::FULL
                    } else {
                        inner
                    };
                    let rest = Radii::sides(l, r);
                    let pressed = Radii::sides(
                        if i == 0 { shape::FULL } else { pressed_inner },
                        if i + 1 == n {
                            shape::FULL
                        } else {
                            pressed_inner
                        },
                    );
                    let response = if self.icons.is_some() || self.glyphs.is_some() {
                        let icon = self.icons.map_or(crate::Icon::GraphicEq, |icons| icons[i]);
                        let mut b = IconButton::new(icon)
                            .size(self.size)
                            .style(super::button::Style::Tonal)
                            .selected(sel)
                            .enabled(on)
                            .tooltip(self.labels[i])
                            .radii(rest, pressed)
                            .id_salt((self.id, i));
                        if let Some(glyphs) = self.glyphs {
                            b = b.glyph(glyphs[i]);
                        }
                        if let Some(w) = self.equal_width {
                            let natural = b.natural_width();
                            b = b.width_delta(w - natural);
                        }
                        ui.add(b)
                    } else {
                        let mut b = Button::new(self.labels[i])
                            .size(self.size)
                            .style(super::button::Style::Tonal)
                            .selected(sel)
                            .enabled(on)
                            .radii(rest, pressed)
                            .id_salt((self.id, i));
                        if let Some(w) = self.equal_width {
                            b = b.min_width(w).max_width(w);
                        }
                        ui.add(b)
                    };
                    if on && response.clicked() && (!sel || self.reselect) {
                        changed = Some(i);
                    }
                }
            },
        );
        changed
    }

    /// The glass connected group: a translucent capsule track, and the
    /// selection carried by a pill that glides between the members on a
    /// spring (zero GPU glass pass).
    fn show_glass(self, ui: &mut Ui, selected: usize) -> Option<usize> {
        let ctx = ui.ctx().clone();
        let theme = Theme::get(&ctx);
        let n = self.labels.len();
        if n == 0 {
            return None;
        }
        // The members' widths, exactly as the widgets take them.
        let icon_member = self.icons.is_some() || self.glyphs.is_some();
        let natural = |i: usize| match (icon_member, self.equal_width) {
            (true, Some(w)) => w,
            (true, None) => IconButton::new(crate::Icon::GraphicEq)
                .size(self.size)
                .natural_width(),
            (false, Some(w)) => w,
            (false, None) => Button::new(self.labels[i])
                .size(self.size)
                .natural_width(ui),
        };
        let gap = 2.0;
        let widths: Vec<f32> = (0..n).map(natural).collect();
        let row_h = self.size.height();
        let (row, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), row_h), egui::Sense::hover());
        let mut rects = Vec::with_capacity(n);
        let mut x = row.left();
        for w in &widths {
            rects.push(egui::Rect::from_min_size(egui::pos2(x, row.top()), egui::vec2(*w, row_h)));
            x += w + gap;
        }
        let track = rects.iter().fold(egui::Rect::NOTHING, |a, b| a.union(*b));
        let active_rect = track.is_positive().then(|| rects[selected.min(n - 1)]);
        let Some(tok) = paint_segmented_glass(ui, ui.id().with(self.id), track, active_rect, &theme) else {
            return None;
        };
        // The members: transparent containers, their labels crisp on the
        // track, the chosen one's carried by the thumb.
        let mut changed = None;
        for i in 0..n {
            let sel = i == selected;
            let on = self.enabled.is_none_or(|e| e.get(i).copied().unwrap_or(true));
            let content = if sel { tok.active_fg } else { tok.inactive_fg };
            let colors = super::button::Colors {
                container: egui::Color32::TRANSPARENT,
                content,
                border: egui::Color32::TRANSPARENT,
            };
            let response = if self.icons.is_some() || self.glyphs.is_some() {
                let icon = self.icons.map_or(crate::Icon::GraphicEq, |icons| icons[i]);
                let mut b = IconButton::new(icon)
                    .size(self.size)
                    .style(super::button::Style::Tonal)
                    .selected(sel)
                    .enabled(on)
                    .tooltip(self.labels[i])
                    .colors(colors)
                    .id_salt((self.id, i));
                if let Some(glyphs) = self.glyphs {
                    b = b.glyph(glyphs[i]);
                }
                if let Some(w) = self.equal_width {
                    let natural = b.natural_width();
                    b = b.width_delta(w - natural);
                }
                ui.put(rects[i], b)
            } else {
                let mut b = Button::new(self.labels[i])
                    .size(self.size)
                    .style(super::button::Style::Tonal)
                    .selected(sel)
                    .enabled(on)
                    .colors(colors)
                    .id_salt((self.id, i));
                if let Some(w) = self.equal_width {
                    b = b.min_width(w).max_width(w);
                }
                ui.put(rects[i], b)
            };
            if on && response.clicked() && (!sel || self.reselect) {
                changed = Some(i);
            }
        }
        changed
    }
}

/// Paints the outer frosted capsule and spring-gliding active thumb for a
/// segmented control in Sea Glass or Liquid Glass (zero GPU glass pass).
pub(crate) fn paint_segmented_glass(
    ui: &egui::Ui,
    id: egui::Id,
    group_rect: egui::Rect,
    active_rect: Option<egui::Rect>,
    theme: &crate::Theme,
) -> Option<crate::glass::surface::SegmentedTokens> {
    let ctx = ui.ctx();
    let tok = crate::glass::surface::segmented(theme, crate::glass::in_glass(ctx))?;
    if !group_rect.is_positive() {
        return Some(tok);
    }
    let track_r = group_rect.height() * 0.5;
    super::paint::container(
        ui.painter(),
        group_rect,
        Radii::all(track_r),
        tok.track_fill,
        tok.track_stroke,
    );
    if let Some(active) = active_rect.filter(|r| r.is_positive()) {
        let inset = 2.5_f32.min(active.height() * 0.15).min(active.width() * 0.15);
        let target = active.shrink(inset);
        let tid = id.with("thumb");
        let left = anim::f32(ctx, tid.with("x"), target.left(), theme.motion.default_spatial);
        let width = anim::f32(ctx, tid.with("w"), target.width(), theme.motion.default_spatial).max(0.0);
        let height = target.height().max(0.0);
        let thumb = egui::Rect::from_min_size(
            egui::pos2(left, group_rect.center().y - height * 0.5),
            egui::vec2(width, height),
        );
        if thumb.is_positive() {
            if tok.thumb_shadow_alpha > 0.001 {
                let alpha = (tok.thumb_shadow_alpha * 255.0).round().clamp(0.0, 255.0) as u8;
                let shadow = egui::Shadow {
                    offset: [0, 1],
                    blur: 4,
                    spread: 0,
                    color: egui::Color32::from_black_alpha(alpha),
                };
                ui.painter().add(shadow.as_shape(thumb, shape::corner(height * 0.5, thumb)));
            }
            super::paint::container(
                ui.painter(),
                thumb,
                Radii::all(height * 0.5),
                tok.thumb_fill,
                tok.thumb_stroke,
            );
        }
    }
    Some(tok)
}
