//! A standard button group that also takes split buttons and wraps onto
//! further lines when the buttons do not fit: pressing a member widens it and
//! squeezes its neighbours on the same line (fast spatial), like
//! [`super::ButtonGroup`].

use egui::{Id, Response, Ui};

use super::{
    anim,
    button::{Button, IconButton, Size},
    split_button::SplitButton,
};
use crate::Theme;

/// How much a pressed member grows, as a fraction of its width.
const EXPAND_RATIO: f32 = 0.15;

/// One member of the row.
pub enum Member {
    Button(Button),
    Icon(IconButton),
    Split(SplitButton),
}

impl From<Button> for Member {
    fn from(b: Button) -> Self {
        Self::Button(b)
    }
}

impl From<IconButton> for Member {
    fn from(b: IconButton) -> Self {
        Self::Icon(b)
    }
}

impl From<SplitButton> for Member {
    fn from(b: SplitButton) -> Self {
        Self::Split(b)
    }
}

impl Member {
    pub(crate) fn is_enabled(&self) -> bool {
        match self {
            Self::Button(b) => b.is_enabled(),
            Self::Icon(b) => b.is_enabled(),
            Self::Split(b) => b.is_enabled(),
        }
    }

    fn natural_width(&self, ui: &Ui) -> f32 {
        match self {
            Self::Button(b) => b.natural_width(ui),
            Self::Icon(b) => b.natural_width(),
            Self::Split(b) => b.natural_width(ui),
        }
    }
}

/// What the row reported.
pub struct RowOutput {
    /// One per member, in order (a split button reports its action button).
    pub responses: Vec<Response>,
    /// (member index, menu item index) of a picked split-button item.
    pub picked: Option<(usize, usize)>,
}

/// The row.
pub struct ButtonRow {
    id: Id,
    size: Size,
}

impl ButtonRow {
    pub fn new(id_salt: impl egui::AsId, size: Size) -> Self {
        Self {
            id: Id::new(id_salt),
            size,
        }
    }

    pub fn show(self, ui: &mut Ui, members: Vec<Member>) -> RowOutput {
        let id = ui.id().with(self.id);
        let motion = Theme::get(ui.ctx()).motion;
        let gap = self.size.group_gap();
        let pressed: Option<usize> = ui.ctx().data(|d| d.get_temp(id.with("pressed")));
        let widths: Vec<f32> = members.iter().map(|m| m.natural_width(ui)).collect();
        let avail = ui.available_width();

        // Greedy line breaks on the natural widths.
        let mut lines: Vec<Vec<usize>> = vec![Vec::new()];
        let mut used = 0.0;
        for (i, w) in widths.iter().enumerate() {
            let line = lines.last_mut().expect("one line");
            if !line.is_empty() && used + gap + w > avail {
                lines.push(vec![i]);
                used = *w;
            } else {
                used += if line.is_empty() { 0.0 } else { gap } + w;
                line.push(i);
            }
        }

        let mut deltas = vec![0.0; members.len()];
        if let Some(p) = pressed.filter(|&p| p < members.len() && members[p].is_enabled()) {
            let line = lines.iter().find(|l| l.contains(&p)).expect("member on a line");
            if line.len() > 1 {
                let left = line.first() != Some(&p);
                let right = line.last() != Some(&p);
                let grow = widths[p] * EXPAND_RATIO;
                let shrink = if left && right { grow * 0.5 } else { grow };
                deltas[p] = grow;
                if left {
                    deltas[p - 1] = -shrink;
                }
                if right {
                    deltas[p + 1] = -shrink;
                }
            }
        }

        let mut slots: Vec<Option<Member>> = members.into_iter().map(Some).collect();
        let mut responses: Vec<Option<Response>> = (0..slots.len()).map(|_| None).collect();
        let mut picked = None;
        let mut now_pressed = None;
        let old = ui.spacing().item_spacing;
        for line in &lines {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for &i in line {
                    let d = anim::f32(ui.ctx(), id.with(("w", i)), deltas[i], motion.fast_spatial);
                    // A resize can wrap a button while its old spring is still moving.
                    let d = if line.len() == 1 { 0.0 } else { d };
                    let member = slots[i].take().expect("member");
                    let enabled = member.is_enabled();
                    let r = match member {
                        Member::Button(b) => ui.add(b.width_delta(d).id_salt((self.id, i))),
                        Member::Icon(b) => ui.add(b.width_delta(d).id_salt((self.id, i))),
                        Member::Split(b) => {
                            let o = b.width_delta(d).show(ui);
                            if let Some(p) = o.picked {
                                picked = Some((i, p));
                            }
                            if enabled
                                && super::button::press_shown(
                                    ui.ctx(),
                                    o.trigger.id,
                                    o.trigger.is_pointer_button_down_on(),
                                )
                            {
                                now_pressed = Some(i);
                            }
                            o.main
                        }
                    };
                    if enabled
                        && super::button::press_shown(ui.ctx(), r.id, r.is_pointer_button_down_on())
                    {
                        now_pressed = Some(i);
                    }
                    responses[i] = Some(r);
                }
            });
            ui.spacing_mut().item_spacing = old;
        }
        ui.ctx().data_mut(|d| match now_pressed {
            Some(p) => {
                d.insert_temp(id.with("pressed"), p);
            }
            None => d.remove::<usize>(id.with("pressed")),
        });
        RowOutput {
            responses: responses.into_iter().map(|r| r.expect("shown")).collect(),
            picked,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pressed_button_alone_on_wrapped_line_stays_within_width() {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        crate::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let row = ButtonRow::new("wrap", Size::S);
            let pressed = ui.id().with(row.id).with("pressed");
            ctx.data_mut(|d| d.insert_temp(pressed, 1_usize));
            let button = Button::new("Wrapped button");
            let avail = button.natural_width(ui).ceil();
            ui.set_width(avail);
            let result = row.show(ui, vec![Button::new("First").into(), button.into()]);
            let last = result.responses[1].rect;
            assert!(last.center().y > result.responses[0].rect.center().y);
            assert!(last.width() <= avail + 0.01);
        });
        out.textures_delta.clear();
    }
}
